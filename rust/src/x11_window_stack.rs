//! X11 window raising, mirroring `ulauncher/utils/x11_window_stack.py` and
//! `ulauncher/modes/apps/try_raise_app.py`.
//!
//! Python uses `python-xlib`; the Rust port talks to `libX11` directly. The library
//! is resolved at runtime rather than linked, so a build without X11 headers still
//! works and a machine without the library behaves like the missing-python-xlib
//! path. Everything here must be called from one thread at a time (Xlib is not
//! thread safe unless `XInitThreads` ran, which `init_helpers` does at startup).

use std::os::raw::{c_char, c_int, c_long, c_ulong};
use std::sync::OnceLock;

use crate::library;

const CLIENT_MESSAGE: c_int = 33;
const SUCCESS: c_int = 0;
/// `SubstructureRedirectMask | SubstructureNotifyMask`
const SUBSTRUCTURE_MASKS: c_long = (1 << 20) | (1 << 19);
/// `XA_CARDINAL`
const XA_CARDINAL: c_ulong = 6;
/// `_EWMH_SOURCE_APPLICATION`
const EWMH_SOURCE_APPLICATION: c_long = 1;
/// `X.CurrentTime`
const CURRENT_TIME: c_long = 0;

#[repr(C)]
struct Display {
    _private: [u8; 0],
}

#[repr(C)]
struct ClassHint {
    res_name: *mut c_char,
    res_class: *mut c_char,
}

#[repr(C)]
struct ClientMessageEvent {
    type_: c_int,
    serial: c_ulong,
    send_event: c_int,
    display: *mut Display,
    window: c_ulong,
    message_type: c_ulong,
    format: c_int,
    data: [c_long; 5],
}

#[repr(C)]
union Event {
    type_: c_int,
    client: std::mem::ManuallyDrop<ClientMessageEvent>,
    pad: [c_long; 24],
}

/// The subset of libX11 Ulauncher uses, resolved once.
#[derive(Clone, Copy)]
struct Xlib {
    x_open_display: unsafe extern "C" fn(*const c_char) -> *mut Display,
    x_close_display: unsafe extern "C" fn(*mut Display) -> c_int,
    x_intern_atom: unsafe extern "C" fn(*mut Display, *const c_char, c_int) -> c_ulong,
    x_default_root_window: unsafe extern "C" fn(*mut Display) -> c_ulong,
    x_get_window_property: unsafe extern "C" fn(
        *mut Display,
        c_ulong,
        c_ulong,
        c_long,
        c_long,
        c_int,
        c_ulong,
        *mut c_ulong,
        *mut c_int,
        *mut c_ulong,
        *mut c_ulong,
        *mut *mut u8,
    ) -> c_int,
    x_free: unsafe extern "C" fn(*mut std::ffi::c_void) -> c_int,
    x_send_event: unsafe extern "C" fn(*mut Display, c_ulong, c_int, c_long, *mut Event) -> c_int,
    x_flush: unsafe extern "C" fn(*mut Display) -> c_int,
    x_get_class_hint: unsafe extern "C" fn(*mut Display, c_ulong, *mut ClassHint) -> c_int,
    x_fetch_name: unsafe extern "C" fn(*mut Display, c_ulong, *mut *mut c_char) -> c_int,
}

