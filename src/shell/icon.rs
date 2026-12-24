//! The program icon: a pearl bubble with rounded audio bars.
//!
//! The drawings live in `packaging/icons/source` (1024 px). The other files are made from them
//! by the ignored test below. At 24 px and less the icon has five thick bars instead of seven.
//! On macOS the bubble fills 76 % of the plate, and more at 16 pt to keep the bars readable.

const FILES: [(u32, &[u8]); 4] = [
    (22, include_bytes!("../../packaging/icons/22.png")),
    (32, include_bytes!("../../packaging/icons/32.png")),
    (48, include_bytes!("../../packaging/icons/48.png")),
    (64, include_bytes!("../../packaging/icons/64.png")),
];

/// The sizes [`rgba`] can give, in pixels.
pub const SIZES: [u32; 4] = [FILES[0].0, FILES[1].0, FILES[2].0, FILES[3].0];

/// The icon at one of [`SIZES`]: straight RGBA, row-major. Empty for any other size.
pub fn rgba(size: u32) -> Vec<u8> {
    FILES
        .iter()
        .find(|(n, _)| *n == size)
        .and_then(|(_, png)| image::load_from_memory(png).ok())
        .map(|i| i.into_rgba8().into_raw())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageFormat, Rgba, Rgba32FImage, RgbaImage, imageops};

    #[test]
    fn every_size_is_a_bubble_with_dark_bars() {
        for n in SIZES {
            let px = rgba(n);
            assert_eq!(px.len(), (n * n * 4) as usize, "{n}");
            let at = |x: u32, y: u32| px.as_chunks::<4>().0[(y * n + x) as usize];
            assert_eq!(at(0, 0)[3], 0, "{n}: corners are clear");
            // The middle bar, and the pearl above it.
            assert!(at(n / 2, n / 2)[..3].iter().all(|c| *c < 110), "{n}");
            let pearl = at(n / 2, n / 5);
            assert!(pearl[3] == 255 && pearl[..3].iter().all(|c| *c > 200), "{n}: {pearl:?}");
        }
        assert!(rgba(33).is_empty());
    }

    fn source(name: &str) -> Rgba32FImage {
        let path = format!("{}/packaging/icons/source/{name}.png", env!("CARGO_MANIFEST_DIR"));
        let mut i = image::open(path).expect("open the drawing").into_rgba32f();
        // Scale with premultiplied colours, or the clear corners darken the rim.
        for Rgba([r, g, b, a]) in i.pixels_mut() {
            for c in [r, g, b] {
                *c *= *a;
            }
        }
        i
    }

    fn scaled(source: &Rgba32FImage, n: u32) -> RgbaImage {
        let small = imageops::resize(source, n, n, imageops::FilterType::Lanczos3);
        RgbaImage::from_fn(n, n, |x, y| {
            let Rgba([r, g, b, a]) = *small.get_pixel(x, y);
            let a = a.clamp(0.0, 1.0);
            let c = |v: f32| (v / a.max(1e-4) * 255.0).round().clamp(0.0, 255.0) as u8;
            Rgba([c(r), c(g), c(b), (a * 255.0).round() as u8])
        })
    }

    /// Makes `packaging/icons/<size>.png` and `packaging/Bubbleton.icns` from the drawings.
    /// Run with `--ignored` after changing a drawing.
    #[test]
    #[ignore]
    fn write_packaging_icons() {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/packaging");
        let (round, small) = (source("round"), source("round-small"));
        for n in [16, 22, 24, 32, 48, 64, 128, 256] {
            scaled(if n <= 24 { &small } else { &round }, n)
                .save(format!("{dir}/icons/{n}.png"))
                .expect("write the icon");
        }

        // `ic11` is the 16 pt icon on a Retina screen, so it has five bars as well.
        let (plate, small) = (source("macos"), source("macos-small"));
        let mut chunks = Vec::new();
        for (tag, n) in [
            (b"icp4", 16),
            (b"ic11", 32),
            (b"icp5", 32),
            (b"ic12", 64),
            (b"ic07", 128),
            (b"ic13", 256),
            (b"ic08", 256),
            (b"ic14", 512),
            (b"ic09", 512),
            (b"ic10", 1024),
        ] {
            let from = if matches!(tag, b"icp4" | b"ic11") {
                &small
            } else {
                &plate
            };
            let mut png = std::io::Cursor::new(Vec::new());
            scaled(from, n).write_to(&mut png, ImageFormat::Png).expect("encode");
            let png = png.into_inner();
            chunks.extend_from_slice(tag);
            chunks.extend_from_slice(&((png.len() + 8) as u32).to_be_bytes());
            chunks.extend_from_slice(&png);
        }
        let mut icns = b"icns".to_vec();
        icns.extend_from_slice(&((chunks.len() + 8) as u32).to_be_bytes());
        icns.extend_from_slice(&chunks);
        std::fs::write(format!("{dir}/Bubbleton.icns"), &icns).expect("write Bubbleton.icns");
    }
}
