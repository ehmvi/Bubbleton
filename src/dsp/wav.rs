//! WAV reading and writing. Spec: `fx-ir` sections 2.2 (reader) and 2.11 (writer).
use std::path::Path;

/// A decoded WAV file: at most the first two channels, as f32.
pub struct Wav {
    pub rate: u32,
    /// One or two channels of `frames` samples.
    pub channels: Vec<Vec<f32>>,
    /// Channel count stated in the file (may be more than `channels.len()`).
    pub file_channels: usize,
    /// Frames in the file's data chunk; more than `frames()` when [`read_max`] cut the read.
    pub total_frames: usize,
}

/// Lowest and highest sample rate accepted. Choice (the original only refuses 0): a WAV that
/// declares a rate outside this range is refused, since resampling it to the engine rate would
/// multiply its length by up to millions.
pub const MIN_RATE: u32 = 1000;
pub const MAX_RATE: u32 = 1_000_000;

impl Wav {
    /// Frames per channel.
    pub fn frames(&self) -> usize {
        self.channels.first().map_or(0, |c| c.len())
    }
}

/// Reads PCM 16/24/32-bit, float 32/64-bit, plain or extensible. The error text is what the
/// IR Loader shows after "Couldn't load {file}: ".
pub fn read(path: &Path) -> Result<Wav, String> {
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    parse(&bytes)
}

/// [`read`] that decodes at most `max_frames(rate)` frames of the data chunk and reads no more
/// of the file than that (plus the chunk headers and the `fmt ` body). Same chunk walk and
/// error texts as [`parse`]; `total_frames` tells the length of the whole data chunk.
pub fn read_max(path: &Path, max_frames: impl Fn(u32) -> usize) -> Result<Wav, String> {
    use std::io::{Read, Seek, SeekFrom};
    let io = |e: std::io::Error| e.to_string();
    let mut f = std::fs::File::open(path).map_err(io)?;
    let len = f.metadata().map_err(io)?.len() as usize;
    if len < 20 {
        let mut b = Vec::new();
        f.read_to_end(&mut b).map_err(io)?;
        return parse(&b);
    }
    let mut at = |pos: usize, n: usize| -> Result<Vec<u8>, String> {
        let mut b = vec![0u8; n];
        f.seek(SeekFrom::Start(pos as u64)).map_err(io)?;
        f.read_exact(&mut b).map_err(io)?;
        Ok(b)
    };
    let head = at(0, 12)?;
    if &head[0..4] != b"RIFF" || &head[8..12] != b"WAVE" {
        return Err("not a WAV file".into());
    }
    let mut fmt: Option<Vec<u8>> = None;
    let mut data: Option<(usize, usize)> = None;
    let mut pos = 12usize;
    loop {
        let h = at(pos, 8)?;
        let size = u32_at(&h, 4) as usize;
        let start = pos + 8;
        let end = start.saturating_add(size).min(len);
        match &h[0..4] {
            // Only the first 40 bytes of a fmt body are ever looked at.
            b"fmt " => fmt = Some(at(start, (end - start).min(40))?),
            b"data" => data = Some((start, end - start)),
            _ => {}
        }
        let next = start.saturating_add(size).saturating_add(size & 1);
        if next.saturating_add(8) > len {
            break;
        }
        pos = next;
    }
    // Refuse what the header alone refuses before reading any sample: a file declaring a refused
    // rate or format costs a header read, not the data `max_frames` allows at that rate. Without
    // both chunks, `parse` below gives its "no fmt" / "no data" texts first, as `read` does.
    if let (Some(fm), Some((_, n))) = (&fmt, data) {
        let f = check_fmt(fm)?;
        if n >= f.frame && !decodable(f.tag, f.bits) {
            return Err(format_error(f.tag, f.bits));
        }
    }
    // Rebuild a small file with the fmt chunk and the needed part of the data chunk, and
    // decode it with `parse`.
    let mut b = b"RIFF\0\0\0\0WAVE".to_vec();
    let mut total = 0;
    let mut frame = 0;
    if let Some(fm) = &fmt {
        if fm.len() >= 16 {
            frame = (u16_at(fm, 14) / 8) as usize * u16_at(fm, 2) as usize;
        }
        b.extend_from_slice(b"fmt ");
        b.extend_from_slice(&(fm.len() as u32).to_le_bytes());
        b.extend_from_slice(fm);
        if fm.len() & 1 == 1 {
            b.push(0);
        }
    }
    if let Some((start, n)) = data {
        let rate = fmt.as_ref().filter(|fm| fm.len() >= 16).map_or(0, |fm| u32_at(fm, 4));
        let keep = n
            .min(max_frames(rate).saturating_mul(frame))
            .checked_div(frame)
            .unwrap_or(0)
            * frame;
        total = n.checked_div(frame).unwrap_or(0);
        b.extend_from_slice(b"data");
        b.extend_from_slice(&(keep as u32).to_le_bytes());
        b.extend_from_slice(&at(start, keep)?);
    }
    let mut w = parse(&b)?;
    w.total_frames = total;
    Ok(w)
}

