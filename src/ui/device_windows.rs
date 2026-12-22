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

    /// Return whether an editor changed the session.
    pub fn show(
        &mut self,
        ctx: &Context,
        channels: &[Channel],
        builder: ViewportBuilder,
        mut draw: impl FnMut(&mut Ui, &DeviceRef, &mut T) -> bool,
    ) -> bool {
        let mut changed = false;
        self.0.retain_mut(|(weak, state)| {
            let Some(dev) = weak.upgrade() else { return false };
            // The engine can still hold a removed device until the next rebuild.
            if !channels.iter().any(|ch| {
                let mut found = false;
                device::for_each(&ch.live, &mut |d| found |= Arc::ptr_eq(d, &dev));
                found
            }) {
                return false;
            }
            let viewport = id(&dev);
            let mut builder = builder.clone();
            if let Some(title) = &mut builder.title {
                *title = format!("{} {:x}", title, viewport.0.value());
            }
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
