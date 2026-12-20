//! The GTK application, mirroring `ulauncher/ui/app.py`.
//!
//! `UlauncherApp` owns the GApplication, the launcher/preferences windows and
//! the event listeners the CLI talks to. Event listeners run on the GLib main
//! loop, so they are registered with the process-wide [`EventBus`] as
//! `Send + Sync` closures that look the app up by key on the main thread.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use gtk::gdk;
use gtk::prelude::*;

use crate::cli::CliArguments;
use crate::core::{default_core, ResultsCallback, UlauncherCore};
use crate::data::Fallible;
use crate::environment::is_x11_compatible;
use crate::eventbus::EventBus;
use crate::internals::ResultsUpdate;
use crate::json::{self, Json};
use crate::paths;
use crate::scheduling::{self, GlibTimerScheduler};
use crate::settings::Settings;
use crate::systemd_controller::{SystemdController, SystemdUnitStatus};
use crate::ui::helpers::hotkey_controller;
use crate::ui::helpers::tray_icon::{TrayActions, TrayIcon};
use crate::ui::preferences::{PreferencesHost, PreferencesWindow};
use crate::ui::ulauncher_window::{UlauncherWindow, WindowHost};

/// The actions `gapplication action` can invoke, matching `do_startup`.
pub const ACTION_NAMES: [&str; 7] = [
    "show-preferences",
    "show-window",
    "hide-window",
    "toggle-window",
    "toggle-tray-icon",
    "set-query",
    "trigger-event",
];

/// The window slots tracked by the app (`WeakValueDictionary` keys in Python).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowKey {
    Main,
    Preferences,
}

/// What a destroyed window should make the app do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowDestroyedAction {
    Restart,
    ScheduleQuit,
    None,
}

/// The decision `_restart` makes from the systemd unit state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RestartPlan {
    pub quit: bool,
    pub reexec: bool,
}

/// Whether closing the preferences window should restart Ulauncher.
///
/// Only persistent processes are restarted: a non-persistent one quits as usual
/// and picks up the change on its next activation.
pub fn needs_restart_for(
    persistent: bool,
    startup_display_backend: Option<&str>,
    display_backend_setting: &str,
    external_backend: Option<&str>,
) -> bool {
    if !persistent {
        return false;
    }
    crate::display_backend::preferred_backend(display_backend_setting, external_backend).as_deref()
        != startup_display_backend
}

/// Decide what `_on_window_destroyed` does once the slot has been removed.
pub fn window_destroyed_action(
    key: WindowKey,
    has_windows: bool,
    persistent: bool,
    needs_restart: bool,
) -> WindowDestroyedAction {
    if key == WindowKey::Preferences && needs_restart {
        WindowDestroyedAction::Restart
    } else if !has_windows && !persistent {
        WindowDestroyedAction::ScheduleQuit
    } else {
        WindowDestroyedAction::None
    }
}

/// Ask systemd to restart when the unit is (or may be) active, otherwise mark
/// the process for re-exec after quitting. Returns `quit = false` when systemd
/// rejected the restart, so the caller keeps the current process alive.
pub fn plan_restart(
    status: &Fallible<SystemdUnitStatus, String>,
    restart: impl FnOnce(bool) -> Fallible<(), String>,
) -> RestartPlan {
    let active_or_unknown = match status {
        Fallible::Err(_) => true,
        Fallible::Ok(status) => status.is_active(),
    };
    if active_or_unknown {
        match restart(true) {
            Fallible::Ok(()) => RestartPlan {
                quit: true,
                reexec: false,
            },
            Fallible::Err(_) => RestartPlan {
                quit: false,
                reexec: false,
            },
        }
    } else {
        RestartPlan {
            quit: true,
            reexec: true,
        }
    }
}

