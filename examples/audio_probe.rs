//! Lists what `bubbleton::audio` sees: devices, all sources, MIDI inputs. Never activates a client,
//! never connects to an audio or MIDI device.
//! Run: `cargo run --example audio_probe`.
fn main() {
    for is_input in [true, false] {
        let dir = if is_input { "capture" } else { "playback" };
        println!("{dir} devices:");
        for d in bubbleton::audio::devices(is_input) {
            println!("  {} ({} ch)", d.name, d.channels);
        }
        println!("{dir} sources (all devices):");
        for d in bubbleton::audio::all_sources(is_input) {
            println!("  {} ({} ch)", d.name, d.channels);
        }
    }
    println!("MIDI inputs:");
    for n in bubbleton::audio::midi_inputs() {
        println!("  {n}");
    }
}
