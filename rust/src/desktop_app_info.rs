//! `GDesktopAppInfo`, which the `gio` crate does not bind.
//!
//! Only the methods Ulauncher calls are declared; everything inherited from
//! `GAppInfo` (`get_id`, `get_display_name`, `get_description`, `get_executable`,
//! `get_commandline`, `launch_uris`) goes through [`gio::AppInfo`]. The desktop
//! entry specific symbols live in the same `libgio-2.0` the crate already links,
//! so plain `extern "C"` declarations are enough and no extra library is loaded.
//!
//! The wrapper keeps an owned [`gio::AppInfo`], which handles the reference
//! count. Casting its pointer to `GDesktopAppInfo` is sound because every
//! constructor here returns a `GDesktopAppInfo` and [`Self::from_app_info`]
//! checks the type first.

use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_int};

use gio::prelude::*;
use glib::translate::ToGlibPtr;

/// Opaque `GDesktopAppInfo`; only ever used behind a pointer.
#[repr(C)]
struct GDesktopAppInfo {
    _private: [u8; 0],
}

extern "C" {
    fn g_desktop_app_info_get_type() -> glib::ffi::GType;
    fn g_desktop_app_info_new(desktop_id: *const c_char) -> *mut GDesktopAppInfo;
    fn g_desktop_app_info_new_from_filename(filename: *const c_char) -> *mut GDesktopAppInfo;
    fn g_desktop_app_info_get_filename(info: *mut GDesktopAppInfo) -> *const c_char;
    fn g_desktop_app_info_get_generic_name(info: *mut GDesktopAppInfo) -> *const c_char;
    fn g_desktop_app_info_get_categories(info: *mut GDesktopAppInfo) -> *const c_char;
    fn g_desktop_app_info_get_keywords(info: *mut GDesktopAppInfo) -> *const *const c_char;
    fn g_desktop_app_info_get_nodisplay(info: *mut GDesktopAppInfo) -> c_int;
    fn g_desktop_app_info_get_show_in(
        info: *mut GDesktopAppInfo,
        desktop_env: *const c_char,
    ) -> c_int;
    fn g_desktop_app_info_get_startup_wm_class(info: *mut GDesktopAppInfo) -> *const c_char;
    /// Deprecated in GLib 2.42 in favour of the locale-aware variant, but this is
    /// the call the Python mode makes: it returns the raw value of the key.
    fn g_desktop_app_info_get_string(info: *mut GDesktopAppInfo, key: *const c_char)
        -> *mut c_char;
    fn g_desktop_app_info_get_boolean(info: *mut GDesktopAppInfo, key: *const c_char) -> c_int;
    fn g_desktop_app_info_list_actions(info: *mut GDesktopAppInfo) -> *const *const c_char;
    fn g_desktop_app_info_get_action_name(
        info: *mut GDesktopAppInfo,
        action_name: *const c_char,
    ) -> *mut c_char;
    fn g_desktop_app_info_launch_action(
        info: *mut GDesktopAppInfo,
        action_name: *const c_char,
        launch_context: *mut gio::ffi::GAppLaunchContext,
    );
}

/// Convert a C string the callee keeps ownership of.
fn borrowed_string(pointer: *const c_char) -> Option<String> {
    if pointer.is_null() {
        return None;
    }
    Some(
        unsafe { CStr::from_ptr(pointer) }
            .to_string_lossy()
            .into_owned(),
    )
}

/// Convert a C string the caller owns and must free with `g_free`.
fn owned_string(pointer: *mut c_char) -> Option<String> {
    if pointer.is_null() {
        return None;
    }
    let value = unsafe { CStr::from_ptr(pointer) }
        .to_string_lossy()
        .into_owned();
    unsafe { glib::ffi::g_free(pointer.cast()) };
    Some(value)
}

/// A NULL-terminated string array owned by the app info.
fn string_array(pointer: *const *const c_char) -> Option<Vec<String>> {
    if pointer.is_null() {
        return None;
    }
    let mut values = Vec::new();
    let mut index = 0;
    loop {
        let item = unsafe { *pointer.add(index) };
        if item.is_null() {
            break;
        }
        values.push(
            unsafe { CStr::from_ptr(item) }
                .to_string_lossy()
                .into_owned(),
        );
        index += 1;
    }
    Some(values)
}