/// Prune staging entries older than one hour from every staging root.
///
/// Recent entries are kept because they could be ongoing installs started via
/// the CLI. Errors are ignored (a missing or unreadable root is normal).
pub fn cleanup_staging_roots(roots: &[PathBuf], now: f64) {
    let threshold = now - 3600.0;
    for root in roots {
        let entries = match std::fs::read_dir(root) {
            Ok(entries) => entries,
            Err(_) => continue,
        };
        for entry in entries.flatten() {
            let metadata = match entry.metadata() {
                Ok(metadata) => metadata,
                Err(_) => continue,
            };
            let modified = match metadata.modified() {
                Ok(modified) => modified,
                Err(_) => continue,
            };
            let mtime = match modified.duration_since(std::time::UNIX_EPOCH) {
                Ok(duration) => duration.as_secs_f64(),
                Err(error) => -error.duration().as_secs_f64(),
            };
            if mtime > threshold {
                continue;
            }
            let path = entry.path();
            if metadata.is_dir() {
                let _ = std::fs::remove_dir_all(&path);
            } else {
                let _ = std::fs::remove_file(&path);
            }
        }
    }
}

static NEXT_APP_KEY: AtomicU64 = AtomicU64::new(1);

thread_local! {
    /// Keys of the apps created on this thread. Listeners and result callbacks
    /// capture only the key; if they fire on the main thread they call the app
    /// directly, otherwise they hop to the main context first.
    static APPS: RefCell<HashMap<u64, Weak<UlauncherApp>>> = RefCell::new(HashMap::new());
}

fn next_app_key() -> u64 {
    NEXT_APP_KEY.fetch_add(1, Ordering::Relaxed)
}

fn dispatch_app<F>(key: u64, action: F)
where
    F: FnOnce(&UlauncherApp) + Send + 'static,
{
    let weak = APPS.with(|apps| apps.borrow().get(&key).cloned());
    if let Some(app) = weak.and_then(|weak| weak.upgrade()) {
        action(&app);
        return;
    }
    glib::MainContext::default().invoke(move || {
        let weak = APPS.with(|apps| apps.borrow().get(&key).cloned());
        if let Some(app) = weak.and_then(|weak| weak.upgrade()) {
            action(&app);
        }
    });
}

fn register_app_events(key: u64) {
    let bus = EventBus::new();

    bus.on("app:set_query", move |payload| {
        let value = payload.first().map(crate::data::py_str).unwrap_or_default();
        let update_input = payload.get(1).map(crate::data::py_truthy).unwrap_or(true);
        dispatch_app(key, move |app| app.set_query(&value, update_input));
    });

    bus.on("app:copy_and_close", move |payload| {
        let data = payload.first().map(crate::data::py_str).unwrap_or_default();
        dispatch_app(key, move |app| app.copy_and_close(&data));
    });

    bus.on("app:clipboard_store", move |payload| {
        let data = payload.first().map(crate::data::py_str).unwrap_or_default();
        dispatch_app(key, move |app| app.clipboard_store(&data));
    });

    bus.on("app:show_notification", move |payload| {
        let payload = payload.clone();
        dispatch_app(key, move |app| {
            let notification_id = payload.first().and_then(|value| match value {
                Json::Null => None,
                Json::Str(value) => Some(value.clone()),
                other => Some(crate::data::py_str(other)),
            });
            let title = payload.get(1).map(crate::data::py_str).unwrap_or_default();
            let body = payload.get(2).map(crate::data::py_str).unwrap_or_default();
            let default_action = payload
                .get(3)
                .and_then(Json::as_str)
                .unwrap_or("-")
                .to_string();
            app.show_notification(notification_id.as_deref(), &title, &body, &default_action);
        });
    });

    bus.on_simple("app:reload_query", move || {
        dispatch_app(key, |app| app.reload_query());
    });

    bus.on("app:toggle_hold", move |payload| {
        let value = payload.first().map(crate::data::py_truthy).unwrap_or(false);
        dispatch_app(key, move |app| app.toggle_hold(value));
    });

    bus.on("app:toggle_tray_icon", move |payload| {
        let enable = payload.first().map(crate::data::py_truthy).unwrap_or(false);
        dispatch_app(key, move |app| app.toggle_tray_icon(enable));
    });

    bus.on_simple("app:show_launcher", move || {
        dispatch_app(key, |app| app.show_launcher());
    });

    bus.on("app:show_preferences", move |payload| {
        let page = payload.first().and_then(Json::as_str).map(str::to_string);
        dispatch_app(key, move |app| app.show_preferences(page.as_deref()));
    });

    bus.on_simple("app:close_launcher", move || {
        dispatch_app(key, |app| app.close_launcher());
    });

    bus.on_simple("app:quit", move || {
        dispatch_app(key, |app| app.quit());
    });
}

