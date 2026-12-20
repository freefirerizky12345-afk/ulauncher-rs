//! Status icon support, mirroring `ulauncher/ui/helpers/tray_icon.py`.
//!
//! The Python helper prefers XApp's `StatusIcon` on X11 (left click opens the
//! launcher, right click shows the menu) and falls back to AppIndicator, which
//! cannot tell clicks apart. Both are optional typelibs there; here they are
//! optional C libraries, so a system with neither behaves like a Python install
//! without the typelib: `supports_appindicator()` is false and switching the icon
//! is a no-op.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk::prelude::*;

use crate::library::{library, symbol};
use crate::paths;
use crate::settings::Settings;

const XAPP_SONAME: &str = "libxapp.so.1";
const AYATANA_SONAME: &str = "libayatana-appindicator3.so.1";
const APPINDICATOR_SONAME: &str = "libappindicator3.so.1";

/// Which optional tray library is in use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayIconLib {
    /// XApp `StatusIcon`, which separates left and right clicks.
    XApp,
    /// The AppIndicator ABI, which only has one menu.
    AyatanaIndicator,
}

/// The callbacks the menu drives, mirroring the `app:*` events the Python menu
/// items emit.
#[derive(Clone)]
pub struct TrayActions {
    pub show_launcher: Rc<dyn Fn()>,
    pub show_preferences: Rc<dyn Fn(Option<String>)>,
    pub quit: Rc<dyn Fn()>,
}

/// Pick the tray library the way the Python module does: XApp first, but only on
/// X11-compatible sessions and only when it exposes `StatusIcon`.
pub fn detect_library(is_x11_compatible: bool) -> Option<TrayIconLib> {
    if is_x11_compatible && library(XAPP_SONAME).is_some() {
        // Older XApp releases predate `StatusIcon`.
        if unsafe {
            symbol::<unsafe extern "C" fn() -> *mut glib::gobject_ffi::GObject>(
                XAPP_SONAME,
                "xapp_status_icon_get_type",
            )
        }
        .is_some()
        {
            return Some(TrayIconLib::XApp);
        }
    }
    if library(AYATANA_SONAME).is_some() || library(APPINDICATOR_SONAME).is_some() {
        return Some(TrayIconLib::AyatanaIndicator);
    }
    None
}

/// The icon asset directory for tray icons.
pub fn icon_asset_path() -> std::path::PathBuf {
    paths::paths().assets.join("icons/system/status")
}

/// The icon to show: a settings name, then Ulauncher's v6 default, then the v5
/// one. Returns the name and, when it came from the assets instead of the icon
/// theme, the directory holding it.
pub fn choose_icon(settings: &Settings, has_theme_icon: impl Fn(&str) -> bool) -> (String, String) {
    let mut icon_name = "find".to_string();
    let mut icon_dir = String::new();
    let asset_dir = icon_asset_path();
    let mut candidates = vec![
        settings.tray_icon_name(),
        "ulauncher-indicator-symbolic".to_string(),
        "ulauncher-indicator".to_string(),
    ];
    let mut seen = std::collections::HashSet::new();
    candidates.retain(|candidate| seen.insert(candidate.clone()));

    for candidate in candidates {
        if has_theme_icon(&candidate) {
            icon_name = candidate;
            break;
        }
        if asset_dir.join(format!("{candidate}.svg")).is_file() {
            icon_name = candidate;
            icon_dir = asset_dir.to_string_lossy().into_owned();
            break;
        }
        log::warn!("Could not find Ulauncher icon {candidate}");
    }
    (icon_name, icon_dir)
}

/// A tray icon, kept alive for as long as the app holds it.
pub struct TrayIcon {
    lib: Option<TrayIconLib>,
    menu: gtk::Menu,
    actions: TrayActions,
    visible: Cell<bool>,
    state: RefCell<Option<IndicatorHandle>>,
}

