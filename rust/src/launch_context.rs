//! Launch contexts that let launched apps take focus, mirroring
//! `ulauncher/utils/launch_context.py`.
//!
//! GTK asks the compositor for an xdg-activation token tied to the last input on
//! the focused surface, so a startup ID must be requested before Ulauncher's window
//! hides. Under XWayland it is an X11 startup ID, which Mutter also accepts as an
//! activation token.

use std::cell::Cell;

use gio::prelude::*;

thread_local! {
    /// Only touched from the UI thread, like the Python module-level flag.
    static ACTIVATION_PENDING: Cell<bool> = const { Cell::new(false) };
}

/// A launch context tied to the current display, or a detached one when there is
/// no display (the CLI and tests).
///
/// The caller must be the UI thread: this reads the GDK display.
pub fn get_launch_context() -> gio::AppLaunchContext {
    // `gdk::Display::default()` panics when GDK never initialized, but the plain
    // C call just returns NULL, which is what the CLI and tests get.
    let display: Option<gdk::Display> =
        unsafe { glib::translate::from_glib_none(gdk::ffi::gdk_display_get_default()) };
    if let Some(display) = display {
        ACTIVATION_PENDING.with(|pending| pending.set(true));
        if let Some(context) = display.app_launch_context() {
            return context.upcast();
        }
    }
    gio::AppLaunchContext::new()
}

/// Whether a launch context was handed out since the last call.
///
/// Ulauncher uses this to decide whether the compositor will animate the window
/// away, which changes how the window may be hidden.
pub fn take_activation_pending() -> bool {
    ACTIVATION_PENDING.with(|pending| pending.replace(false))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn activation_flag_is_one_shot() {
        ACTIVATION_PENDING.with(|pending| pending.set(true));
        assert!(take_activation_pending());
        assert!(!take_activation_pending());
    }

    #[test]
    fn detached_context_without_a_display() {
        // Tests never run with a GDK display, so this exercises the fallback.
        let context = get_launch_context();
        assert!(context
            .startup_notify_id(None::<&gio::AppInfo>, &[])
            .is_none());
    }
}
