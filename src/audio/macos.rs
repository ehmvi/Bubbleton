//! CoreAudio and CoreMIDI. Each selected device gets an AudioUnit. The main
//! output drives the engine and all other units transfer audio via `bridge`.
use super::bridge::{Endpoint, Mixer, Route, pipe};
use super::{CLIENT_NAME, Dev, Held, Info, MAX_CH, MAX_EVENTS, channel_msg, denormals_off, make_info, plugged};
use crate::engine::{EngineHandle, Ports};
use crate::midi::Shared;
use crate::model::AudioCfg;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{BufferSize, Device, ErrorKind, Stream, StreamConfig, SupportedBufferSize, SupportedStreamConfigRange};
use midir::{Ignore, MidiInput, MidiInputConnection};
use parking_lot::Mutex;
use std::cell::Cell;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Retry when a CoreAudio output becomes available.
pub const NO_SERVER: &str = "No output device";

struct Hardware {
    device: Device,
    dev: Dev,
    input: bool,
    formats: Vec<SupportedStreamConfigRange>,
}

impl Hardware {
    fn new(device: Device, input: bool) -> Option<Self> {
        // CoreAudio's stream configuration counts all channels, including
        // every subdevice of an aggregate. Never open an output as a tap.
        let formats: Vec<_> = if input {
            device.supported_input_configs().ok()?.collect()
        } else {
            device.supported_output_configs().ok()?.collect()
        };
        let channels = usize::from(formats.first()?.channels());
        if !(1..=MAX_CH).contains(&channels) {
            return None;
        }
        let name = device.description().ok()?.name().to_owned();
        Some(Self {
            device,
            dev: Dev { name, channels },
            input,
            formats,
        })
    }

    fn supports(&self, rate: u32) -> bool {
        self.formats
            .iter()
            .any(|f| (f.min_sample_rate()..=f.max_sample_rate()).contains(&rate))
    }

    fn config(&self, rate: u32, block: usize) -> StreamConfig {
        let format = self.formats[0];
        let sample_rate = if rate != 0 && self.supports(rate) {
            rate
        } else {
            let default = if self.input {
                self.device.default_input_config()
            } else {
                self.device.default_output_config()
            };
            default.map_or(format.min_sample_rate(), |c| c.sample_rate()).max(1)
        };
        let buffer_size = match *format.buffer_size() {
            SupportedBufferSize::Range { min, max } if block != 0 && min < max => {
                BufferSize::Fixed(u32::try_from(block).unwrap_or(max).clamp(min, max))
            }
            _ => BufferSize::Default,
        };
        StreamConfig {
            channels: format.channels(),
            sample_rate,
            buffer_size,
        }
    }

    /// The callback size a stream opened with `config` may use: the size it asked for,
    /// or else the largest the device supports, so a bridge sized from it never runs short.
    fn period(&self, config: &StreamConfig) -> usize {
        match (config.buffer_size, *self.formats[0].buffer_size()) {
            (BufferSize::Fixed(n), _) => n as usize,
            (BufferSize::Default, SupportedBufferSize::Range { max, .. }) if max > 0 => max as usize,
            // CoreAudio reports a range for every device; this is its usual slice limit.
            (BufferSize::Default, _) => 4096,
        }
    }
}

fn hardware(input: bool) -> impl Iterator<Item = Hardware> {
    cpal::default_host()
        .devices()
        .into_iter()
        .flatten()
        .filter_map(move |device| Hardware::new(device, input))
}

fn named(name: &str, input: bool) -> Option<Hardware> {
    if name.is_empty() {
        return None;
    }
    hardware(input).find(|hw| hw.dev.name == name)
}

/// Physical, aggregate and virtual CoreAudio devices, in system order.
pub fn devices(is_input: bool) -> Vec<Dev> {
    hardware(is_input).map(|hw| hw.dev).collect()
}

/// Strip routing can use any CoreAudio device, including a virtual driver.
pub fn all_sources(is_input: bool) -> Vec<Dev> {
    devices(is_input)
}

/// The UI also checks for an available playback device before retrying.
pub fn server_reachable() -> bool {
    cpal::default_host().devices().is_ok()
}

