//! Immediate editors live in App, so a new eframe context after a trip to
//! the tray can recreate them. Neither the window nor its state owns the device.
use super::Channel;
use crate::device::{self, Device, DeviceRef};
use eframe::egui::{Context, Ui, ViewportBuilder, ViewportCommand, ViewportId};
use std::sync::{Arc, Weak};

/// Per-instance UI state, independent of the current strip or visible rack chain.
#[derive(Default)]
pub(super) struct Windows<T>(Vec<(Weak<Device>, T)>);

fn id(dev: &DeviceRef) -> ViewportId {
    ViewportId::from_hash_of(("builtin", Arc::as_ptr(dev)))
}

impl<T: Default> Windows<T> {
    /// Whether there are any requested windows.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Raise the existing window or queue a new one.
    pub fn open(&mut self, ctx: &Context, dev: &DeviceRef) {
        let device = Arc::downgrade(dev);
        if self.0.iter().any(|(d, _)| d.ptr_eq(&device)) {
            ctx.send_viewport_cmd_to(id(dev), ViewportCommand::Focus);
        } else {
            self.0.push((device, T::default()));
        }
    }

    /// Return whether an editor changed the session. Each window is titled with `title`
    /// followed by the name of the strip that holds its device.
    pub fn show(
        &mut self,
        ctx: &Context,
        channels: &[Channel],
        title: &str,
        builder: ViewportBuilder,
        mut draw: impl FnMut(&mut Ui, &DeviceRef, &mut T) -> bool,
    ) -> bool {
        let mut changed = false;
        self.0.retain_mut(|(weak, state)| {
            let Some(dev) = weak.upgrade() else { return false };
            // The engine can still hold a removed device until the next rebuild.
            let Some(strip) = channels.iter().find(|ch| {
                let mut found = false;
                device::for_each(&ch.live, &mut |d| found |= Arc::ptr_eq(d, &dev));
                found
            }) else {
                return false;
            };
            let viewport = id(&dev);
            let builder = builder.clone().with_title(format!("{title} {}", strip.s.name));
            ctx.show_viewport_immediate(viewport, builder, |ui, _| {
                if ui.input(|i| i.viewport().close_requested()) {
                    return false;
                }
                changed |= draw(ui, &dev, state);
                true
            })
        });
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        device::Live,
        model::{BUILTIN_2A, PluginDesc, Session},
        ui::App,
    };

    #[test]
    fn one_editor_per_live_device_across_contexts() {
        let desc = PluginDesc::builtin(BUILTIN_2A, "RL-2A");
        let a = device::load(&desc, 48000.0, 128).unwrap();
        let b = device::load(&desc, 48000.0, 128).unwrap();
        let mut app = App::blank(Session::default());
        app.chans[0].live = vec![Live::Dev(a.clone()), Live::Rack(vec![vec![Some(b.clone())]])];
        let ctx = Context::default();
        let mut windows = Windows::<usize>::default();
        windows.open(&ctx, &a);
        windows.open(&ctx, &a);
        windows.open(&ctx, &b);
        assert_eq!(windows.0.len(), 2);
        let mut frame = |ctx: &Context, channels: &[Channel]| {
            ctx.run_ui(Default::default(), |_| {
                windows.show(ctx, channels, "RL-2A", ViewportBuilder::default(), |_, _, counter| {
                    *counter += 1;
                    false
                });
            })
            .textures_delta
            .clear();
            windows.0.iter().map(|(_, n)| *n).collect::<Vec<_>>()
        };
        let before = frame(&ctx, &app.chans);
        app.chans[0].live.remove(0);
        let after = frame(&Context::default(), &app.chans);
        assert_eq!(after.len(), 1);
        assert!(after[0] > before[1]);
        app.chans[0].live.clear();
        assert!(frame(&ctx, &app.chans).is_empty());
    }

    #[test]
    fn window_title_names_the_device_and_its_strip() {
        let desc = PluginDesc::builtin(BUILTIN_2A, "RL-2A");
        let dev = device::load(&desc, 48000.0, 128).unwrap();
        let mut app = App::blank(Session::default());
        app.chans[0].s.name = "Vocals".into();
        app.chans[0].live = vec![Live::Dev(dev.clone())];
        let ctx = Context::default();
        let mut windows = Windows::<()>::default();
        windows.open(&ctx, &dev);
        // An embedded window is laid out invisibly on its first frame.
        let titles = (0..2).map(|_| {
            let mut out = ctx.run_ui(Default::default(), |_| {
                windows.show(&ctx, &app.chans, "RL-2A", ViewportBuilder::default(), |_, _, _| false);
            });
            out.textures_delta.clear();
            out.shapes
                .iter()
                .any(|s| matches!(&s.shape, eframe::egui::Shape::Text(t) if t.galley.text() == "RL-2A Vocals"))
        });
        assert_eq!(titles.last(), Some(true));
    }
}