fn u16_at(b: &[u8], i: usize) -> u16 {
    u16::from_le_bytes([b[i], b[i + 1]])
}

fn u32_at(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]])
}

/// What a checked `fmt ` body says.
struct Fmt {
    /// Format tag, the sub-format's for an extensible file.
    tag: u16,
    channels: usize,
    rate: u32,
    bits: u16,
    /// Bytes per sample and per frame, both non-zero.
    bytes: usize,
    frame: usize,
}

/// The `fmt ` checks of [`parse`], in its order. They need no sample data, so [`read_max`] runs
/// them before it reads any.
fn check_fmt(fmt: &[u8]) -> Result<Fmt, String> {
    if fmt.len() < 16 {
        return Err("bad fmt chunk".into());
    }
    let mut tag = u16_at(fmt, 0);
    let channels = u16_at(fmt, 2) as usize;
    let rate = u32_at(fmt, 4);
    let bits = u16_at(fmt, 14);
    if fmt.len() > 25 && tag == 0xFFFE {
        tag = u16_at(fmt, 24);
    }
    if channels == 0 || rate == 0 {
        return Err("bad fmt chunk".into());
    }
    if !(MIN_RATE..=MAX_RATE).contains(&rate) {
        return Err(format!("unsupported sample rate ({rate} Hz)"));
    }
    let bytes = (bits / 8) as usize;
    let frame = bytes * channels;
    // The original panics here (frame size 0); an error text is friendlier.
    if frame == 0 {
        return Err("bad fmt chunk".into());
    }
    Ok(Fmt {
        tag,
        channels,
        rate,
        bits,
        bytes,
        frame,
    })
}

/// Whether [`parse`] decodes samples of this format tag and bit depth.
fn decodable(tag: u16, bits: u16) -> bool {
    matches!((tag, bits), (1, 16) | (1, 24) | (1, 32) | (3, 32) | (3, 64))
}

fn format_error(tag: u16, bits: u16) -> String {
    format!("unsupported WAV format ({bits}-bit, type {tag})")
}

/// Decodes a whole WAV file held in memory.
pub fn parse(b: &[u8]) -> Result<Wav, String> {
    let len = b.len();
    if len < 12 || &b[0..4] != b"RIFF" || &b[8..12] != b"WAVE" {
        return Err("not a WAV file".into());
    }
    if len < 20 {
        return Err("no fmt chunk".into());
    }
    let mut fmt: Option<&[u8]> = None;
    let mut data: Option<&[u8]> = None;
    let mut pos = 12usize;
    loop {
        let id = &b[pos..pos + 4];
        let size = u32_at(b, pos + 4) as usize;
        let start = pos + 8;
        let body = &b[start..start.saturating_add(size).min(len)];
        match id {
            b"fmt " => fmt = Some(body),
            b"data" => data = Some(body),
            _ => {}
        }
        let next = start.saturating_add(size).saturating_add(size & 1);
        if next.saturating_add(8) > len {
            break;
        }
        pos = next;
    }
    let fmt = fmt.ok_or("no fmt chunk")?;
    let data = data.ok_or("no data chunk")?;
    let Fmt {
        tag,
        channels,
        rate,
        bits,
        bytes,
        frame,
    } = check_fmt(fmt)?;
    let frames = data.len() / frame;
    let kept = channels.min(2);
    let data = &data[..frames * frame];
    let mut out = vec![vec![0.0f32; frames]; kept];
    if frames > 0 {
        match (tag, bits) {
            (1, 16) => decode_frames(data, frame, bytes, &mut out, |s| {
                i16::from_le_bytes([s[0], s[1]]) as f32 * (1.0 / 32768.0)
            }),
            (1, 24) => decode_frames(data, frame, bytes, &mut out, |s| {
                let v = i32::from_le_bytes([0, s[0], s[1], s[2]]) >> 8;
                v as f32 * (1.0 / 8_388_608.0)
            }),
            (1, 32) => decode_frames(data, frame, bytes, &mut out, |s| {
                i32::from_le_bytes([s[0], s[1], s[2], s[3]]) as f32 * (1.0 / 2_147_483_648.0)
            }),
            (3, 32) => decode_frames(data, frame, bytes, &mut out, |s| {
                let v = f32::from_le_bytes([s[0], s[1], s[2], s[3]]);
                if v.is_finite() { v } else { 0.0 }
            }),
            (3, 64) => decode_frames(data, frame, bytes, &mut out, |s| {
                let v = f64::from_le_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]]) as f32;
                if v.is_finite() { v } else { 0.0 }
            }),
            _ => return Err(format_error(tag, bits)),
        }
    }
    Ok(Wav {
        rate,
        channels: out,
        file_channels: channels,
        total_frames: frames,
    })
}

