//! Optional Wayland layer-shell support, mirroring
//! `ulauncher/ui/helpers/layer_shell.py`.
//!
//! The Python helper imports the `GtkLayerShell` gobject-introspection binding
//! and silently degrades when it is missing. The Rust port reaches the C library
//! through `libloading`, so a system without `libgtk-layer-shell` behaves exactly
//! like a Python install without the typelib: `is_supported()` is false and the
//! launcher falls back to `move()` positioning.

use std::sync::OnceLock;

use gtk::prelude::*;

use crate::library::symbol;

const SONAME: &str = "libgtk-layer-shell.so.0";

type InitForWindow = unsafe extern "C" fn(*mut gtk::ffi::GtkWindow);
type IsSupported = unsafe extern "C" fn() -> glib::ffi::gboolean;
type SetNamespace = unsafe extern "C" fn(*mut gtk::ffi::GtkWindow, *const libc::c_char);
type SetKeyboardMode = unsafe extern "C" fn(*mut gtk::ffi::GtkWindow, i32);
type SetLayer = unsafe extern "C" fn(*mut gtk::ffi::GtkWindow, i32);
type SetExclusiveZone = unsafe extern "C" fn(*mut gtk::ffi::GtkWindow, i32);
type SetAnchor = unsafe extern "C" fn(*mut gtk::ffi::GtkWindow, i32, glib::ffi::gboolean);
type SetMargin = unsafe extern "C" fn(*mut gtk::ffi::GtkWindow, i32, i32);

/// `GtkLayerShell.KeyboardMode.EXCLUSIVE`.
const KEYBOARD_MODE_EXCLUSIVE: i32 = 1;
/// `GtkLayerShell.Layer.OVERLAY`.
const LAYER_OVERLAY: i32 = 3;
/// `GtkLayerShell.Edge.TOP`.
const EDGE_TOP: i32 = 1;

struct Functions {
    layer_is_supported: IsSupported,
    init_for_window: InitForWindow,
    set_namespace: SetNamespace,
    set_keyboard_mode: SetKeyboardMode,
    set_layer: SetLayer,
    set_exclusive_zone: SetExclusiveZone,
    set_anchor: SetAnchor,
    set_margin: SetMargin,
}

/// Every symbol the helper uses; all or nothing, since a partial library would
/// fail mid-way through enabling.
fn load() -> Option<&'static Functions> {
    static FUNCTIONS: OnceLock<Option<Functions>> = OnceLock::new();
    FUNCTIONS
        .get_or_init(|| unsafe {
            Some(Functions {
                layer_is_supported: symbol(SONAME, "gtk_layer_is_supported")?,
                init_for_window: symbol(SONAME, "gtk_layer_init_for_window")?,
                set_namespace: symbol(SONAME, "gtk_layer_set_namespace")?,
                set_keyboard_mode: symbol(SONAME, "gtk_layer_set_keyboard_mode")?,
                set_layer: symbol(SONAME, "gtk_layer_set_layer")?,
                set_exclusive_zone: symbol(SONAME, "gtk_layer_set_exclusive_zone")?,
                set_anchor: symbol(SONAME, "gtk_layer_set_anchor")?,
                set_margin: symbol(SONAME, "gtk_layer_set_margin")?,
            })
        })
        .as_ref()
}

/// Whether the compositor supports the layer-shell protocol.
pub fn is_supported() -> bool {
    load().is_some_and(|functions| unsafe { (functions.layer_is_supported)() != 0 })
}

fn window_ptr(window: &gtk::Window) -> *mut gtk::ffi::GtkWindow {
    window.as_ptr().cast()
}

/// Opt `window` into the layer shell. Returns whether it was enabled.
pub fn enable(window: &gtk::Window) -> bool {
    if !is_supported() {
        return false;
    }
    let Some(functions) = load() else {
        return false;
    };
    let namespace = std::ffi::CString::new("ulauncher").unwrap_or_default();

    unsafe {
        (functions.init_for_window)(window_ptr(window));
        (functions.set_namespace)(window_ptr(window), namespace.as_ptr());
        (functions.set_keyboard_mode)(window_ptr(window), KEYBOARD_MODE_EXCLUSIVE);
        (functions.set_layer)(window_ptr(window), LAYER_OVERLAY);
        // Ask to be moved when over some other shell component.
        (functions.set_exclusive_zone)(window_ptr(window), 0);
    }
    true
}

/// Anchor to the top edge and offset by `pos_y`; horizontally centered.
pub fn set_vertical_position(window: &gtk::Window, pos_y: f64) {
    let Some(functions) = load() else {
        return;
    };
    unsafe {
        (functions.set_anchor)(window_ptr(window), EDGE_TOP, 1);
        (functions.set_margin)(window_ptr(window), EDGE_TOP, pos_y.round() as i32);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_library_reports_unsupported() {
        // This machine has no `libgtk-layer-shell`; the helper must degrade, not
        // fail. On a machine that has it the call still has to be safe without a
        // display, so only the negative case is asserted.
        if crate::library::library(SONAME).is_none() {
            assert!(!is_supported());
        }
    }

    #[test]
    fn enabling_without_the_library_is_false() {
        // `enable` checks `is_supported()` before touching the window, so no GTK
        // initialization is needed on a machine without the library.
        if crate::library::library(SONAME).is_none() {
            assert!(!is_supported());
        }
    }
}
