use gpui::Window;
use objc2::{MainThreadMarker, rc::Retained};
use objc2_app_kit::{NSApplication, NSEvent, NSWindow};
use objc2_foundation::NSPoint;

/// The pointer offset uses AppKit screen coordinates so it stays stable as the
/// window moves between events or across displays.
pub struct WindowDrag {
    window: Retained<NSWindow>,
    offset: NSPoint,
}

impl WindowDrag {
    pub fn begin(window: &Window) -> Option<Self> {
        if window.is_fullscreen() {
            return None;
        }
        let window = NSApplication::sharedApplication(MainThreadMarker::new()?).keyWindow()?;
        let pointer = NSEvent::mouseLocation();
        let origin = window.frame().origin;
        Some(Self {
            window,
            offset: NSPoint::new(pointer.x - origin.x, pointer.y - origin.y),
        })
    }

    pub fn move_to_pointer(&self) {
        let pointer = NSEvent::mouseLocation();
        self.window.setFrameOrigin(NSPoint::new(
            pointer.x - self.offset.x,
            pointer.y - self.offset.y,
        ));
    }
}