/// The process's GTK application.
pub struct UlauncherApp {
    this: Weak<UlauncherApp>,
    key: u64,
    application: gtk::Application,
    external_backend: Option<String>,
    query: RefCell<String>,
    skip_next_activate: Cell<bool>,
    persistent: Cell<bool>,
    startup_display_backend: RefCell<Option<String>>,
    restart_requested: Cell<bool>,
    core: RefCell<Option<UlauncherCore>>,
    main_window: RefCell<Option<Rc<UlauncherWindow>>>,
    preferences: RefCell<Option<Rc<PreferencesWindow>>>,
    tray_icon: RefCell<Option<TrayIcon>>,
    base_hold: RefCell<Option<gio::ApplicationHoldGuard>>,
    persistent_hold: RefCell<Option<gio::ApplicationHoldGuard>>,
}

impl UlauncherApp {
    fn new(
        application: gtk::Application,
        external_backend: Option<String>,
        this: Weak<UlauncherApp>,
        key: u64,
    ) -> Self {
        register_app_events(key);
        Self {
            this,
            key,
            application,
            external_backend,
            query: RefCell::new(String::new()),
            skip_next_activate: Cell::new(false),
            persistent: Cell::new(false),
            startup_display_backend: RefCell::new(None),
            restart_requested: Cell::new(false),
            core: RefCell::new(None),
            main_window: RefCell::new(None),
            preferences: RefCell::new(None),
            tray_icon: RefCell::new(None),
            base_hold: RefCell::new(None),
            persistent_hold: RefCell::new(None),
        }
    }

    fn register_actions(&self) {
        self.add_action("show-preferences", None, |app, _| {
            app.show_preferences(None);
        });
        self.add_action("show-window", None, |app, _| app.show_launcher());
        self.add_action("hide-window", None, |app, _| app.close_launcher());
        self.add_action("toggle-window", None, |app, _| app.toggle_window());
        self.add_action(
            "toggle-tray-icon",
            Some(glib::VariantTy::BOOLEAN),
            |app, value| {
                let enable = value.and_then(|value| value.get::<bool>()).unwrap_or(false);
                app.toggle_tray_icon(enable);
            },
        );
        self.add_action("set-query", Some(glib::VariantTy::STRING), |app, value| {
            let query = value
                .and_then(|value| value.str())
                .unwrap_or("")
                .to_string();
            app.activate_query(&query);
        });
        self.add_action(
            "trigger-event",
            Some(glib::VariantTy::STRING),
            |app, value| {
                let message = value
                    .and_then(|value| value.str())
                    .unwrap_or("")
                    .to_string();
                app.delegate_custom_message(&message);
            },
        );
    }

    fn add_action(
        &self,
        name: &str,
        parameter: Option<&glib::VariantTy>,
        handler: impl Fn(&UlauncherApp, Option<&glib::Variant>) + 'static,
    ) {
        let action = gio::SimpleAction::new(name, parameter);
        let weak = self.this.clone();
        action.connect_activate(move |_, value| {
            if let Some(app) = weak.upgrade() {
                handler(&app, value);
            }
        });
        self.application.add_action(&action);
    }

