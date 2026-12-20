//! Session D-Bus helpers, mirroring `ulauncher/utils/dbus.py`.
//!
//! Two callers exist: the CLI notifies a running app before exiting (best effort),
//! and `v5_killer` asks the bus for the PID owning the v5 name.

use std::sync::OnceLock;

use gio::prelude::*;

use crate::json::{self, Json};
use crate::paths;

/// A blocked/failed bus call. Python raises `GLib.Error` here, so callers treat
/// any failure the same way.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DbusError(pub String);

impl std::fmt::Display for DbusError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for DbusError {}

impl From<glib::Error> for DbusError {
    fn from(error: glib::Error) -> Self {
        DbusError(error.to_string())
    }
}

pub type DbusResult<T> = Result<T, DbusError>;

/// Cached session bus. `Gio.bus_get_sync` connects once and the connection lives
/// for the process.
pub fn session_bus() -> DbusResult<&'static gio::DBusConnection> {
    static BUS: OnceLock<Result<gio::DBusConnection, String>> = OnceLock::new();
    match BUS.get_or_init(|| {
        gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE)
            .map_err(|error| error.to_string())
    }) {
        Ok(bus) => Ok(bus),
        Err(error) => Err(DbusError(error.clone())),
    }
}

/// Call a method on `org.freedesktop.DBus` and return the raw reply.
pub fn dbus_query_freedesktop(
    bus: &gio::DBusConnection,
    method_name: &str,
    parameters: Option<&glib::Variant>,
    reply_type: Option<&glib::VariantTy>,
) -> DbusResult<glib::Variant> {
    bus.call_sync(
        Some("org.freedesktop.DBus"),
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
        method_name,
        parameters,
        reply_type,
        gio::DBusCallFlags::NONE,
        -1,
        gio::Cancellable::NONE,
    )
    .map_err(DbusError::from)
}

/// Reply type for `NameHasOwner`: `(b)`.
fn bool_type() -> &'static glib::VariantTy {
    glib::VariantTy::new("(b)").expect("valid variant type")
}

/// Reply type for `(s)` methods.
fn string_type() -> &'static glib::VariantTy {
    glib::VariantTy::new("(s)").expect("valid variant type")
}

/// Reply type for `GetConnectionUnixProcessID`: `(u)`.
fn uint_type() -> &'static glib::VariantTy {
    glib::VariantTy::new("(u)").expect("valid variant type")
}

/// Whether the D-Bus service name is currently owned.
pub fn check_app_running(app_id: &str, bus: &gio::DBusConnection) -> DbusResult<bool> {
    let params = glib::Variant::tuple_from_iter([app_id.to_variant()]);
    let reply = dbus_query_freedesktop(bus, "NameHasOwner", Some(&params), Some(bool_type()))?;
    Ok(reply.child_value(0).get::<bool>().unwrap_or(false))
}

/// PID owning `app_id`, or `None` when nothing owns it.
pub fn get_app_pid(app_id: &str) -> DbusResult<Option<i32>> {
    let bus = session_bus()?;
    if !check_app_running(app_id, bus)? {
        return Ok(None);
    }
    let owner_params = glib::Variant::tuple_from_iter([app_id.to_variant()]);
    let owner_reply = dbus_query_freedesktop(
        bus,
        "GetNameOwner",
        Some(&owner_params),
        Some(string_type()),
    )?;
    let owner = owner_reply
        .child_value(0)
        .get::<String>()
        .unwrap_or_default();
    let pid_params = glib::Variant::tuple_from_iter([owner.to_variant()]);
    let pid_reply = dbus_query_freedesktop(
        bus,
        "GetConnectionUnixProcessID",
        Some(&pid_params),
        Some(uint_type()),
    )?;
    Ok(pid_reply.child_value(0).get::<u32>().map(|pid| pid as i32))
}

/// Stable action group for the running app's exported actions.
pub fn action_group() -> DbusResult<gio::DBusActionGroup> {
    let bus = session_bus()?;
    Ok(gio::DBusActionGroup::get(
        bus,
        Some(paths::application_id()),
        paths::dbus_path(),
    ))
}

fn trigger_event(name: &str, args: &[Json]) -> DbusResult<()> {
    let bus = session_bus()?;
    if !check_app_running(paths::application_id(), bus)? {
        log::debug!("Ulauncher app is not running, skipping D-Bus trigger event: {name}");
        return Ok(());
    }
    let mut message = indexmap::IndexMap::new();
    message.insert("name".to_string(), Json::Str(name.to_string()));
    message.insert("args".to_string(), Json::Array(args.to_vec()));
    let json_message = json::dumps_compact(&Json::Object(message));
    let group = gio::DBusActionGroup::get(bus, Some(paths::application_id()), paths::dbus_path());
    group.activate_action("trigger-event", Some(&json_message.to_variant()));
    // activate_action only queues the message; flush it so it reaches the bus before
    // the short-lived CLI process exits and drops the still-pending write.
    if let Err(error) = bus.flush_sync(gio::Cancellable::NONE) {
        log::warn!("DBus flush failed: {error}");
    }
    Ok(())
}

/// Notify the app of `name`, best effort.
///
/// The caller's own work has usually succeeded by the time this runs, so a bus
/// failure is logged rather than propagated.
pub fn dbus_trigger_event(name: &str, args: &[Json]) {
    if let Err(error) = trigger_event(name, args) {
        log::warn!("Could not notify the Ulauncher app of {name}: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn variant_types_are_valid() {
        assert_eq!(bool_type().as_str(), "(b)");
        assert_eq!(string_type().as_str(), "(s)");
        assert_eq!(uint_type().as_str(), "(u)");
    }

    #[test]
    fn trigger_event_swallows_a_missing_bus() {
        // There is no session bus in the test environment, so this must not panic.
        dbus_trigger_event("extensions:reload", &[]);
    }
}
