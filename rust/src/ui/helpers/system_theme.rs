//! Detecting and watching the desktop's dark-theme preference, mirroring
//! `ulauncher/ui/helpers/system_theme.py`.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gio::prelude::*;

const INTERFACE_SCHEMA: &str = "org.gnome.desktop.interface";

fn interface_settings() -> Option<gio::Settings> {
    // `Gio.Settings.new` raises for an unknown schema; the Rust binding would
    // abort instead, so look the schema up first.
    let source = gio::SettingsSchemaSource::default()?;
    source.lookup(INTERFACE_SCHEMA, true)?;
    Some(gio::Settings::new(INTERFACE_SCHEMA))
}

fn keys(settings: &gio::Settings) -> Vec<String> {
    settings
        .settings_schema()
        .map(|schema| {
            schema
                .list_keys()
                .iter()
                .map(|key| key.to_string())
                .collect()
        })
        .unwrap_or_default()
}

fn read_prefers_dark(settings: &gio::Settings) -> bool {
    if keys(settings).iter().any(|key| key == "color-scheme")
        && settings.is_writable("color-scheme")
    {
        let value = settings.string("color-scheme");
        if value == "prefer-dark" {
            return true;
        }
    }
    false
}

/// `True` when the desktop prefers a dark theme.
pub fn system_prefers_dark(settings: Option<&gio::Settings>) -> bool {
    match settings {
        Some(settings) => read_prefers_dark(settings),
        None => interface_settings()
            .map(|settings| read_prefers_dark(&settings))
            .unwrap_or(false),
    }
}

/// Watches the interface settings and reports dark-preference changes.
pub struct SystemThemeWatcher {
    on_change: Rc<dyn Fn(bool)>,
    interface_settings: Option<gio::Settings>,
    handler_ids: RefCell<Vec<glib::SignalHandlerId>>,
    /// Set once `disconnect` ran, so a queued signal cannot call back.
    disconnected: Cell<bool>,
}

impl SystemThemeWatcher {
    pub fn new(on_change: Rc<dyn Fn(bool)>) -> Self {
        let watcher = Self {
            on_change,
            interface_settings: interface_settings(),
            handler_ids: RefCell::new(Vec::new()),
            disconnected: Cell::new(false),
        };

        if let Some(settings) = &watcher.interface_settings {
            if keys(settings).iter().any(|key| key == "color-scheme") {
                // The handler re-reads the value from the settings it is given, so
                // it never needs to hold the watcher itself.
                let prefs = Rc::clone(&watcher.on_change);
                let disconnected = watcher.disconnected.clone();
                let handler_id =
                    settings.connect_changed(Some("color-scheme"), move |settings, _key| {
                        if disconnected.get() {
                            return;
                        }
                        prefs(read_prefers_dark(settings));
                    });
                watcher.handler_ids.borrow_mut().push(handler_id);
            }
        }

        watcher
    }

    /// Emit the current value once.
    pub fn start(&self) {
        if self.disconnected.get() {
            return;
        }
        (self.on_change)(self.prefers_dark());
    }

    pub fn disconnect(&self) {
        self.disconnected.set(true);
        if let Some(settings) = &self.interface_settings {
            for handler_id in self.handler_ids.borrow_mut().drain(..) {
                settings.disconnect(handler_id);
            }
        }
    }

    fn prefers_dark(&self) -> bool {
        system_prefers_dark(self.interface_settings.as_ref())
    }
}

impl Drop for SystemThemeWatcher {
    fn drop(&mut self) {
        // A dropped watcher must not leave a handler pointing at freed state.
        if let Some(settings) = &self.interface_settings {
            for handler_id in self.handler_ids.borrow_mut().drain(..) {
                settings.disconnect(handler_id);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn expected_from_schema() -> Option<bool> {
        gio::SettingsSchemaSource::default()
            .and_then(|source| source.lookup(INTERFACE_SCHEMA, true))
            .map(|_| {
                let settings = gio::Settings::new(INTERFACE_SCHEMA);
                read_prefers_dark(&settings)
            })
    }

    #[test]
    fn prefers_dark_matches_a_direct_read() {
        // The test machine may or may not have the schema; when it does not, the
        // answer is false.
        let expected = expected_from_schema().unwrap_or(false);
        assert_eq!(system_prefers_dark(None), expected);
    }

    #[test]
    fn watcher_emits_on_start_and_stops_after_disconnect() {
        let seen = Rc::new(Cell::new(None::<bool>));
        let seen_clone = Rc::clone(&seen);
        let watcher = SystemThemeWatcher::new(Rc::new(move |value| seen_clone.set(Some(value))));
        watcher.start();
        assert_eq!(seen.get(), Some(system_prefers_dark(None)));
        watcher.disconnect();
        // A start after disconnecting is a no-op.
        seen.set(None);
        watcher.start();
        assert_eq!(seen.get(), None);
    }
}
