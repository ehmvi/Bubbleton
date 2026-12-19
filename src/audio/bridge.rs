//! CoreAudio devices run independent interleaved callbacks. Only the main output
//! calls the engine. Each other stream has a bounded single-producer FIFO.
use super::MAX_CH;
use crate::engine::Ports;
use rtrb::{Consumer, Producer, RingBuffer};

// Cap scratch space even when a device delivers an unusually large buffer.
const FRAMES: usize = 1024;
const MIN_MARGIN: usize = 32;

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
}

/// `block` is the larger callback period, expressed in source frames.
pub(super) fn pipe(channels: usize, block: usize, from: u32, to: u32) -> (Producer<f32>, Reader) {
    let rate = from as usize;
    // Leave room to re-prime even after repeated underruns at tiny periods.
    let capacity = (6 * block).max(3 * block + rate / 10);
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
    };
    (writer, reader)
}

impl Reader {
    // Only the reader updates these counters. Measure the fill left after
    // consumption so a pull that nearly emptied the FIFO prevents over-trimming.
    fn update_margin(&mut self, frames: usize, remaining: usize) {
        if !self.primed {
            self.margin = (self.margin + self.rate / 200).min((self.rate / 10).max(MIN_MARGIN));
        } else {
            self.min_avail = self.min_avail.min(remaining);
            self.counted += frames;
            if self.counted < 20 * self.rate {
                return;
            }
            let excess = self.min_avail.saturating_sub(self.rate / 500);
            self.margin = self.margin.saturating_sub(excess / 2).max(MIN_MARGIN);
        }
        self.counted = 0;
        self.min_avail = usize::MAX;
    }

    // Prime with two periods so an early callback doesn't immediately underrun.
    // Outside the normal fill range, gently correct for independent clock drift.
    // With synchronous devices of the same rate the samples pass through exactly.
    pub(super) fn read(&mut self, data: &mut [f32]) {
        let n = self.channels;
        let available = self.fifo.slots() / n;
        // The original two-period target already includes the baseline margin.
        let extra = self.margin - MIN_MARGIN;
        if !self.primed && available < 2 * self.block + extra {
            data.fill(0.0);
            return;
        }
        self.primed = true;
        let step = self.step
            * if available > 3 * self.block + extra {
                1.001
            } else if available < self.block + extra {
                0.999
            } else {
                1.0
            };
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
            self.phase += step;
            frames += 1;
        }
        data[frames * n..].fill(0.0);
        let consumed = (self.phase as usize).min(available);
        self.phase -= consumed as f64;
        chunk.commit(consumed * n);
        self.update_margin(frames, available - consumed);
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
        rx.update_margin(20 * 48000, 1000);
        assert_eq!(rx.margin, MIN_MARGIN);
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
}