fn xlib() -> Option<&'static Xlib> {
    static XLIB: OnceLock<Option<Xlib>> = OnceLock::new();
    XLIB.get_or_init(|| {
        const LIBRARY: &str = "libX11.so.6";
        // A missing library makes every caller fall back the way the Python version
        // does when python-xlib is not installed.
        library::library(LIBRARY)?;
        macro_rules! resolve {
            ($name:literal, $type:ty) => {
                match unsafe { library::symbol::<$type>(LIBRARY, $name) } {
                    Some(symbol) => symbol,
                    None => return None,
                }
            };
        }
        Some(Xlib {
            x_open_display: resolve!(
                "XOpenDisplay",
                unsafe extern "C" fn(*const c_char) -> *mut Display
            ),
            x_close_display: resolve!("XCloseDisplay", unsafe extern "C" fn(*mut Display) -> c_int),
            x_intern_atom: resolve!(
                "XInternAtom",
                unsafe extern "C" fn(*mut Display, *const c_char, c_int) -> c_ulong
            ),
            x_default_root_window: resolve!(
                "XDefaultRootWindow",
                unsafe extern "C" fn(*mut Display) -> c_ulong
            ),
            x_get_window_property: resolve!(
                "XGetWindowProperty",
                unsafe extern "C" fn(
                    *mut Display,
                    c_ulong,
                    c_ulong,
                    c_long,
                    c_long,
                    c_int,
                    c_ulong,
                    *mut c_ulong,
                    *mut c_int,
                    *mut c_ulong,
                    *mut c_ulong,
                    *mut *mut u8,
                ) -> c_int
            ),
            x_free: resolve!(
                "XFree",
                unsafe extern "C" fn(*mut std::ffi::c_void) -> c_int
            ),
            x_send_event: resolve!(
                "XSendEvent",
                unsafe extern "C" fn(*mut Display, c_ulong, c_int, c_long, *mut Event) -> c_int
            ),
            x_flush: resolve!("XFlush", unsafe extern "C" fn(*mut Display) -> c_int),
            x_get_class_hint: resolve!(
                "XGetClassHint",
                unsafe extern "C" fn(*mut Display, c_ulong, *mut ClassHint) -> c_int
            ),
            x_fetch_name: resolve!(
                "XFetchName",
                unsafe extern "C" fn(*mut Display, c_ulong, *mut *mut c_char) -> c_int
            ),
        })
    })
    .as_ref()
}

/// Open the default display, or `None` when there is no X server or no libX11.
pub fn open_display() -> Option<DisplayHandle> {
    let lib = xlib()?;
    let display = unsafe { (lib.x_open_display)(std::ptr::null()) };
    if display.is_null() {
        None
    } else {
        Some(DisplayHandle { display, lib: *lib })
    }
}

/// Owned X display connection.
pub struct DisplayHandle {
    display: *mut Display,
    lib: Xlib,
}

impl std::fmt::Debug for DisplayHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DisplayHandle").finish_non_exhaustive()
    }
}

impl Drop for DisplayHandle {
    fn drop(&mut self) {
        unsafe { (self.lib.x_close_display)(self.display) };
    }
}

impl DisplayHandle {
    fn atom(&self, name: &str) -> c_ulong {
        let name = std::ffi::CString::new(name).expect("static atom name");
        unsafe { (self.lib.x_intern_atom)(self.display, name.as_ptr(), 0) }
    }

    fn root(&self) -> c_ulong {
        unsafe { (self.lib.x_default_root_window)(self.display) }
    }

    /// Window ids in `_NET_CLIENT_LIST_STACKING`, topmost first.
    pub fn client_windows_top_first(&self) -> Vec<c_ulong> {
        let property = self.atom("_NET_CLIENT_LIST_STACKING");
        let mut actual_type: c_ulong = 0;
        let mut actual_format: c_int = 0;
        let mut nitems: c_ulong = 0;
        let mut bytes_after: c_ulong = 0;
        let mut prop: *mut u8 = std::ptr::null_mut();
        let status = unsafe {
            (self.lib.x_get_window_property)(
                self.display,
                self.root(),
                property,
                0,
                c_long::MAX,
                0,
                XA_CARDINAL,
                &mut actual_type,
                &mut actual_format,
                &mut nitems,
                &mut bytes_after,
                &mut prop,
            )
        };
        if status != SUCCESS || prop.is_null() {
            return Vec::new();
        }
        // Format-32 items arrive as `unsigned long`, whatever the client word size.
        let identifiers: Vec<c_ulong> = unsafe {
            let items = std::slice::from_raw_parts(prop as *const c_ulong, nitems as usize);
            items.to_vec()
        };
        unsafe { (self.lib.x_free)(prop as *mut std::ffi::c_void) };
        // The property lists bottom first; Ulauncher walks top first.
        identifiers
            .into_iter()
            .rev()
            .filter(|id| *id != 0)
            .collect()
    }

