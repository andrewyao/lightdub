//! Lets the recording panel sit over the macOS menu bar, which normal window positioning cannot do.

/// Float the window above the menu bar and put its top edge on the top of the screen.
#[cfg(target_os = "macos")]
pub fn pin_to_screen_top(frame: &eframe::Frame) {
    use objc2_app_kit::NSView;
    use objc2_foundation::NSPoint;
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    // One above NSMainMenuWindowLevel (24).
    const ABOVE_MENU_BAR: isize = 25;

    let Ok(handle) = frame.window_handle() else { return };
    let RawWindowHandle::AppKit(handle) = handle.as_raw() else { return };
    // SAFETY: the handle comes from the live eframe window and this runs on the main thread.
    let view: &NSView = unsafe { handle.ns_view.cast::<NSView>().as_ref() };
    let Some(window) = view.window() else { return };
    let Some(screen) = window.screen() else { return };

    window.setLevel(ABOVE_MENU_BAR);
    let top = screen.frame().origin.y + screen.frame().size.height;
    let current = window.frame();
    if (current.origin.y + current.size.height - top).abs() > 0.5 {
        window.setFrameTopLeftPoint(NSPoint::new(current.origin.x, top));
    }
}

#[cfg(not(target_os = "macos"))]
pub fn pin_to_screen_top(_frame: &eframe::Frame) {}
