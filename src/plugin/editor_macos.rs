//! Cocoa editor windows. VST3's NSView platform and 64-bit VST2 both take a parent
//! NSView, with sizes expressed in points. All window operations run on the main thread.
use super::host_thread;
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{DefinedClass, MainThreadOnly, define_class, msg_send};
use objc2_app_kit::{NSBackingStoreType, NSView, NSWindow, NSWindowDelegate, NSWindowStyleMask};
use objc2_foundation::{
    MainThreadMarker, NSNotification, NSObject, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString,
};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

/// The plugin's editor callbacks.
pub trait Client {
    /// Close the plugin view before destroying its parent.
    fn on_close(&mut self);
    /// The user resized the content view.
    fn on_resize(&mut self, _w: u32, _h: u32) {}
}

/// Identifies one editor for its entire lifetime, including queued notifications.
pub type WinId = u64;

define_class!(
    // SAFETY: NSObject has no subclassing requirements. Delegate is main-thread only.
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[ivars = WinId]
    #[name = "BubbletonEditorDelegate"]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}
    unsafe impl NSWindowDelegate for Delegate {
        #[unsafe(method(windowShouldClose:))]
        fn should_close(&self, _sender: &NSWindow) -> bool {
            // Let the plugin detach first. Defer so the delegate is not released
            // from inside its own Objective-C method.
            let id = *self.ivars();
            host_thread::post(move || {
                if let Some(editor) = get(id) {
                    editor.client.borrow_mut().on_close();
                }
            });
            false
        }

        #[unsafe(method(windowDidResize:))]
        fn resized(&self, _notification: &NSNotification) {
            let id = *self.ivars();
            host_thread::post(move || {
                if let Some(editor) = get(id) {
                    let size = editor.view.frame().size;
                    if editor.size.replace(size) != size {
                        editor
                            .client
                            .borrow_mut()
                            .on_resize(size.width as u32, size.height as u32);
                    }
                }
            });
        }
    }
);

struct Editor {
    window: Retained<NSWindow>,
    view: Retained<NSView>,
    // NSWindow holds a weak reference.
    _delegate: Retained<Delegate>,
    client: RefCell<Box<dyn Client>>,
    size: Cell<NSSize>,
}

thread_local! {
    static NEXT: Cell<WinId> = const { Cell::new(1) };
    static EDITORS: RefCell<HashMap<WinId, Rc<Editor>>> = RefCell::default();
}

// Release the table borrow before entering AppKit or calling a plugin.
fn get(id: WinId) -> Option<Rc<Editor>> {
    EDITORS.with_borrow(|map| map.get(&id).cloned())
}

fn size(w: u32, h: u32) -> NSSize {
    NSSize::new(w.clamp(50, 32767) as f64, h.clamp(50, 32767) as f64)
}

/// Create a hidden parent view on the AppKit thread.
pub fn create(title: &str, w: u32, h: u32, resizable: bool, client: Box<dyn Client>) -> Result<WinId, String> {
    let mtm = MainThreadMarker::new().ok_or("Plugin editors require the main thread")?;
    let id = NEXT.with(|n| n.replace(n.get() + 1));
    let mut style = NSWindowStyleMask::Titled | NSWindowStyleMask::Closable | NSWindowStyleMask::Miniaturizable;
    if resizable {
        style |= NSWindowStyleMask::Resizable;
    }
    let size = size(w, h);
    // SAFETY: the editor owns the window. Disable AppKit releasing it a second time on close.
    let window = unsafe {
        let window = NSWindow::initWithContentRect_styleMask_backing_defer(
            NSWindow::alloc(mtm),
            NSRect::new(NSPoint::new(0.0, 0.0), size),
            style,
            NSBackingStoreType::Buffered,
            false,
        );
        window.setReleasedWhenClosed(false);
        window
    };
    let view = window.contentView().ok_or("No content view for plugin editor")?;
    let delegate = Delegate::alloc(mtm).set_ivars(id);
    // SAFETY: Delegate inherits NSObject's init.
    let delegate: Retained<Delegate> = unsafe { msg_send![super(delegate), init] };
    window.setTitle(&NSString::from_str(title));
    window.center();
    window.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    let editor = Rc::new(Editor {
        window,
        view,
        _delegate: delegate,
        client: RefCell::new(client),
        size: Cell::new(size),
    });
    EDITORS.with_borrow_mut(|map| map.insert(id, editor));
    Ok(id)
}

/// Borrow the NSView until the plugin has detached.
pub fn parent(id: WinId) -> *mut std::ffi::c_void {
    get(id).map_or(std::ptr::null_mut(), |e| Retained::as_ptr(&e.view).cast_mut().cast())
}

/// Apply a size requested by the plugin without echoing it back as a user resize.
pub fn resize(id: WinId, w: u32, h: u32) {
    if let Some(editor) = get(id) {
        let size = size(w, h);
        editor.size.set(size);
        if editor.view.frame().size != size {
            editor.window.setContentSize(size);
        }
    }
}

/// Show the newly attached editor.
pub fn show(id: WinId) {
    if let Some(editor) = get(id) {
        editor.window.makeKeyAndOrderFront(None);
    }
}

/// Focus an existing editor.
pub fn raise(id: WinId) {
    show(id);
}

/// Close a detached editor and discard any later queued notifications.
pub fn destroy(id: WinId) {
    if let Some(editor) = EDITORS.with_borrow_mut(|map| map.remove(&id)) {
        editor.window.setDelegate(None);
        editor.window.close();
    }
}

/// Hide editors when the main window is hidden.
pub fn hide_all() {
    for editor in all() {
        editor.window.orderOut(None);
    }
}

/// Restore the editors behind the main window.
pub fn show_all() {
    for editor in all() {
        editor.window.orderFront(None);
    }
}

fn all() -> Vec<Rc<Editor>> {
    EDITORS.with_borrow(|map| map.values().cloned().collect())
}
