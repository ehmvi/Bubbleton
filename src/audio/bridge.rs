//! CoreAudio devices run independent interleaved callbacks. Only the main output
//! calls the engine. Each other stream has a bounded single-producer FIFO.
use super::MAX_CH;
use crate::engine::Ports;
use rtrb::{Consumer, Producer, RingBuffer};

// Cap scratch space even when a device delivers an unusually large buffer.
const FRAMES: usize = 1024;
const MIN_MARGIN: usize = 32;
/// Drift correction, as a fraction of the nominal ratio. It must exceed the
/// largest clock offset expected between devices (±1000 ppm is far beyond spec).
const PULL: f64 = 0.002;

fn max_margin(rate: usize) -> usize {
    (rate / 10).max(MIN_MARGIN)
}

pub(super) struct Reader {
    fifo: Consumer<f32>,
    channels: usize,
    step: f64,
    phase: f64,
    block: usize,
    primed: bool,
    rate: usize,
    margin: usize,
    counted: usize,
    min_avail: usize,
    // Drift control: the fraction added to `step`, whether a finished correction
    // still waits for the phase to reach a whole frame, and the smallest fill left
    // after a read in the current control window.
    pull: f64,
    landing: bool,
    window: usize,
    lowest: usize,
}

/// `block` is the larger callback period, expressed in source frames.
pub(super) fn pipe(channels: usize, block: usize, from: u32, to: u32) -> (Producer<f32>, Reader) {
    let rate = from as usize;
    // The control loop keeps the fill left after a read at most `3 * block + margin`
    // (its upper edge plus one writer period before it reacts). Up to one more
    // period of phase spread and two of writes can arrive before the next read:
    // `6 * block + margin`. One more period and a further `max_margin` absorb
    // callback jitter, and re-priming (`2 * block + margin` plus a write) fits too.
    let capacity = 7 * block + 2 * max_margin(rate);
    let (writer, fifo) = RingBuffer::new(capacity * channels);
    let reader = Reader {
        fifo,
        channels,
        step: f64::from(from) / f64::from(to),
        phase: 0.0,
        block,
        primed: false,
        rate,
        margin: MIN_MARGIN,
        counted: 0,
        min_avail: usize::MAX,
        pull: 0.0,
        landing: false,
        window: 0,
        lowest: usize::MAX,
    };
    (writer, reader)
}

impl Reader {
    // Only the reader updates these counters. Measure the fill left after
    // consumption so a pull that nearly emptied the FIFO prevents over-trimming.
    // The drift loop may let the fill fall to `margin` above an underrun, so only
    // the part of the margin that the lowest fill did not use is trimmed: the
    // margin settles where the loop's low point keeps `rate / 500` to spare.
    fn update_margin(&mut self, frames: usize, remaining: usize) {
        if !self.primed {
            self.margin = (self.margin + self.rate / 200).min(max_margin(self.rate));
        } else {
            self.min_avail = self.min_avail.min(remaining);
            self.counted += frames;
            if self.counted < 20 * self.rate {
                return;
            }
            let excess = self.min_avail.min(self.margin).saturating_sub(self.rate / 500);
            self.margin = self.margin.saturating_sub(excess / 2).max(MIN_MARGIN);
        }
        self.counted = 0;
        self.min_avail = usize::MAX;
    }

    // Independent clocks drift, so the fill moves in steps of up to one writer
    // period as the callbacks slide past each other. After priming, the fill left
    // after a read lies in [block, 2 * block] plus the margin above its floor. Correct
    // only when it leaves [block + margin, 2 * block + margin]: below, one more
    // step still leaves `margin` before an underrun. Each correction runs until the
    // fill is back at the middle of that band.
    fn steer(&mut self) {
        let (b, m) = (self.block, self.margin);
        let low = self.lowest;
        if self.pull == 0.0 {
            if low < b + m {
                self.pull = -PULL;
            } else if low > 2 * b + m {
                self.pull = PULL;
            }
        } else if !self.landing {
            let middle = b + b / 2 + m;
            if (self.pull < 0.0 && low >= middle) || (self.pull > 0.0 && low <= middle) {
                // At equal rates end on a whole frame so samples pass through exactly.
                if self.step == 1.0 {
                    self.landing = true;
                } else {
                    self.pull = 0.0;
                }
            }
        }
    }