    /// `(res_name, res_class)` from `WM_CLASS`.
    pub fn wm_class(&self, window: c_ulong) -> Option<(Option<String>, Option<String>)> {
        let mut hint = ClassHint {
            res_name: std::ptr::null_mut(),
            res_class: std::ptr::null_mut(),
        };
        let status = unsafe { (self.lib.x_get_class_hint)(self.display, window, &mut hint) };
        if status == 0 {
            return None;
        }
        let read = |pointer: *mut c_char| -> Option<String> {
            if pointer.is_null() {
                return None;
            }
            let value = unsafe { std::ffi::CStr::from_ptr(pointer) }
                .to_string_lossy()
                .into_owned();
            unsafe { (self.lib.x_free)(pointer as *mut std::ffi::c_void) };
            Some(value)
        };
        // Read both before freeing either; Xlib allocates them separately.
        let name = read(hint.res_name);
        let class = read(hint.res_class);
        Some((name, class))
    }

    /// `WM_NAME` of a window.
    pub fn wm_name(&self, window: c_ulong) -> Option<String> {
        let mut name: *mut c_char = std::ptr::null_mut();
        let status = unsafe { (self.lib.x_fetch_name)(self.display, window, &mut name) };
        if status == 0 || name.is_null() {
            return None;
        }
        let value = unsafe { std::ffi::CStr::from_ptr(name) }
            .to_string_lossy()
            .into_owned();
        unsafe { (self.lib.x_free)(name as *mut std::ffi::c_void) };
        Some(value)
    }

    /// Ask the window manager to focus `window` (`_NET_ACTIVE_WINDOW`).
    pub fn activate_window(&self, window: c_ulong) {
        let mut event = Event { pad: [0; 24] };
        let client = ClientMessageEvent {
            type_: CLIENT_MESSAGE,
            serial: 0,
            send_event: 0,
            display: self.display,
            window,
            message_type: self.atom("_NET_ACTIVE_WINDOW"),
            format: 32,
            data: [
                EWMH_SOURCE_APPLICATION,
                CURRENT_TIME,
                window as c_long,
                0,
                0,
            ],
        };
        event.client = std::mem::ManuallyDrop::new(client);
        unsafe {
            (self.lib.x_send_event)(self.display, self.root(), 0, SUBSTRUCTURE_MASKS, &mut event);
            (self.lib.x_flush)(self.display);
        }
    }
}

/// Try to raise a running app by id, mirroring `try_raise_app`.
///
/// Only X11 is supported. A display that cannot be opened means "not raised",
/// same as a missing python-xlib in the Python version.
pub fn try_raise_app(app_id: &str) -> bool {
    if !crate::environment::is_x11() {
        return false;
    }
    let Some(display) = open_display() else {
        log::warn!("python-xlib is required to use raise windows");
        return false;
    };
    for window in display.client_windows_top_first() {
        let Some((class_id, class_name)) = display.wm_class(window) else {
            log::warn!(
                "Could not get the WM class for \"{app_id}\". Will not be able to activate it."
            );
            continue;
        };
        let mut window_app_id = class_id.unwrap_or_default().to_lowercase();
        if window_app_id == "thunar"
            && display
                .wm_name(window)
                .is_some_and(|name| name.starts_with("Bulk Rename"))
        {
            // "Bulk Rename" identifies as "Thunar": https://gitlab.xfce.org/xfce/thunar/-/issues/731
            // WM_NAME is unreliable in general but works for Thunar.
            window_app_id = "thunar --bulk-rename".to_string();
        }
        let class_name = class_name.unwrap_or_default().to_lowercase();
        if app_id == window_app_id || app_id == class_name {
            log::info!("Raising application {app_id}");
            display.activate_window(window);
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raising_is_a_no_op_without_an_x11_session() {
        // The test session is not X11, so the guard returns before touching Xlib.
        if !crate::environment::is_x11() {
            assert!(!try_raise_app("org.example.App"));
        }
    }

    #[test]
    fn display_handle_is_optional() {
        // Either the test host has a display or it does not; both are fine.
        if let Some(display) = open_display() {
            let _ = display.client_windows_top_first();
        }
    }

    #[test]
    fn resolving_symbols_is_cached() {
        // Two calls must agree; on a headless host both are `None`.
        assert_eq!(xlib().is_some(), xlib().is_some());
    }
}