    fn setup(&self) {
        let settings = Settings::load();
        *self.startup_display_backend.borrow_mut() = crate::display_backend::preferred_backend(
            &settings.display_backend(),
            self.external_backend.as_deref(),
        );
        *self.core.borrow_mut() = Some(default_core(Arc::new(GlibTimerScheduler)));

        // Always hold on app start (conditionally release after closing the window).
        self.base_hold.borrow_mut().replace(self.application.hold());
        let persistent = settings.is_persistent();
        self.persistent.set(persistent);
        if persistent {
            // Sync the additional hold with the user settings.
            self.persistent_hold
                .borrow_mut()
                .replace(self.application.hold());

            // Warm the modes so extension handlers register and enabled extensions
            // start. Skip if a window exists - it needs to control when this runs
            // for startup performance reasons.
            let weak = self.this.clone();
            scheduling::run_when_idle(move || {
                if let Some(app) = weak.upgrade() {
                    let has_window = app.main_window.borrow().is_some();
                    if !has_window {
                        if let Some(core) = app.core.borrow().clone() {
                            core.load_triggers(false);
                        }
                    }
                }
            });
        }

        if settings.show_tray_icon() && persistent {
            self.toggle_tray_icon(true);
        }

        if paths::is_first_run() || !settings.hotkey_show_app().is_empty() {
            if hotkey_controller::is_supported() {
                let mut hotkey = "<Primary>space".to_string();
                if !settings.hotkey_show_app().is_empty() && !hotkey_controller::is_plasma() {
                    hotkey = settings.hotkey_show_app();
                }
                if hotkey_controller::setup_default(&hotkey) {
                    let (key, modifiers) = gtk::accelerator_parse(&hotkey);
                    let display_name = gtk::accelerator_get_label(key, modifiers)
                        .map(|value| value.to_string())
                        .unwrap_or_default();
                    let body = format!(
                        "Ulauncher has added a global keyboard shortcut: \"{display_name}\" to your desktop settings"
                    );
                    self.show_notification(
                        Some("de_hotkey_auto_created"),
                        "Global shortcut created",
                        &body,
                        "-",
                    );
                }
            } else {
                let body = "Ulauncher doesn't support setting global keyboard shortcuts for your desktop. \
                            There are more details on this in the preferences view (click here to open).";
                self.show_notification(
                    Some("de_hotkey_unsupported"),
                    "Cannot create global shortcut",
                    body,
                    "app.show-preferences",
                );
            }

            // Remove json file setting so the notification won't show again.
            let _ = settings.set("hotkey_show_app", Json::Str(String::new()));
            let _ = settings.save();
        }
    }

    fn show_notification(
        &self,
        notification_id: Option<&str>,
        title: &str,
        body: &str,
        default_action: &str,
    ) {
        let notification = gio::Notification::new(title);
        // Defaults to the non-existing action "-" to prevent activating on click.
        notification.set_default_action(default_action);
        notification.set_body(Some(body));
        notification.set_priority(gio::NotificationPriority::Urgent);
        self.application
            .send_notification(notification_id, &notification);
    }