/// CoreMIDI sources listed by the names shown in Audio MIDI Setup.
pub fn midi_inputs() -> Vec<String> {
    let Ok(client) = MidiInput::new(CLIENT_NAME) else {
        return Vec::new();
    };
    let mut names: Vec<String> = client.ports().iter().filter_map(|p| client.port_name(p).ok()).collect();
    crate::midi::clean_port_names(&mut names);
    names
}

fn error_callback(restart: Arc<AtomicBool>) -> impl FnMut(cpal::Error) {
    move |error| {
        if !matches!(error.kind(), ErrorKind::Xrun | ErrorKind::RealtimeDenied) {
            restart.store(true, Ordering::Relaxed);
        }
    }
}

struct SideStream {
    name: String,
    input: bool,
    ports: Ports,
    _stream: Stream,
}

/// An open CoreMIDI source and what it holds down.
struct MidiPort {
    name: String,
    held: Arc<Mutex<Held>>,
    connection: MidiInputConnection<()>,
}

/// Streams live on the control side. Only FIFO endpoints and flat channel
/// ranges are shared with the main audio callback.
pub struct Backend {
    // Drop the clock first, then the side streams and FIFO endpoints.
    output: Stream,
    sides: Vec<SideStream>,
    routes: Arc<Mutex<Vec<Route>>>,
    info: Info,
    main_in: String,
    requested_out: String,
    missing: Vec<(String, bool)>,
    restart: Arc<AtomicBool>,
    last_poll: Cell<Instant>,
    extra_poll: Cell<Instant>,
    midi_poll: Cell<Instant>,
    midi_tx: crossbeam_channel::Sender<[u8; 3]>,
    midi_ports: Vec<MidiPort>,
    wanted_midi: Vec<String>,
    available_midi: Vec<String>,
}

impl Backend {
    /// Start playback on the requested device or the system default. An
    /// absent input gives zero input channels, never a different microphone.
    pub fn start(cfg: &AudioCfg, engine: EngineHandle, midi: Arc<Shared>) -> Result<Self, String> {
        let hw = named(&cfg.wasapi_out, false)
            .or_else(|| Hardware::new(cpal::default_host().default_output_device()?, false))
            .or_else(|| hardware(false).next())
            .ok_or(NO_SERVER)?;
        let config = hw.config(cfg.sr, cfg.block);
        let restart = Arc::new(AtomicBool::new(false));
        let routes = Arc::new(Mutex::new(Vec::new()));
        let endpoints = routes.clone();
        let (midi_tx, midi_rx) = crossbeam_channel::bounded(MAX_EVENTS);
        let mut mixer = Mixer::new(hw.dev.channels);
        let mut events = Vec::with_capacity(MAX_EVENTS);

        let output = hw
            .device
            .build_output_stream(
                config,
                move |data: &mut [f32], _| {
                    denormals_off();
                    let (Some(mut routes), Some(mut engine)) = (endpoints.try_lock(), engine.engine.try_lock()) else {
                        data.fill(0.);
                        return;
                    };
                    mixer.render(&mut routes, data, |ins, outs, frames| {
                        events.clear();
                        for msg in midi_rx.try_iter().take(MAX_EVENTS) {
                            if midi.from_audio(msg) {
                                events.push(msg);
                            }
                        }
                        engine.process(ins, outs, frames, &events);
                    });
                },
                error_callback(restart.clone()),
                None,
            )
            .map_err(|e| format!("{}: {e}", hw.dev.name))?;
        let block = output
            .buffer_size()
            .ok()
            .filter(|&n| n > 0)
            .map_or_else(|| hw.period(&config), |n| n as usize);
        let input = named(&cfg.wasapi_in, true);
        let in_ch = input.as_ref().map_or(0, |h| h.dev.channels);
        let mut info = make_info(config.sample_rate, block, in_ch, hw.dev.channels, &hw.dev.name);
        info.rates.retain(|&r| r == config.sample_rate || hw.supports(r));
        if let SupportedBufferSize::Range { min, max } = *hw.formats[0].buffer_size() {
            info.blocks
                .retain(|&n| n == block || (min as usize..=max as usize).contains(&n));
        }
        if in_ch != 0 {
            // Nominal extra period reserved for separate capture and playback callbacks.
            info.latency_ms += 1000. * block as f64 / info.sr;
        }
        let mut backend = Self {
            output,
            sides: Vec::new(),
            routes,
            info,
            main_in: cfg.wasapi_in.clone(),
            requested_out: cfg.wasapi_out.clone(),
            missing: Vec::new(),
            restart,
            last_poll: Cell::new(Instant::now()),
            extra_poll: Cell::new(Instant::now()),
            midi_poll: Cell::new(Instant::now()),
            midi_tx,
            midi_ports: Vec::new(),
            wanted_midi: Vec::new(),
            available_midi: Vec::new(),
        };
        if let Some(input) = input {
            backend
                .connect(input, 0)
                .map_err(|e| format!("{}: {e}", cfg.wasapi_in))?;
        }
        backend.output.play().map_err(|e| e.to_string())?;
        Ok(backend)
    }