/// A desktop entry, as `ulauncher/gi.py` exposes it to the Python modes.
#[derive(Debug, Clone)]
pub struct DesktopAppInfo {
    info: gio::AppInfo,
}

impl DesktopAppInfo {
    /// `Gio.DesktopAppInfo.new(desktop_id)`; `None` when the entry is unknown.
    pub fn new(desktop_id: &str) -> Option<Self> {
        let desktop_id = CString::new(desktop_id).ok()?;
        unsafe { Self::from_gdesktop(g_desktop_app_info_new(desktop_id.as_ptr())) }
    }

    /// `Gio.DesktopAppInfo.new_from_filename(path)`.
    pub fn new_from_filename(filename: &str) -> Option<Self> {
        let filename = CString::new(filename).ok()?;
        unsafe { Self::from_gdesktop(g_desktop_app_info_new_from_filename(filename.as_ptr())) }
    }

    /// `Gio.DesktopAppInfo.get_all()`, in GIO's order.
    pub fn get_all() -> Vec<Self> {
        gio::AppInfo::all()
            .into_iter()
            .filter_map(|info| {
                // `get_all` only collects registered monitors, which on Linux are
                // the desktop entries, but the type check keeps a foreign AppInfo
                // implementation from being mis-cast.
                if !unsafe { is_desktop_app_info(info.to_glib_none().0) } {
                    return None;
                }
                Some(Self { info })
            })
            .collect()
    }

    /// Wrap a `GAppInfo` that is known to be a desktop entry.
    pub fn from_app_info(info: gio::AppInfo) -> Option<Self> {
        if !unsafe { is_desktop_app_info(info.to_glib_none().0) } {
            return None;
        }
        Some(Self { info })
    }

    unsafe fn from_gdesktop(pointer: *mut GDesktopAppInfo) -> Option<Self> {
        if pointer.is_null() {
            return None;
        }
        let info: gio::AppInfo = glib::translate::from_glib_full(pointer.cast());
        Some(Self { info })
    }

    /// The raw `GDesktopAppInfo*`, borrowed from the owned `GAppInfo`.
    fn as_ptr(&self) -> *mut GDesktopAppInfo {
        let pointer: *mut gio::ffi::GAppInfo = self.info.to_glib_none().0;
        pointer.cast()
    }

    /// The wrapped object, for Gio calls that take an `AppInfo`.
    pub fn as_app_info(&self) -> &gio::AppInfo {
        &self.info
    }

    pub fn get_id(&self) -> Option<String> {
        self.info.id().map(|id| id.to_string())
    }

    pub fn get_display_name(&self) -> String {
        self.info.display_name().to_string()
    }

    pub fn get_description(&self) -> Option<String> {
        self.info
            .description()
            .map(|description| description.to_string())
    }

    pub fn get_executable(&self) -> Option<String> {
        self.info
            .executable()
            .map(|path| path.to_string_lossy().into_owned())
    }

    pub fn get_commandline(&self) -> Option<String> {
        self.info
            .commandline()
            .map(|path| path.to_string_lossy().into_owned())
    }

    pub fn get_filename(&self) -> Option<String> {
        borrowed_string(unsafe { g_desktop_app_info_get_filename(self.as_ptr()) })
    }

    pub fn get_generic_name(&self) -> Option<String> {
        borrowed_string(unsafe { g_desktop_app_info_get_generic_name(self.as_ptr()) })
    }

    pub fn get_categories(&self) -> Option<String> {
        borrowed_string(unsafe { g_desktop_app_info_get_categories(self.as_ptr()) })
    }

    pub fn get_keywords(&self) -> Option<Vec<String>> {
        string_array(unsafe { g_desktop_app_info_get_keywords(self.as_ptr()) })
    }

    pub fn get_nodisplay(&self) -> bool {
        unsafe { g_desktop_app_info_get_nodisplay(self.as_ptr()) != 0 }
    }

    /// `get_show_in()` with no argument, i.e. `XDG_CURRENT_DESKTOP`.
    pub fn get_show_in(&self) -> bool {
        unsafe { g_desktop_app_info_get_show_in(self.as_ptr(), std::ptr::null()) != 0 }
    }

    pub fn get_startup_wm_class(&self) -> Option<String> {
        borrowed_string(unsafe { g_desktop_app_info_get_startup_wm_class(self.as_ptr()) })
    }