#[derive(Default)]
struct IndicatorHandle {
    /// `GObject` pointer for XApp, `GObject` indicator pointer for AppIndicator.
    object: *mut glib::gobject_ffi::GObject,
    /// `xapp_status_icon_set_visible` / `app_indicator_set_status`.
    set_visible: Option<unsafe extern "C" fn(*mut glib::gobject_ffi::GObject, glib::ffi::gboolean)>,
    set_status: Option<unsafe extern "C" fn(*mut glib::gobject_ffi::GObject, u32)>,
}

impl TrayIcon {
    /// Build the menu and, when a library is available, the indicator itself.
    ///
    /// `is_x11_compatible` selects the XApp path the same way the Python module
    /// does at import time.
    pub fn new(is_x11_compatible: bool, actions: TrayActions) -> Self {
        let mut tray = Self {
            lib: detect_library(is_x11_compatible),
            menu: gtk::Menu::new(),
            actions,
            visible: Cell::new(false),
            state: RefCell::new(None),
        };
        tray.build_menu();
        tray
    }

    pub fn supported(&self) -> bool {
        self.lib.is_some()
    }

    pub fn library(&self) -> Option<TrayIconLib> {
        self.lib
    }

    pub fn menu(&self) -> &gtk::Menu {
        &self.menu
    }

    fn menu_item(&self, label: &str, handler: impl Fn(&gtk::MenuItem) + 'static) -> gtk::MenuItem {
        let item = gtk::MenuItem::new();
        item.set_label(label);
        item.connect_activate(handler);
        item
    }

    fn build_menu(&mut self) {
        // Without an AppIndicator-capable library there is nothing to attach the
        // menu to, and the Python version leaves the menu empty too.
        if !self.supported() {
            return;
        }

        let show = self.menu_item("Show Ulauncher", {
            let actions = self.actions.clone();
            move |_| (actions.show_launcher)()
        });
        self.menu.append(&show);

        self.menu.append(&self.menu_item("Preferences", {
            let actions = self.actions.clone();
            move |_| (actions.show_preferences)(None)
        }));
        self.menu.append(&self.menu_item("About", {
            let actions = self.actions.clone();
            move |_| (actions.show_preferences)(Some("about".to_string()))
        }));
        self.menu.append(&gtk::SeparatorMenuItem::new());
        self.menu.append(&self.menu_item("Exit", {
            let actions = self.actions.clone();
            move |_| (actions.quit)()
        }));
        self.menu.show_all();
    }

    /// Show or hide the icon. A tray icon is only meaningful while the app keeps
    /// running in the background, which the caller decides.
    pub fn switch(&self, status: bool) {
        if self.visible.get() == status {
            return;
        }
        self.visible.set(status);
        let state = self.state.borrow();
        if let Some(handle) = state.as_ref() {
            match self.lib {
                Some(TrayIconLib::XApp) => {
                    if let Some(set_visible) = handle.set_visible {
                        unsafe { set_visible(handle.object, status.into()) };
                    }
                }
                Some(TrayIconLib::AyatanaIndicator) => {
                    if let Some(set_status) = handle.set_status {
                        // ACTIVE = 1, PASSIVE = 0.
                        unsafe { set_status(handle.object, u32::from(status)) };
                    }
                }
                None => {}
            }
        }
    }

    /// Replace the indicator object created by [`Self::attach`]; kept separate so
    /// tests can drive [`Self::switch`] without a library.
    pub fn set_indicator(&self, object: *mut glib::gobject_ffi::GObject) {
        let mut state = self.state.borrow_mut();
        let mut handle = IndicatorHandle {
            object,
            ..IndicatorHandle::default()
        };
        match self.lib {
            Some(TrayIconLib::XApp) => {
                handle.set_visible = unsafe { symbol(XAPP_SONAME, "xapp_status_icon_set_visible") };
            }
            Some(TrayIconLib::AyatanaIndicator) => {
                let soname = if library(AYATANA_SONAME).is_some() {
                    AYATANA_SONAME
                } else {
                    APPINDICATOR_SONAME
                };
                handle.set_status = unsafe { symbol(soname, "app_indicator_set_status") };
            }
            None => {}
        }
        *state = Some(handle);
    }
}