    /// The active output's rate and actual hardware buffer size.
    pub fn info(&self) -> &Info {
        &self.info
    }

    /// The largest block devices and the engine are prepared for.
    pub fn max_block(&self) -> usize {
        self.info.block
    }

    fn connect(&mut self, hw: Hardware, off: usize) -> Result<(), cpal::Error> {
        let sr = self.info.sr as u32;
        let config = hw.config(sr, self.info.block);
        let n = hw.dev.channels;
        let period = hw.period(&config);
        // Size the FIFO in frames of the writing device.
        let (from, to, producer_block, consumer_block) = if hw.input {
            (config.sample_rate, sr, period, self.info.block)
        } else {
            (sr, config.sample_rate, self.info.block, period)
        };
        let block = producer_block
            .max((consumer_block * from as usize).div_ceil(to as usize))
            .clamp(1, 16384);
        let (mut writer, mut reader) = pipe(n, block, from, to);
        let error = error_callback(self.restart.clone());
        let (stream, endpoint) = if hw.input {
            let stream = hw.device.build_input_stream(
                config,
                move |data: &[f32], _| {
                    let _ = writer.push_partial_slice(data);
                },
                error,
                None,
            )?;
            (stream, Endpoint::Input(reader))
        } else {
            let stream =
                hw.device
                    .build_output_stream(config, move |data: &mut [f32], _| reader.read(data), error, None)?;
            (stream, Endpoint::Output(writer))
        };
        stream.play()?;
        let ports = Ports { off, n };
        self.sides.push(SideStream {
            name: hw.dev.name,
            input: hw.input,
            ports,
            _stream: stream,
        });
        self.routes.lock().push(Route { ports, endpoint });
        Ok(())
    }

    /// Keep surviving streams running and open only newly requested devices.
    pub fn set_extra(&mut self, wanted: &[(String, bool)]) {
        // Don't reuse a removed port in the same update. The engine can still
        // have the old routing until the UI installs its new strip configs.
        let mut next = [self.info.out_ch, self.info.in_ch];
        for i in (0..self.sides.len()).rev() {
            let side = &self.sides[i];
            let end = &mut next[usize::from(side.input)];
            *end = (*end).max(side.ports.off + side.ports.n);
            if !(side.input && side.name == self.main_in)
                && !wanted
                    .iter()
                    .any(|(name, input)| *name == side.name && *input == side.input)
            {
                self.routes.lock().swap_remove(i);
                self.sides.swap_remove(i);
            }
        }
        self.missing.clear();
        for (name, input) in wanted {
            if name.is_empty() || self.ports(name, *input).n != 0 {
                continue;
            }
            let Some(hw) = named(name, *input) else {
                self.missing.push((name.clone(), *input));
                continue;
            };
            let off = &mut next[usize::from(*input)];
            let n = hw.dev.channels;
            if *off + n <= MAX_CH {
                match self.connect(hw, *off) {
                    Ok(()) => *off += n,
                    Err(e) => eprintln!("bubbleton: could not open {name}: {e}"),
                }
            }
        }
    }