    fn clipboard_store(&self, data: &str) {
        let clipboard = gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD);
        clipboard.set_text(data);
        clipboard.store();
    }

    fn copy_and_close(&self, data: &str) {
        self.clipboard_store(data);
        self.close_launcher();
    }

    fn has_windows(&self) -> bool {
        self.main_window.borrow().is_some() || self.preferences.borrow().is_some()
    }

    fn show_launcher(&self) {
        let stale = self
            .main_window
            .borrow()
            .as_ref()
            .is_some_and(|window| window.widget().window().is_none());
        if stale {
            log::warn!("Ignoring stale main window reference");
            *self.main_window.borrow_mut() = None;
        }

        if self.main_window.borrow().is_some() {
            return;
        }

        let Some(this) = self.this.upgrade() else {
            return;
        };
        let host: Rc<dyn WindowHost> = this.clone();
        let main_window = UlauncherWindow::new(&self.application, host);
        let weak = Rc::downgrade(&this);
        main_window.widget().connect_destroy(move |_| {
            if let Some(app) = weak.upgrade() {
                *app.main_window.borrow_mut() = None;
                app.on_window_destroyed(WindowKey::Main);
            }
        });
        *self.main_window.borrow_mut() = Some(main_window);
    }

    fn needs_restart(&self) -> bool {
        // Read from disk, not the cache: save() updates the cache before the write,
        // so a failed write must not queue a restart that would reload the old value.
        let settings = Settings::load_force();
        let startup_backend = self.startup_display_backend.borrow().clone();
        needs_restart_for(
            self.persistent.get(),
            startup_backend.as_deref(),
            &settings.display_backend(),
            self.external_backend.as_deref(),
        )
    }

    fn restart(&self) {
        let systemd = SystemdController::new("ulauncher");
        let status = systemd.status();
        let plan = plan_restart(&status, |no_block| systemd.restart(no_block));
        if !plan.quit {
            log::error!("Could not ask systemd to restart Ulauncher; keeping the current process");
            return;
        }
        if plan.reexec {
            self.restart_requested.set(true);
        }
        // Still unwinding the destroy handler; quit when idle.
        let weak = self.this.clone();
        scheduling::run_when_idle(move || {
            if let Some(app) = weak.upgrade() {
                app.quit();
            }
        });
    }

    fn on_window_destroyed(&self, key: WindowKey) {
        let has_windows = self.has_windows();
        let persistent = self.persistent.get();
        let needs_restart = key == WindowKey::Preferences && self.needs_restart();
        match window_destroyed_action(key, has_windows, persistent, needs_restart) {
            WindowDestroyedAction::Restart => self.restart(),
            WindowDestroyedAction::ScheduleQuit => {
                // Clipboard contents only live as long as the owning app, and
                // clipboard managers need time to snapshot them after we set
                // ownership. Re-check windows in case the user re-opened it
                // during the delay.
                let weak = self.this.clone();
                scheduling::timer(1.0, move || {
                    if let Some(app) = weak.upgrade() {
                        if !app.has_windows() {
                            app.quit();
                        }
                    }
                });
            }
            WindowDestroyedAction::None => {}
        }
    }

    fn show_results(&self, update: &ResultsUpdate) {
        let main_window = self.main_window.borrow().clone();
        if let Some(main_window) = main_window {
            main_window.show_results(update);
        }
    }

    fn results_callback(&self) -> ResultsCallback {
        let key = self.key;
        Arc::new(move |update: &ResultsUpdate| {
            let update = update.clone();
            dispatch_app(key, move |app| app.show_results(&update));
        })
    }

    fn close_launcher(&self) {
        let main_window = self.main_window.borrow().clone();
        if let Some(main_window) = main_window {
            main_window.close(false);
        }
    }

    fn show_preferences(&self, page: Option<&str>) {
        // It's technically possible to trigger this action before the app has
        // started, in which case we would have to start all the modes and
        // extensions just for the preferences, and the CLI would send D-Bus
        // messages to the preferences (which would break `ulauncher preview`).
        if !self.persistent.get() && !self.has_windows() {
            log::error!("You have to start Ulauncher before you can open preferences.");
            self.quit();
            return;
        }

        // Register preferences before closing the main window, so the main
        // destroy handler sees a remaining window and doesn't quit the app on
        // non-persistent setups.
        let mut preferences = self.preferences.borrow().clone();
        if let Some(existing) = &preferences {
            if existing.widget().window().is_none() {
                log::warn!(
                    "Ignoring stale Preferences window reference (suspecting a memory leak)"
                );
                *self.preferences.borrow_mut() = None;
                preferences = None;
            }
        }
        let is_new = preferences.is_none();
        let preferences = if let Some(preferences) = preferences {
            preferences
        } else {
            let Some(this) = self.this.upgrade() else {
                return;
            };
            let host: Rc<dyn PreferencesHost> = this.clone();
            let preferences = PreferencesWindow::new(&self.application, host);
            let weak = Rc::downgrade(&this);
            preferences.widget().connect_destroy(move |_| {
                if let Some(app) = weak.upgrade() {
                    *app.preferences.borrow_mut() = None;
                    app.on_window_destroyed(WindowKey::Preferences);
                }
            });
            *self.preferences.borrow_mut() = Some(Rc::clone(&preferences));
            preferences
        };

        let main_window = self.main_window.borrow().clone();
        if let Some(main_window) = main_window {
            main_window.close(true);
        }

        if is_new {
            preferences.show(page);
        } else {
            preferences.present(page);
        }
    }

    fn activate_query(&self, query_str: &str) {
        self.application.activate();
        self.set_query(query_str, true);
    }

    fn toggle_window(&self) {
        if self.main_window.borrow().is_some() {
            self.close_launcher();
        } else {
            self.show_launcher();
        }
    }

    fn delegate_custom_message(&self, json_message: &str) {
        match json::parse_py(json_message) {
            Ok(data) => {
                if crate::data::py_truthy(&data) {
                    if let Some(object) = data.as_object() {
                        let name = object.get("name").and_then(Json::as_str);
                        let args = object.get("args").and_then(Json::as_array);
                        if let (Some(name), Some(args)) = (name, args) {
                            EventBus::new().emit(name, args.clone());
                            return;
                        }
                    }
                }
                log::error!(
                    "Custom message fields 'name' or 'args' are missing or invalid: {json_message}"
                );
            }
            Err(error) => {
                log::error!("Failed to parse custom message as JSON: {json_message} ({error})");
            }
        }
    }

    fn toggle_tray_icon(&self, enable: bool) {
        if self.tray_icon.borrow().is_none() {
            let weak = self.this.clone();
            let show_launcher: Rc<dyn Fn()> = {
                let weak = weak.clone();
                Rc::new(move || {
                    if let Some(app) = weak.upgrade() {
                        app.show_launcher();
                    }
                })
            };
            let show_preferences: Rc<dyn Fn(Option<String>)> = {
                let weak = weak.clone();
                Rc::new(move |page| {
                    if let Some(app) = weak.upgrade() {
                        app.show_preferences(page.as_deref());
                    }
                })
            };
            let quit: Rc<dyn Fn()> = Rc::new(move || {
                if let Some(app) = weak.upgrade() {
                    app.quit();
                }
            });
            let actions = TrayActions {
                show_launcher,
                show_preferences,
                quit,
            };
            let tray = TrayIcon::new(is_x11_compatible(), actions);
            *self.tray_icon.borrow_mut() = Some(tray);
        }
        // A tray icon is only meaningful while the app keeps running in the background.
        let effective = enable && self.persistent.get();
        if let Some(tray) = self.tray_icon.borrow().as_ref() {
            tray.switch(effective);
        }
    }

    fn toggle_hold(&self, value: bool) {
        // Idempotent: gio's release() logs a critical warning on underflow.
        if value != self.persistent.get() {
            self.persistent.set(value);
            if value {
                self.persistent_hold
                    .borrow_mut()
                    .replace(self.application.hold());
            } else {
                self.persistent_hold.borrow_mut().take();
            }
            self.toggle_tray_icon(Settings::load().show_tray_icon());
            // Persistence decides whether a pending backend change is still
            // applied by a restart.
            let preferences = self.preferences.borrow().clone();
            if let Some(preferences) = preferences {
                preferences.update_restart_banner();
            }
        }
    }

    fn cleanup(&self) {
        crate::extension_service::ext_service().detach_preview_log();

        // Prune staging entries, except recent entries (within 1h) since they
        // could be ongoing installs via the CLI.
        let user_paths = paths::paths();
        let roots = vec![
            user_paths.extensions_staging.clone(),
            user_paths.themes_staging.clone(),
            user_paths.pending_staging.clone(),
        ];
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_secs_f64())
            .unwrap_or(0.0);
        cleanup_staging_roots(&roots, now);
    }

    fn quit(&self) {
        self.cleanup();
        self.application.quit();
    }

    fn set_query(&self, value: &str, update_input: bool) {
        let query = value.trim_start().to_string();
        *self.query.borrow_mut() = query.clone();
        if update_input {
            let main_window = self.main_window.borrow().clone();
            if let Some(main_window) = main_window {
                main_window.set_input(&query);
            }
        }
    }

    fn query_changed(&self, query_str: &str) {
        let query = query_str.trim_start().to_string();
        *self.query.borrow_mut() = query.clone();
        let core = self.core.borrow().clone();
        if let Some(core) = core {
            core.set_query(&query, self.results_callback());
        }
    }

    fn reload_query(&self) {
        if self.main_window.borrow().is_some() {
            let query = self.query.borrow().clone();
            let core = self.core.borrow().clone();
            if let Some(core) = core {
                core.set_query(&query, self.results_callback());
            }
        }
    }

    fn window_ready(&self) {
        let core = self.core.borrow().clone();
        if let Some(core) = core {
            core.load_triggers(true);
            let query = self.query.borrow().clone();
            core.set_query(&query, self.results_callback());
        }
    }

    fn activate_result(&self, result: crate::internals::Result, alt: bool) {
        let core = self.core.borrow().clone();
        if let Some(core) = core {
            core.activate_result(&result, self.results_callback(), alt);
        }
    }

    fn handle_backspace(&self, query_str: &str) -> bool {
        let core = self.core.borrow().clone();
        core.map(|core| core.handle_backspace(query_str))
            .unwrap_or(false)
    }

    fn start(&self, activate: bool) -> i32 {
        if let Err(error) = self.application.register(None::<&gio::Cancellable>) {
            log::error!("Failed to register application: {error}");
        }
        if self.application.is_remote() && !activate {
            // Daemon already running in another process; this invocation has nothing to do.
            return 0;
        }
        self.skip_next_activate.set(!activate);
        let exit = self.application.run_with_args::<&str>(&[]);
        if exit == glib::ExitCode::SUCCESS {
            0
        } else {
            i32::from(exit.get())
        }
    }
}