    /// `get_string(key)`; `None` when the key is absent.
    pub fn get_string(&self, key: &str) -> Option<String> {
        let key = CString::new(key).ok()?;
        owned_string(unsafe { g_desktop_app_info_get_string(self.as_ptr(), key.as_ptr()) })
    }

    /// `get_boolean(key)`; a missing key reads as `False`.
    pub fn get_boolean(&self, key: &str) -> bool {
        let Ok(key) = CString::new(key) else {
            return false;
        };
        unsafe { g_desktop_app_info_get_boolean(self.as_ptr(), key.as_ptr()) != 0 }
    }

    /// `list_actions()`; never `None` in Python, which iterates it directly.
    pub fn list_actions(&self) -> Vec<String> {
        string_array(unsafe { g_desktop_app_info_list_actions(self.as_ptr()) }).unwrap_or_default()
    }

    /// `get_action_name(action_name)`.
    pub fn get_action_name(&self, action_name: &str) -> Option<String> {
        let action_name = CString::new(action_name).ok()?;
        owned_string(unsafe {
            g_desktop_app_info_get_action_name(self.as_ptr(), action_name.as_ptr())
        })
    }

    /// `launch_action(action_name, launch_context)`; the call itself reports no
    /// error, so failures surface as nothing happening.
    pub fn launch_action(&self, action_name: &str, launch_context: Option<&gio::AppLaunchContext>) {
        let Ok(action_name) = CString::new(action_name) else {
            return;
        };
        let context = launch_context
            .map(|context| context.to_glib_none().0)
            .unwrap_or(std::ptr::null_mut());
        unsafe {
            g_desktop_app_info_launch_action(self.as_ptr(), action_name.as_ptr(), context);
        }
    }
}

/// Whether the `GAppInfo` is really a `GDesktopAppInfo`.
unsafe fn is_desktop_app_info(pointer: *mut gio::ffi::GAppInfo) -> bool {
    if pointer.is_null() {
        return false;
    }
    glib::gobject_ffi::g_type_check_instance_is_a(pointer.cast(), g_desktop_app_info_get_type())
        != 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn entries_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("tests")
            .join("modes")
            .join("apps")
            .join("mock_desktop_entries")
    }

    fn trueapp() -> DesktopAppInfo {
        DesktopAppInfo::new_from_filename(&entries_dir().join("trueapp.desktop").to_string_lossy())
            .expect("trueapp.desktop loads")
    }

    #[test]
    fn reads_desktop_entry_keys() {
        let app = trueapp();
        assert_eq!(app.get_display_name(), "TrueApp - Full Name");
        assert_eq!(app.get_description().as_deref(), Some("Your own yes-man"));
        assert_eq!(app.get_string("Icon").as_deref(), Some("dialog-yes"));
        assert_eq!(app.get_executable().as_deref(), Some("true"));
        assert_eq!(app.get_commandline().as_deref(), Some("true"));
        assert_eq!(app.get_id().as_deref(), Some("trueapp.desktop"));
        assert!(app
            .get_filename()
            .is_some_and(|name| name.ends_with("trueapp.desktop")));
        assert!(app.get_show_in());
        assert!(!app.get_nodisplay());
        assert!(!app.get_boolean("Terminal"));
        assert!(!app.get_boolean("DBusActivatable"));
        assert!(app.list_actions().is_empty());
        assert_eq!(app.get_keywords(), None);
        assert_eq!(app.get_startup_wm_class(), None);
    }

    #[test]
    fn unknown_ids_and_keys_are_absent() {
        assert!(DesktopAppInfo::new("no-such-app-ulauncher-test.desktop").is_none());
        assert!(DesktopAppInfo::new_from_filename("/nonexistent.desktop").is_none());
        let app = trueapp();
        assert_eq!(app.get_string("NoSuchKey"), None);
        assert_eq!(app.get_action_name("nope"), None);
        assert!(!app.get_boolean("NoSuchKey"));
    }

    #[test]
    fn get_all_contains_real_entries_only() {
        let apps = DesktopAppInfo::get_all();
        // Every returned item is a desktop entry, which the cast relies on.
        assert!(apps
            .iter()
            .all(|app| app.get_id().is_some_and(|id| id.ends_with(".desktop"))));
        // The mock directories are not in XDG_DATA_DIRS, so this only checks that
        // the system list is readable; a desktop install always has some entries.
        assert!(
            !apps.is_empty(),
            "expected at least one installed desktop entry"
        );
    }
}
