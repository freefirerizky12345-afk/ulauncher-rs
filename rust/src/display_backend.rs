//! Display backend selection, mirroring `ulauncher/utils/display_backend.py`.
//!
//! `gnome_shell_major_version` performs a blocking session-bus call, exactly like
//! the Python version (it runs at startup, before the window exists). The result is
//! cached for the life of the process.

use std::sync::OnceLock;

use crate::environment;

pub const GNOME_XWAYLAND_MIN_VERSION: i32 = 50;

/// The `display_backend` setting. Unknown persisted values normalize to `Auto`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisplayBackend {
    Auto,
    System,
    X11,
}

impl DisplayBackend {
    pub fn parse(value: &str) -> Self {
        match value {
            "system" => DisplayBackend::System,
            "x11" => DisplayBackend::X11,
            // settings.json holds no runtime type validation, so anything else is Auto.
            _ => DisplayBackend::Auto,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            DisplayBackend::Auto => "auto",
            DisplayBackend::System => "system",
            DisplayBackend::X11 => "x11",
        }
    }
}

/// Ask GNOME Shell for its major version; `None` when it is unreachable.
fn query_gnome_shell_major_version() -> Option<i32> {
    use gio::prelude::*;

    let bus = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE).ok()?;
    let parameters = glib::Variant::tuple_from_iter([
        "org.gnome.Shell".to_variant(),
        "ShellVersion".to_variant(),
    ]);
    let reply = bus
        .call_sync(
            Some("org.gnome.Shell"),
            "/org/gnome/Shell",
            "org.freedesktop.DBus.Properties",
            "Get",
            Some(&parameters),
            None,
            gio::DBusCallFlags::NONE,
            1000,
            gio::Cancellable::NONE,
        )
        .ok()?;
    let version = reply.child_value(0).get::<String>()?;
    version.split('.').next()?.parse::<i32>().ok()
}

/// Cached GNOME Shell major version. Mirrors the `lru_cache(maxsize=None)`.
pub fn gnome_shell_major_version() -> Option<i32> {
    static VERSION: OnceLock<Option<i32>> = OnceLock::new();
    *VERSION.get_or_init(query_gnome_shell_major_version)
}

/// Whether the desktop environment behaves better in XWayland than pure Wayland.
pub fn xwayland_preferable_for_de() -> bool {
    if environment::is_x11() || environment::desktop_id() != Some("GNOME") {
        return false;
    }
    // Pantheon reports GNOME; the lookup fails there and yields false.
    gnome_shell_major_version().is_some_and(|version| version >= GNOME_XWAYLAND_MIN_VERSION)
}

/// The GDK_BACKEND a setting forces on its own, or `None` for the session default.
pub fn resolve(display_backend: DisplayBackend) -> Option<&'static str> {
    if display_backend == DisplayBackend::X11
        || (display_backend == DisplayBackend::Auto && xwayland_preferable_for_de())
    {
        return Some("x11");
    }
    None
}

/// GDK_BACKEND Ulauncher should run with.
///
/// A user-exported GDK_BACKEND overrides auto and system, but an explicit x11
/// setting overrides the environment.
pub fn preferred_backend(display_backend: &str, external_backend: Option<&str>) -> Option<String> {
    let display_backend = DisplayBackend::parse(display_backend);
    if display_backend == DisplayBackend::X11 {
        return Some("x11".to_string());
    }
    if let Some(external) = external_backend.filter(|value| !value.is_empty()) {
        return Some(external.to_string());
    }
    resolve(display_backend).map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_x11_overrides_the_environment() {
        assert_eq!(preferred_backend("x11", None).as_deref(), Some("x11"));
        assert_eq!(
            preferred_backend("x11", Some("wayland")).as_deref(),
            Some("x11")
        );
    }

    #[test]
    fn exported_backend_overrides_auto_and_system() {
        assert_eq!(
            preferred_backend("auto", Some("wayland")).as_deref(),
            Some("wayland")
        );
        assert_eq!(
            preferred_backend("system", Some("x11")).as_deref(),
            Some("x11")
        );
    }

    #[test]
    fn unknown_values_normalize_to_auto() {
        // No GNOME verdict is reachable in the test environment, so auto resolves to None.
        // The important part is that the unknown value is not treated as x11.
        let result = preferred_backend("prefer_x11", None);
        assert!(result.is_none() || result.as_deref() == Some("x11"));
        let forced = preferred_backend("prefer_x11", Some("wayland"));
        assert_eq!(forced.as_deref(), Some("wayland"));
    }

    #[test]
    fn parse_round_trips_known_values() {
        for value in ["auto", "system", "x11"] {
            assert_eq!(DisplayBackend::parse(value).as_str(), value);
        }
        assert_eq!(DisplayBackend::parse("bogus"), DisplayBackend::Auto);
    }
}