    /// An empty name always means the selected main device in that direction.
    pub fn ports(&self, dev: &str, is_input: bool) -> Ports {
        if !is_input && (dev.is_empty() || dev == self.info.out_name) {
            return Ports {
                off: 0,
                n: self.info.out_ch,
            };
        }
        let name = if dev.is_empty() { &self.main_in } else { dev };
        self.sides
            .iter()
            .find(|s| s.input == is_input && s.name == name)
            .map_or(Ports::default(), |s| s.ports)
    }

    /// CoreAudio signals disconnections and changes to the default output.
    /// Poll only for changes that don't reach an open audio unit.
    pub fn restart_wanted(&self) -> bool {
        if self.restart.load(Ordering::Relaxed) {
            return true;
        }
        if self.last_poll.get().elapsed() < Duration::from_secs(1) {
            return false;
        }
        self.last_poll.set(Instant::now());
        self.info.in_ch == 0 && named(&self.main_in, true).is_some()
            || self.requested_out != self.info.out_name && named(&self.requested_out, false).is_some()
    }

    /// A ticked controller was plugged in or unplugged since `set_midi_inputs`, which the caller
    /// should then call again. Audio keeps running.
    pub fn midi_changed(&self) -> bool {
        if self.wanted_midi.is_empty() || self.midi_poll.get().elapsed() < Duration::from_secs(1) {
            return false;
        }
        self.midi_poll.set(Instant::now());
        plugged(&self.wanted_midi, &self.available_midi, &midi_inputs())
    }

    /// A named strip device that was missing is now available.
    pub fn devices_changed(&self) -> bool {
        if self.missing.is_empty() || self.extra_poll.get().elapsed() < Duration::from_secs(1) {
            return false;
        }
        self.extra_poll.set(Instant::now());
        self.missing.iter().any(|(name, input)| named(name, *input).is_some())
    }

    /// Open one CoreMIDI connection per selected source. MIDI callbacks only
    /// enqueue short channel messages. Mapping happens on the audio thread.
    /// Sources that were open and are still there stay open.
    pub fn set_midi_inputs(&mut self, names: &[String]) -> Vec<String> {
        let now = if names.is_empty() { Vec::new() } else { midi_inputs() };
        let (keep, gone): (Vec<_>, Vec<_>) = std::mem::take(&mut self.midi_ports)
            .into_iter()
            .partition(|p| names.contains(&p.name) && now.contains(&p.name) && self.available_midi.contains(&p.name));
        self.midi_ports = keep;
        for port in gone {
            // Closed first, so nothing is pressed after the release.
            drop(port.connection);
            for msg in port.held.lock().releases() {
                let _ = self.midi_tx.try_send(msg);
            }
        }
        self.wanted_midi = names.to_vec();
        self.available_midi = now;
        let mut errors = Vec::new();
        for name in names {
            if self.midi_ports.iter().any(|p| p.name == *name) {
                continue;
            }
            let Ok(mut client) = MidiInput::new(CLIENT_NAME) else {
                errors.push(format!("{name} (unavailable)"));
                continue;
            };
            let Some(port) = client.ports().into_iter().find(|p| {
                client
                    .port_name(p)
                    .is_ok_and(|n| crate::midi::clean_port_name(&n) == name.as_str())
            }) else {
                errors.push(format!("{name} (not connected)"));
                continue;
            };
            client.ignore(Ignore::All);
            let tx = self.midi_tx.clone();
            let held = Arc::new(Mutex::new(Held::default()));
            let keys = held.clone();
            match client.connect(
                &port,
                CLIENT_NAME,
                move |_, bytes, _| {
                    if let Some(msg) = channel_msg(bytes) {
                        keys.lock().follow(msg);
                        let _ = tx.try_send(msg);
                    }
                },
                (),
            ) {
                Ok(connection) => self.midi_ports.push(MidiPort {
                    name: name.clone(),
                    held,
                    connection,
                }),
                Err(_) => errors.push(format!("{name} (in use?)")),
            }
        }
        errors
    }

    /// Number of connected MIDI inputs.
    pub fn midi_open(&self) -> usize {
        self.midi_ports.len()
    }
}