impl Drop for UlauncherApp {
    fn drop(&mut self) {
        let key = self.key;
        let _ = APPS.try_with(|apps| {
            if let Ok(mut apps) = apps.try_borrow_mut() {
                apps.remove(&key);
            }
        });
    }
}

impl PreferencesHost for UlauncherApp {
    fn needs_restart(&self) -> bool {
        UlauncherApp::needs_restart(self)
    }

    fn external_backend(&self) -> Option<String> {
        self.external_backend.clone()
    }
}

impl WindowHost for UlauncherApp {
    fn query(&self) -> String {
        self.query.borrow().clone()
    }

    fn query_changed(&self, query_str: &str) {
        UlauncherApp::query_changed(self, query_str);
    }

    fn activate_result(&self, result: crate::internals::Result, alt: bool) {
        UlauncherApp::activate_result(self, result, alt);
    }

    fn handle_backspace(&self, query_str: &str) -> bool {
        UlauncherApp::handle_backspace(self, query_str)
    }

    fn window_ready(&self) {
        UlauncherApp::window_ready(self);
    }

    fn show_preferences(&self) {
        UlauncherApp::show_preferences(self, None);
    }

    fn set_query(&self, value: &str, update_input: bool) {
        UlauncherApp::set_query(self, value, update_input);
    }
}