#[inline]
fn decode_frames(data: &[u8], frame: usize, bytes: usize, out: &mut [Vec<f32>], mut sample: impl FnMut(&[u8]) -> f32) {
    match out {
        [ch0] => {
            for (d, fr) in ch0.iter_mut().zip(data.chunks_exact(frame)) {
                *d = sample(&fr[..bytes]);
            }
        }
        [ch0, ch1] => {
            for ((d0, d1), fr) in ch0.iter_mut().zip(ch1.iter_mut()).zip(data.chunks_exact(frame)) {
                *d0 = sample(&fr[..bytes]);
                *d1 = sample(&fr[bytes..2 * bytes]);
            }
        }
        _ => {}
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Pcm24,
    Float32,
}

/// Writes a WAV file with one or two channels of equal length.
pub fn write(path: &Path, rate: u32, channels: &[&[f32]], fmt: Format) -> std::io::Result<()> {
    std::fs::write(path, encode(rate, channels, fmt)?)
}

/// The bytes [`write`] puts in the file: a canonical 44-byte header and interleaved samples.
pub fn encode(rate: u32, channels: &[&[f32]], fmt: Format) -> std::io::Result<Vec<u8>> {
    if channels.is_empty() || channels.len() > 2 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "one or two channels expected",
        ));
    }
    let nch = channels.len();
    let frames = channels.iter().map(|c| c.len()).min().unwrap_or(0);
    let (tag, bytes): (u16, usize) = match fmt {
        Format::Pcm24 => (1, 3),
        Format::Float32 => (3, 4),
    };
    // At most 2 channels of 4 bytes: the block align fits in u16 and u32 whatever the input.
    let block = (bytes * nch) as u32;
    // Every 32-bit header field must hold its value: a wrapped byte rate or length would write a
    // file that reads back wrong, so refuse instead (callers pass engine rates and at most 20 s).
    let too_big = |what: &str| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("{what} too large for a WAV header"),
        )
    };
    let byte_rate = block.checked_mul(rate).ok_or_else(|| too_big("sample rate"))?;
    let data_len = frames
        .checked_mul(block as usize)
        .and_then(|n| u32::try_from(n).ok())
        .filter(|n| n.checked_add(36).is_some())
        .ok_or_else(|| too_big("audio"))?;
    let data_bytes = data_len as usize;
    let mut v = Vec::with_capacity(44 + data_bytes);
    v.extend_from_slice(b"RIFF");
    v.extend_from_slice(&(36 + data_len).to_le_bytes());
    v.extend_from_slice(b"WAVEfmt ");
    v.extend_from_slice(&16u32.to_le_bytes());
    v.extend_from_slice(&tag.to_le_bytes());
    v.extend_from_slice(&(nch as u16).to_le_bytes());
    v.extend_from_slice(&rate.to_le_bytes());
    v.extend_from_slice(&byte_rate.to_le_bytes());
    v.extend_from_slice(&(block as u16).to_le_bytes());
    v.extend_from_slice(&((bytes * 8) as u16).to_le_bytes());
    v.extend_from_slice(b"data");
    v.extend_from_slice(&data_len.to_le_bytes());
    v.resize(44 + data_bytes, 0);
    let body = &mut v[44..];
    #[inline]
    fn to_pcm24(x: f32) -> [u8; 3] {
        let s = x.clamp(-1.0, 1.0) as f64 * 8_388_607.0;
        let q = (if s >= 0.0 { s + 0.5 } else { s - 0.5 }) as i32;
        let b = q.to_le_bytes();
        [b[0], b[1], b[2]]
    }
    match (fmt, channels) {
        (Format::Pcm24, [c0]) => {
            for (dst, &x) in body.as_chunks_mut::<3>().0.iter_mut().zip(&c0[..frames]) {
                *dst = to_pcm24(x);
            }
        }
        (Format::Pcm24, [c0, c1]) => {
            for (dst, (&x0, &x1)) in body
                .as_chunks_mut::<6>()
                .0
                .iter_mut()
                .zip(c0[..frames].iter().zip(&c1[..frames]))
            {
                let b0 = to_pcm24(x0);
                let b1 = to_pcm24(x1);
                dst[0..3].copy_from_slice(&b0);
                dst[3..6].copy_from_slice(&b1);
            }
        }
        (Format::Float32, [c0]) => {
            for (dst, &x) in body.as_chunks_mut::<4>().0.iter_mut().zip(&c0[..frames]) {
                *dst = x.to_le_bytes();
            }
        }
        (Format::Float32, [c0, c1]) => {
            for (dst, (&x0, &x1)) in body
                .as_chunks_mut::<8>()
                .0
                .iter_mut()
                .zip(c0[..frames].iter().zip(&c1[..frames]))
            {
                dst[0..4].copy_from_slice(&x0.to_le_bytes());
                dst[4..8].copy_from_slice(&x1.to_le_bytes());
            }
        }
        _ => {}
    }
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("bubbleton-wav-test-{}-{name}.wav", std::process::id()))
    }

    /// A hand-built file: `fmt` body then a data chunk.
    fn build(fmt: &[u8], data: &[u8]) -> Vec<u8> {
        let mut v = Vec::new();
        v.extend_from_slice(b"RIFF");
        v.extend_from_slice(&((4 + 8 + fmt.len() + 8 + data.len()) as u32).to_le_bytes());
        v.extend_from_slice(b"WAVE");
        v.extend_from_slice(b"fmt ");
        v.extend_from_slice(&(fmt.len() as u32).to_le_bytes());
        v.extend_from_slice(fmt);
        v.extend_from_slice(b"data");
        v.extend_from_slice(&(data.len() as u32).to_le_bytes());
        v.extend_from_slice(data);
        v
    }

    fn fmt_body(tag: u16, ch: u16, rate: u32, bits: u16) -> Vec<u8> {
        let mut f = Vec::new();
        f.extend_from_slice(&tag.to_le_bytes());
        f.extend_from_slice(&ch.to_le_bytes());
        f.extend_from_slice(&rate.to_le_bytes());
        let ba = ch * bits / 8;
        f.extend_from_slice(&(ba as u32 * rate).to_le_bytes());
        f.extend_from_slice(&ba.to_le_bytes());
        f.extend_from_slice(&bits.to_le_bytes());
        f
    }

    fn err(b: &[u8]) -> String {
        match parse(b) {
            Err(e) => e,
            Ok(_) => panic!("expected an error"),
        }
    }

    #[test]
    fn round_trip_float() {
        let l: Vec<f32> = (0..1000).map(|i| ((i as f32) * 0.37).sin() * 1.3).collect();
        let r: Vec<f32> = (0..1000).map(|i| ((i as f32) * 0.11).cos() * 0.2).collect();
        let p = tmp("float");
        write(&p, 44100, &[&l, &r], Format::Float32).unwrap();
        let w = read(&p).unwrap();
        let _ = std::fs::remove_file(&p);
        assert_eq!(w.rate, 44100);
        assert_eq!(w.file_channels, 2);
        assert_eq!(w.channels[0], l);
        assert_eq!(w.channels[1], r);
    }

    #[test]
    fn round_trip_pcm24() {
        let l: Vec<f32> = (0..1000).map(|i| ((i as f32) * 0.37).sin() * 0.9).collect();
        let p = tmp("pcm24");
        write(&p, 48000, &[&l], Format::Pcm24).unwrap();
        let bytes = std::fs::read(&p).unwrap();
        let w = read(&p).unwrap();
        let _ = std::fs::remove_file(&p);
        assert_eq!(bytes.len(), 44 + 3000);
        assert_eq!(u32_at(&bytes, 4), 36 + 3000);
        assert_eq!(u16_at(&bytes, 20), 1);
        assert_eq!(u16_at(&bytes, 22), 1);
        assert_eq!(u32_at(&bytes, 28), 3 * 48000);
        assert_eq!(u16_at(&bytes, 32), 3);
        assert_eq!(u16_at(&bytes, 34), 24);
        assert_eq!(w.channels.len(), 1);
        for (a, b) in l.iter().zip(&w.channels[0]) {
            assert!((a - b).abs() <= 1.0 / 8_388_607.0 + 1e-9, "{a} {b}");
        }
    }

    #[test]
    fn pcm24_clamps_and_rounds() {
        let v = encode(48000, &[&[2.0, -2.0, 0.5]], Format::Pcm24).unwrap();
        assert_eq!(&v[44..47], &[0xff, 0xff, 0x7f]);
        assert_eq!(&v[47..50], &[0x01, 0x00, 0x80]);
        // 0.5 * 8388607 = 4194303.5 rounds away from zero.
        assert_eq!(&v[50..53], &4194304i32.to_le_bytes()[..3]);
        let f = encode(96000, &[&[0.0], &[0.0]], Format::Float32).unwrap();
        assert_eq!(&f[0..4], b"RIFF");
        assert_eq!(&f[8..16], b"WAVEfmt ");
        assert_eq!(u16_at(&f, 20), 3);
        assert_eq!(u16_at(&f, 22), 2);
        assert_eq!(u32_at(&f, 24), 96000);
        assert_eq!(u32_at(&f, 28), 8 * 96000);
        assert_eq!(u16_at(&f, 32), 8);
        assert_eq!(u16_at(&f, 34), 32);
        assert_eq!(&f[36..40], b"data");
        assert_eq!(u32_at(&f, 40), 8);
    }

    #[test]
    fn reads_pcm16_stereo() {
        let mut d = Vec::new();
        for s in [16384i16, -32768, 1, -1] {
            d.extend_from_slice(&s.to_le_bytes());
        }
        let w = parse(&build(&fmt_body(1, 2, 22050, 16), &d)).unwrap();
        assert_eq!(w.rate, 22050);
        assert_eq!(w.channels[0], vec![0.5, 1.0 / 32768.0]);
        assert_eq!(w.channels[1], vec![-1.0, -1.0 / 32768.0]);
    }

    #[test]
    fn reads_pcm32_and_drops_extra_channels() {
        let mut d = Vec::new();
        for s in [1i32 << 30, 5, 7, i32::MIN, 9, 11] {
            d.extend_from_slice(&s.to_le_bytes());
        }
        let w = parse(&build(&fmt_body(1, 3, 48000, 32), &d)).unwrap();
        assert_eq!(w.file_channels, 3);
        assert_eq!(w.channels.len(), 2);
        assert_eq!(w.channels[0], vec![0.5, -1.0]);
        assert_eq!(w.channels[1][0], 5.0 / 2_147_483_648.0);
    }

    #[test]
    fn reads_float64_and_cuts_partial_frame() {
        let mut d = Vec::new();
        for s in [0.25f64, -0.75] {
            d.extend_from_slice(&s.to_le_bytes());
        }
        d.extend_from_slice(&[1, 2, 3]);
        let w = parse(&build(&fmt_body(3, 1, 44100, 64), &d)).unwrap();
        assert_eq!(w.channels, vec![vec![0.25, -0.75]]);
        assert_eq!(w.frames(), 2);
    }

    #[test]
    fn reads_extensible_and_skips_chunks() {
        let mut f = fmt_body(0xFFFE, 1, 48000, 24);
        f.extend_from_slice(&22u16.to_le_bytes()); // cbSize
        f.extend_from_slice(&24u16.to_le_bytes()); // valid bits
        f.extend_from_slice(&4u32.to_le_bytes()); // channel mask
        f.extend_from_slice(&1u16.to_le_bytes()); // SubFormat starts with the PCM tag
        f.extend_from_slice(&[0; 14]);
        let d = [0x00, 0x00, 0x40, 0xff, 0xff, 0xff];
        let mut b = build(&f, &d);
        // A padded odd-sized LIST chunk before fmt must be skipped.
        let mut list = b"LIST".to_vec();
        list.extend_from_slice(&3u32.to_le_bytes());
        list.extend_from_slice(&[1, 2, 3, 0]);
        b.splice(12..12, list);
        let w = parse(&b).unwrap();
        assert_eq!(w.channels, vec![vec![0.5, -1.0 / 8_388_608.0]]);
    }

    #[test]
    fn non_finite_floats_read_as_zero() {
        let mut d = Vec::new();
        for v in [0.5f32, f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -0.25] {
            d.extend_from_slice(&v.to_le_bytes());
        }
        let w = parse(&build(&fmt_body(3, 1, 48000, 32), &d)).unwrap();
        assert_eq!(w.channels[0], vec![0.5, 0.0, 0.0, 0.0, -0.25]);
        let mut d = Vec::new();
        for v in [f64::NAN, 1e300, 0.125] {
            d.extend_from_slice(&v.to_le_bytes());
        }
        let w = parse(&build(&fmt_body(3, 1, 48000, 64), &d)).unwrap();
        assert_eq!(w.channels[0], vec![0.0, 0.0, 0.125]);
    }

    #[test]
    fn absurd_rates_are_refused() {
        // A 4 KB file declaring 1 Hz.
        let b = build(&fmt_body(1, 1, 1, 16), &[0u8; 4000]);
        assert_eq!(err(&b), "unsupported sample rate (1 Hz)");
        let b = build(&fmt_body(1, 1, 2_000_000, 16), &[0u8; 4]);
        assert_eq!(err(&b), "unsupported sample rate (2000000 Hz)");
        assert!(parse(&build(&fmt_body(1, 1, 1000, 16), &[0u8; 4])).is_ok());
    }

    #[test]
    fn read_max_reads_only_what_is_needed() {
        // 10 s stereo at 8 kHz with a list chunk after the data; keep 1 s + 5 frames.
        let n = 80_000;
        let l: Vec<f32> = (0..n).map(|i| (i % 100) as f32 / 100.0).collect();
        let p = tmp("readmax");
        let mut bytes = encode(8000, &[&l, &l], Format::Float32).unwrap();
        bytes.extend_from_slice(b"LIST\x04\0\0\0abcd");
        let size = (bytes.len() - 8) as u32;
        bytes[4..8].copy_from_slice(&size.to_le_bytes());
        std::fs::write(&p, &bytes).unwrap();
        let w = read_max(&p, |rate| rate as usize + 5).unwrap();
        assert_eq!(
            (w.rate, w.frames(), w.total_frames, w.file_channels),
            (8000, 8005, n, 2)
        );
        assert_eq!(w.channels[1][..8005], l[..8005]);
        // Unbounded: the whole file, the same as `read`.
        let all = read_max(&p, |_| usize::MAX).unwrap();
        assert_eq!(all.channels, read(&p).unwrap().channels);
        // Errors keep their texts.
        std::fs::write(&p, b"RIFF\0\0\0\0WAVEjunk\0\0\0\0").unwrap();
        assert_eq!(read_max(&p, |_| 10).err().unwrap(), "no fmt chunk");
        std::fs::write(&p, b"RIFX").unwrap();
        assert_eq!(read_max(&p, |_| 10).err().unwrap(), "not a WAV file");
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn error_texts() {
        assert_eq!(err(b"RIFF\0\0\0\0WAV"), "not a WAV file");
        assert_eq!(err(b"RIFX\0\0\0\0WAVEfmt \0\0\0\0"), "not a WAV file");
        assert_eq!(err(b"RIFF\0\0\0\0WAVEfmt "), "no fmt chunk");
        let mut only_data = b"RIFF\0\0\0\0WAVEdata".to_vec();
        only_data.extend_from_slice(&0u32.to_le_bytes());
        assert_eq!(err(&only_data), "no fmt chunk");
        let mut only_fmt = b"RIFF\0\0\0\0WAVEfmt ".to_vec();
        let f = fmt_body(1, 1, 48000, 16);
        only_fmt.extend_from_slice(&(f.len() as u32).to_le_bytes());
        only_fmt.extend_from_slice(&f);
        assert_eq!(err(&only_fmt), "no data chunk");
        assert_eq!(err(&build(&f[..14], &[0, 0])), "bad fmt chunk");
        assert_eq!(err(&build(&fmt_body(1, 0, 48000, 16), &[0, 0])), "bad fmt chunk");
        assert_eq!(err(&build(&fmt_body(1, 1, 0, 16), &[0, 0])), "bad fmt chunk");
        assert_eq!(err(&build(&fmt_body(1, 1, 48000, 4), &[0, 0])), "bad fmt chunk");
        assert_eq!(
            err(&build(&fmt_body(1, 1, 48000, 8), &[0, 0])),
            "unsupported WAV format (8-bit, type 1)"
        );
        assert_eq!(
            err(&build(&fmt_body(6, 1, 8000, 16), &[0, 0])),
            "unsupported WAV format (16-bit, type 6)"
        );
        // Unsupported format with no whole frame loads as an empty IR.
        let w = parse(&build(&fmt_body(1, 1, 48000, 8), &[])).unwrap();
        assert_eq!(w.frames(), 0);
        let missing = read(Path::new("/nonexistent/bubbleton/x.wav"));
        assert!(matches!(missing, Err(e) if e.contains("No such file")));
    }

    #[test]
    fn encode_does_not_panic_on_huge_rate() {
        let _ = encode(600_000_000, &[&[0.0], &[0.0]], Format::Float32);
    }

    #[test]
    fn encode_refuses_a_rate_whose_byte_rate_overflows() {
        // Stereo float: 8 bytes a frame, so the byte rate fits up to u32::MAX / 8.
        let ok = encode(u32::MAX / 8, &[&[0.5], &[0.5]], Format::Float32).unwrap();
        assert_eq!(u32_at(&ok, 28), u32::MAX / 8 * 8);
        let err = encode(u32::MAX / 8 + 1, &[&[0.5], &[0.5]], Format::Float32).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
        // Mono 24-bit: 3 bytes a frame.
        assert!(encode(u32::MAX / 3, &[&[0.5]], Format::Pcm24).is_ok());
        assert!(encode(u32::MAX / 3 + 1, &[&[0.5]], Format::Pcm24).is_err());
        assert!(encode(u32::MAX, &[&[0.5]], Format::Float32).is_err());
    }

    #[test]
    fn read_max_refuses_from_the_header_alone() {
        // `max_frames` is the data budget: it is asked only once the header passed, so a file
        // that it is never asked for has had none of its samples read.
        let asked = std::cell::Cell::new(0);
        let budget = |rate: u32| {
            asked.set(asked.get() + 1);
            rate as usize * 20
        };
        let p = tmp("refused");
        let data = vec![0u8; 1 << 16];
        for (fmt, want) in [
            (fmt_body(1, 1, 2_000_000, 16), "unsupported sample rate (2000000 Hz)"),
            (fmt_body(1, 2, 999, 16), "unsupported sample rate (999 Hz)"),
            (fmt_body(1, 1, 48000, 8), "unsupported WAV format (8-bit, type 1)"),
            (fmt_body(3, 1, 48000, 16), "unsupported WAV format (16-bit, type 3)"),
            (fmt_body(1, 0, 48000, 16), "bad fmt chunk"),
        ] {
            let b = build(&fmt, &data);
            assert_eq!(err(&b), want, "parse");
            std::fs::write(&p, &b).unwrap();
            assert_eq!(read_max(&p, budget).err().as_deref(), Some(want));
            assert_eq!(asked.get(), 0, "{want}: the budget was asked");
        }
        std::fs::write(&p, build(&fmt_body(1, 1, 48000, 16), &data)).unwrap();
        assert_eq!(read_max(&p, budget).unwrap().frames(), data.len() / 2);
        assert_eq!(asked.get(), 1);
        let _ = std::fs::remove_file(&p);
    }
}