    // Prime with two periods so an early callback doesn't immediately underrun.
    // Correct gently for independent clock drift (see `steer`). With equal rates
    // and no correction in progress the samples pass through exactly.
    pub(super) fn read(&mut self, data: &mut [f32]) {
        let n = self.channels;
        let available = self.fifo.slots() / n;
        // The original two-period target already includes the baseline margin.
        let extra = self.margin - MIN_MARGIN;
        if !self.primed && available < 2 * self.block + extra {
            data.fill(0.0);
            return;
        }
        if !self.primed {
            self.primed = true;
            (self.pull, self.landing) = (0.0, false);
            (self.window, self.lowest) = (0, usize::MAX);
        }
        let Ok(chunk) = self.fifo.read_chunk(available * n) else {
            data.fill(0.0);
            return;
        };
        let (a, b) = chunk.as_slices();
        let sample = |k: usize| if k < a.len() { a[k] } else { b[k - a.len()] };
        let mut frames = 0;
        for frame in data.chunks_exact_mut(n) {
            let at = self.phase as usize;
            let fraction = self.phase.fract() as f32;
            if at + usize::from(fraction > 0.0) >= available {
                self.primed = false;
                break;
            }
            for (ch, out) in frame.iter_mut().enumerate() {
                let k = at * n + ch;
                let x = sample(k);
                *out = if fraction == 0.0 {
                    x
                } else {
                    x + (sample(k + n) - x) * fraction
                };
            }
            self.phase += self.step * (1.0 + self.pull);
            // The fraction moves by `PULL` per frame, so it passes within that of a
            // whole frame: snapping there bends one step by at most `1.5 * PULL`.
            if self.landing && (self.phase - self.phase.round()).abs() <= 1.5 * PULL {
                self.phase = self.phase.round();
                (self.pull, self.landing) = (0.0, false);
            }
            frames += 1;
        }
        data[frames * n..].fill(0.0);
        let consumed = (self.phase as usize).min(available);
        self.phase -= consumed as f64;
        chunk.commit(consumed * n);
        let remaining = available - consumed;
        if self.primed {
            self.lowest = self.lowest.min(remaining);
            self.window += frames;
            // Long enough to see every phase of the two callbacks, short against drift.
            if self.window >= (4 * self.block).max(self.rate / 20) {
                self.steer();
                (self.window, self.lowest) = (0, usize::MAX);
            }
        } else if self.step == 1.0 {
            // Restart on a whole frame after an underrun.
            self.phase = self.phase.floor();
        }
        self.update_margin(frames, remaining);
    }
}

pub(super) enum Endpoint {
    Input(Reader),
    Output(Producer<f32>),
}

pub(super) struct Route {
    pub ports: Ports,
    pub endpoint: Endpoint,
}

/// Preallocated outside all callbacks. A route occupies the same flat channel
/// range in every block until it is removed, with silence for unused channels.
pub(super) struct Mixer {
    input: Vec<f32>,
    output: Vec<f32>,
    scratch: Vec<f32>,
    main: usize,
}

impl Mixer {
    pub(super) fn new(main: usize) -> Self {
        Self {
            input: vec![0.0; FRAMES * MAX_CH],
            output: vec![0.0; FRAMES * MAX_CH],
            scratch: vec![0.0; FRAMES * MAX_CH],
            main,
        }
    }