/// Build and run the application.
///
/// `restart_env` is the environment the process started with: a requested restart
/// switches back to GDK_BACKEND as it was, not the value this run forced.
pub fn run(
    args: &CliArguments,
    external_backend: Option<&str>,
    restart_env: &[(String, String)],
) -> i32 {
    let application = gtk::Application::new(Some(paths::application_id()), Default::default());
    let key = next_app_key();
    let app = Rc::new_cyclic(|this| {
        UlauncherApp::new(
            application.clone(),
            external_backend.map(str::to_string),
            this.clone(),
            key,
        )
    });
    APPS.with(|apps| apps.borrow_mut().insert(key, Rc::downgrade(&app)));

    {
        let weak = Rc::downgrade(&app);
        application.connect_startup(move |_| {
            if let Some(app) = weak.upgrade() {
                app.register_actions();
                app.setup();
                let key = app.key;
                crate::signal_watch::on_termination(move || {
                    dispatch_app(key, |app| app.quit());
                    false
                });
            }
        });
    }

    {
        let weak = Rc::downgrade(&app);
        application.connect_activate(move |_| {
            if let Some(app) = weak.upgrade() {
                if app.skip_next_activate.get() {
                    app.skip_next_activate.set(false);
                    return;
                }
                log::debug!("Activated via gapplication");
                app.show_launcher();
            }
        });
    }

    // Perf-test probe (see UlauncherWindow.on_initial_draw): when
    // ULAUNCHER_PERF_START_BOOTTIME is set, schedule the launcher to open as
    // soon as the main loop is idle so the probe can measure cold-start to
    // first input. Without this, `ulauncher start` would register as a daemon
    // and idle until an external D-Bus activation arrived.
    if std::env::var("ULAUNCHER_PERF_START_BOOTTIME").is_ok_and(|value| !value.is_empty()) {
        let weak = Rc::downgrade(&app);
        scheduling::run_when_idle(move || {
            if let Some(app) = weak.upgrade() {
                app.show_launcher();
            }
        });
    }

    let exit = app.start(false);

    if app.restart_requested.get() {
        let executable = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("ulauncher"));
        let mut command = std::process::Command::new(executable);
        command.arg("start");
        if args.verbose {
            command.arg("--verbose");
        }
        command.env_clear();
        for (name, value) in restart_env {
            command.env(name, value);
        }
        use std::os::unix::process::CommandExt;
        let error = command.exec();
        log::error!("Failed to restart Ulauncher: {error}");
    }

    exit
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn action_names_match_the_cli() {
        assert!(ACTION_NAMES.contains(&"show-window"));
        assert!(ACTION_NAMES.contains(&"toggle-window"));
        assert!(ACTION_NAMES.contains(&"set-query"));
        assert!(ACTION_NAMES.contains(&"show-preferences"));
        assert_eq!(crate::paths::application_id(), "io.ulauncher.Ulauncher");
    }
}