    pub(super) fn render(
        &mut self,
        routes: &mut [Route],
        buffer: &mut [f32],
        mut process: impl FnMut(&[&[f32]], &mut [&mut [f32]], usize),
    ) {
        let (mut inputs, mut outputs) = (0, self.main);
        for route in routes.iter() {
            let end = route.ports.off + route.ports.n;
            match route.endpoint {
                Endpoint::Input(_) => inputs = inputs.max(end),
                Endpoint::Output(_) => outputs = outputs.max(end),
            }
        }

        for data in buffer.chunks_mut(FRAMES * self.main) {
            let frames = data.len() / self.main;
            if frames == 0 {
                data.fill(0.0);
                return;
            }
            self.input[..frames * inputs].fill(0.0);
            for route in routes.iter_mut() {
                let Endpoint::Input(reader) = &mut route.endpoint else {
                    continue;
                };
                let Ports { off, n } = route.ports;
                let scratch = &mut self.scratch[..frames * n];
                reader.read(scratch);
                for (i, frame) in scratch.chunks_exact(n).enumerate() {
                    for (ch, sample) in frame.iter().enumerate() {
                        self.input[(off + ch) * frames + i] = *sample;
                    }
                }
            }

            let mut ins: [&[f32]; MAX_CH] = [&[]; MAX_CH];
            let mut outs: [&mut [f32]; MAX_CH] = std::array::from_fn(|_| &mut [] as &mut [f32]);
            for (dest, lane) in ins[..inputs].iter_mut().zip(self.input.chunks_exact(frames)) {
                *dest = lane;
            }
            for (dest, lane) in outs[..outputs].iter_mut().zip(self.output.chunks_exact_mut(frames)) {
                *dest = lane;
            }
            process(&ins[..inputs], &mut outs[..outputs], frames);
            for (i, frame) in data.chunks_exact_mut(self.main).enumerate() {
                for (ch, sample) in frame.iter_mut().enumerate() {
                    *sample = outs[ch][i];
                }
            }
            for route in routes.iter_mut() {
                let Endpoint::Output(writer) = &mut route.endpoint else {
                    continue;
                };
                let Ports { off, n } = route.ports;
                let scratch = &mut self.scratch[..frames * n];
                for (i, frame) in scratch.chunks_exact_mut(n).enumerate() {
                    for (ch, sample) in frame.iter_mut().enumerate() {
                        *sample = outs[off + ch][i];
                    }
                }
                // The FIFO and all transfers contain whole interleaved frames.
                let _ = writer.push_partial_slice(scratch);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn underrun_restarts_window_and_stable_fill_reduces_margin() {
        let (mut tx, mut rx) = pipe(1, 64, 48000, 48000);
        tx.push_entire_slice(&[1.; 128]).unwrap();
        rx.read(&mut [0.; 64]);
        assert_eq!((rx.counted, rx.min_avail), (64, 64));
        rx.read(&mut [0.; 128]);
        assert!(!rx.primed);
        assert_eq!((rx.margin, rx.counted, rx.min_avail), (272, 0, usize::MAX));
        tx.push_entire_slice(&[1.; 128]).unwrap();
        rx.read(&mut [0.; 64]);
        assert!(!rx.primed);
        tx.push_entire_slice(&[1.; 240]).unwrap();
        rx.read(&mut [0.; 64]);
        assert!(rx.primed);
        rx.update_margin(20 * 48000 - 65, 196);
        assert_eq!(rx.margin, 272);
        rx.update_margin(1, 300);
        assert_eq!(rx.margin, 222); // (196 - 96) / 2
        rx.update_margin(20 * 48000, 40);
        assert_eq!(rx.margin, 222);
        // The drift loop may use all of the margin, so a high fill alone doesn't
        // trim it below what keeps `rate / 500` clear at the loop's low point.
        rx.update_margin(20 * 48000, 1000);
        assert_eq!(rx.margin, 159); // 222 - (222 - 96) / 2
        for _ in 0..20 {
            rx.update_margin(20 * 48000, 1000);
        }
        assert_eq!(rx.margin, 97);
    }

    #[test]
    fn interleaved_devices_keep_channel_order_and_holes() {
        let (mut source, input) = pipe(2, 2, 48000, 48000);
        source.push_entire_slice(&[1., 2., 3., 4., 5., 6., 7., 8.]).unwrap();
        let (output, mut sink) = pipe(1, 2, 48000, 48000);
        let mut routes = [
            Route {
                ports: Ports { off: 1, n: 2 },
                endpoint: Endpoint::Input(input),
            },
            Route {
                ports: Ports { off: 3, n: 1 },
                endpoint: Endpoint::Output(output),
            },
        ];
        let mut mixer = Mixer::new(2);
        let mut main = [0.; 8];
        mixer.render(&mut routes, &mut main, |ins, outs, frames| {
            assert_eq!(frames, 4);
            assert_eq!(ins[0], &[0.; 4]);
            outs[0].copy_from_slice(ins[2]);
            outs[1].copy_from_slice(ins[1]);
            outs[3].copy_from_slice(ins[2]);
        });
        assert_eq!(main, [2., 1., 4., 3., 6., 5., 8., 7.]);
        let mut extra = [0.; 4];
        sink.read(&mut extra);
        assert_eq!(extra, [2., 4., 6., 8.]);
        sink.read(&mut extra);
        assert_eq!(extra, [0.; 4]);
    }

    #[test]
    fn rate_conversion_keeps_fractional_position_between_callbacks() {
        let (mut tx, mut rx) = pipe(1, 2, 24000, 48000);
        tx.push_entire_slice(&[1., 3., 5., 7., 9., 11.]).unwrap();
        let mut samples = [0.; 6];
        rx.read(&mut samples[..3]);
        rx.read(&mut samples[3..]);
        assert_eq!(samples, [1., 2., 3., 4., 5., 6.]);
    }

    #[test]
    fn large_callbacks_are_split_without_truncating_the_tail() {
        let mut mixer = Mixer::new(2);
        let mut data = vec![0.; 2 * (FRAMES + 3)];
        let mut count = 0;
        mixer.render(&mut [], &mut data, |ins, outs, frames| {
            assert!(ins.is_empty());
            count += frames;
            outs[0].fill(1.);
            outs[1].fill(-1.);
        });
        assert_eq!(count, FRAMES + 3);
        assert!(data.as_chunks::<2>().0.iter().all(|f| *f == [1., -1.]));
    }

    #[test]
    fn slow_producer_drift_does_not_keep_underrunning() {
        const B: usize = 128;
        let (mut tx, mut rx) = pipe(1, B, 48000, 48000);
        let block = [1.; B];
        let mut out = [0.; B];
        let (mut next_push, mut next_read) = (0u64, 0u64);
        let (mut started, mut dropouts, mut in_dropout) = (false, 0, false);
        for read in 1..=75_000u32 {
            while next_push <= next_read {
                tx.push_entire_slice(&block).unwrap();
                next_push += 10_001;
            }
            rx.read(&mut out);
            next_read += 10_000;
            started |= out[0] == 1.;
            let silent = started && out.iter().any(|&x| x != 1.);
            if silent && !in_dropout {
                dropouts += 1;
                assert!(
                    dropouts < 2,
                    "second dropout at {:.0} s",
                    f64::from(read) * B as f64 / 48000.
                );
            }
            in_dropout = silent;
        }
    }

    struct Run {
        dropouts: usize,
        overflows: usize,
        mean_fill: f64,
    }

    /// Two free-running callbacks of `write` and `read` frames for 400 s, with
    /// the producer's clock off by `ppm`. The mean fill (second half) is taken before each read.
    fn free_run(channels: usize, (from, to): (u32, u32), (write, read): (usize, usize), ppm: f64) -> Run {
        let seconds = 400.;
        let block = write.max((read * from as usize).div_ceil(to as usize));
        let (mut tx, mut rx) = pipe(channels, block, from, to);
        let input = vec![1.; write * channels];
        let mut out = vec![0.; read * channels];
        let write_period = write as f64 / (f64::from(from) * (1. + ppm * 1e-6));
        let read_period = read as f64 / f64::from(to);
        let (mut next_write, mut t) = (0., 0.);
        let (mut started, mut silent) = (false, false);
        let mut run = Run {
            dropouts: 0,
            overflows: 0,
            mean_fill: 0.,
        };
        let mut count = 0.;
        while t < seconds {
            while next_write <= t {
                if tx.push_entire_slice(&input).is_err() {
                    run.overflows += 1;
                }
                next_write += write_period;
            }
            let fill = rx.fifo.slots() / channels;
            if t > seconds / 2. {
                run.mean_fill += fill as f64;
                count += 1.;
            }
            rx.read(&mut out);
            started |= out[0] == 1.;
            let now = started && out.iter().any(|&x| x != 1.);
            run.dropouts += usize::from(now && !silent);
            silent = now;
            t += read_period;
        }
        run.mean_fill /= count;
        run
    }

    #[test]
    fn constant_clock_offsets_never_underrun_or_overflow() {
        let cases = [
            (1, (48000, 48000), (128, 128)),
            (2, (48000, 48000), (64, 64)),
            (2, (48000, 48000), (1024, 1024)),
            (1, (48000, 48000), (512, 128)),
            (2, (48000, 48000), (128, 512)),
            (2, (44100, 48000), (256, 256)),
            (1, (48000, 44100), (64, 1024)),
        ];
        for (channels, rates, blocks) in cases {
            let block = blocks.0.max((blocks.1 * rates.0 as usize).div_ceil(rates.1 as usize));
            for ppm in [-1000., -100., 0., 100., 1000.] {
                let run = free_run(channels, rates, blocks, ppm);
                let what = format!("{channels} ch, {rates:?} Hz, {blocks:?} frames, {ppm} ppm");
                assert_eq!((run.dropouts, run.overflows), (0, 0), "{what}");
                // Latency stays near the two periods plus margin of priming.
                assert!(
                    run.mean_fill < 3.5 * block as f64,
                    "{what}: mean fill {:.0}",
                    run.mean_fill
                );
            }
        }
    }

    #[test]
    fn same_rate_passes_samples_exactly_after_a_drift_correction() {
        let (mut tx, mut rx) = pipe(1, 64, 48000, 48000);
        let ramp: Vec<f32> = (0..64 * 40).map(|k| k as f32).collect();
        tx.push_entire_slice(&ramp[..256]).unwrap();
        let mut out = [0.; 64];
        rx.read(&mut out);
        let mut next = 256;
        for _ in 0..30 {
            rx.read(&mut out);
            assert!(out.iter().all(|x| x.fract() == 0.0), "interpolated: {:?}", &out[..4]);
            tx.push_entire_slice(&ramp[next..next + 64]).unwrap();
            next += 64;
        }
    }

    #[test]
    fn a_finished_correction_lands_on_whole_frames_without_a_jump() {
        let (mut tx, mut rx) = pipe(1, 64, 48000, 48000);
        let ramp: Vec<f32> = (0..64 * 4000).map(|k| k as f32).collect();
        // Far above the band, so the reader speeds up until the fill is back.
        tx.push_entire_slice(&ramp[..384]).unwrap();
        let (mut out, mut next, mut last) = ([0.; 64], 384, -1.);
        let (mut pulled, mut exact) = (false, 0);
        for _ in 0..3000 {
            // A read that starts after the correction has ended must be exact.
            let settled = pulled && rx.pull == 0.;
            rx.read(&mut out);
            for &x in &out {
                assert!(last < 0. || (x - last - 1.).abs() < 0.01, "jump from {last} to {x}");
                last = x;
            }
            pulled |= rx.pull != 0.;
            if settled {
                assert!(out.iter().all(|x| x.fract() == 0.0), "interpolated: {:?}", &out[..4]);
                exact += 1;
            }
            tx.push_entire_slice(&ramp[next..next + 64]).unwrap();
            next += 64;
        }
        assert!(pulled && exact > 1000, "correction never ended");
        assert!(rx.fifo.slots() <= 64 + 64 + 64 / 2 + MIN_MARGIN);
    }
}
