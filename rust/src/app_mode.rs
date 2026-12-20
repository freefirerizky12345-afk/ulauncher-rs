//! The app result and launch machinery, mirroring:
//! - `ulauncher/modes/apps/app_result.py`
//! - `ulauncher/modes/apps/launch_app.py`
//! - `ulauncher/modes/apps/terminal_emulators.py`
//!
//! The Python code subclasses `Result` to carry `app_id`, `keywords`, and the
//! resolved executable name. [`AppResult`] keeps the same JSON shape (including
//! the underscore-prefixed `_executable` key, which Python serializes because
//! `BaseDataClass` is a dict) and delegates the common fields to a [`Result`].

use std::path::Path;

use gio::prelude::*;

use crate::desktop_app_info::DesktopAppInfo;
use crate::internals::{ActionDef, Actions, Effect, Result};
use crate::json::Json;
use crate::launch_context::get_launch_context;
use crate::launch_detached::launch_detached;
use crate::library;
use crate::settings::Settings;
use crate::shlex_py;

/// Action ids for desktop entry actions are prefixed to keep them apart from
/// `"launch"`.
pub const ACTION_PREFIX: &str = "action:";

/// An installed application, as a searchable result.
#[derive(Debug, Clone, PartialEq)]
pub struct AppResult {
    pub result: Result,
    pub app_id: String,
    pub keywords: Vec<String>,
    /// `basename(TryExec or get_executable())`: the command name, which is not
    /// always the program that gets started (`env`, `sh -c` wrappers).
    pub executable: String,
}

impl AppResult {
    /// `AppResult(app_info)`.
    pub fn new(app_info: &DesktopAppInfo) -> Self {
        let mut actions = Actions::new();
        actions.insert("launch".to_string(), ActionDef::new("Launch application"));
        for action_name in app_info.list_actions() {
            // `if display_name := ...`: an empty or missing name hides the action.
            if let Some(display_name) = app_info.get_action_name(&action_name) {
                if !display_name.is_empty() {
                    actions.insert(
                        format!("{ACTION_PREFIX}{action_name}"),
                        ActionDef::new(display_name),
                    );
                }
            }
        }

        let description = app_info
            .get_description()
            .filter(|description| !description.is_empty())
            .or_else(|| app_info.get_generic_name())
            .unwrap_or_default();

        let result = Result {
            name: app_info.get_display_name(),
            icon: app_info.get_string("Icon").unwrap_or_default(),
            description,
            actions,
            searchable: true,
            app_id: Some(app_info.get_id().unwrap_or_default()),
            ..Result::default()
        };

        let executable_source = app_info
            .get_string("TryExec")
            .filter(|value| !value.is_empty())
            .or_else(|| app_info.get_executable())
            .unwrap_or_default();
        let executable = Path::new(&executable_source)
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();

        Self {
            app_id: app_info.get_id().unwrap_or_default(),
            keywords: app_info.get_keywords().unwrap_or_default(),
            executable,
            result,
        }
    }

    /// `AppResult.from_id`: load a desktop entry, or `None` when it is gone.
    pub fn from_id(app_id: &str) -> Option<Self> {
        let app_info = DesktopAppInfo::new(app_id)?;
        Some(Self::new(&app_info))
    }

    pub fn get_searchable_fields(&self) -> Vec<(String, f64)> {
        let mut frequency_weight = 1.0;
        let sorted_app_ids = crate::state::AppRankings::load().get_app_ids();
        let count = sorted_app_ids.len();
        if count > 0 {
            let index = sorted_app_ids
                .iter()
                .position(|candidate| candidate == &self.app_id)
                .unwrap_or(count);
            frequency_weight = 1.0 - (index as f64 / count as f64 * 0.1) + 0.05;
        }

        let mut fields = vec![
            (self.result.name.clone(), 1.0 * frequency_weight),
            (self.executable.clone(), 0.8 * frequency_weight),
            (self.result.description.clone(), 0.7 * frequency_weight),
        ];
        for keyword in &self.keywords {
            fields.push((keyword.clone(), 0.6 * frequency_weight));
        }
        fields
    }

    /// `Result.search_score` with `AppResult`'s searchable fields.
    pub fn search_score(&self, query_str: &str) -> f64 {
        if !self.result.searchable {
            return 0.0;
        }
        self.get_searchable_fields()
            .iter()
            .map(|(field, weight)| crate::fuzzy::get_score(query_str, field) * weight)
            .fold(0.0_f64, f64::max)
    }

    /// The wire format: `Result.to_json` plus the subclass fields.
    pub fn to_json(&self) -> Json {
        let Json::Object(mut map) = self.result.to_json() else {
            unreachable!("Result::to_json always returns an object");
        };
        // Python keeps the declaration order of `AppResult`'s own fields after the
        // inherited ones, and BaseDataClass deep-copies list defaults.
        map.insert(
            "keywords".to_string(),
            Json::Array(self.keywords.iter().cloned().map(Json::Str).collect()),
        );
        map.insert(
            "_executable".to_string(),
            Json::Str(self.executable.clone()),
        );
        Json::Object(map)
    }
}

/// `try_raise_app`.
pub fn try_raise_app(app_id: &str) -> bool {
    crate::x11_window_stack::try_raise_app(app_id)
}

/// `_get_action_exec`: the `Exec` line of a `[Desktop Action ...]` group.
fn get_action_exec(action_name: &str, desktop_entry_path: Option<&str>) -> Option<String> {
    use std::ffi::CString;

    let path = desktop_entry_path?;
    let path = CString::new(path).ok()?;
    let group = CString::new(format!("Desktop Action {action_name}")).ok()?;
    let key = CString::new("Exec").ok()?;
    unsafe {
        let key_file = glib::ffi::g_key_file_new();
        if key_file.is_null() {
            return None;
        }
        let mut error: *mut glib::ffi::GError = std::ptr::null_mut();
        let loaded = glib::ffi::g_key_file_load_from_file(key_file, path.as_ptr(), 0, &mut error);
        let value = if loaded == 0 {
            if !error.is_null() {
                glib::ffi::g_error_free(error);
            }
            None
        } else {
            let raw = glib::ffi::g_key_file_get_string(
                key_file,
                group.as_ptr(),
                key.as_ptr(),
                &mut error,
            );
            if raw.is_null() {
                if !error.is_null() {
                    glib::ffi::g_error_free(error);
                }
                None
            } else {
                let value = std::ffi::CStr::from_ptr(raw).to_string_lossy().into_owned();
                glib::ffi::g_free(raw.cast());
                Some(value)
            }
        };
        glib::ffi::g_key_file_free(key_file);
        value
    }
}

/// `get_exec`: the launch command with field codes resolved, or `None`.
pub fn get_exec(app: &DesktopAppInfo, action_name: Option<&str>) -> Option<String> {
    let desktop_entry_path = app.get_filename();
    let exec_line = match action_name {
        Some(action_name) => get_action_exec(action_name, desktop_entry_path.as_deref()),
        None => app.get_commandline(),
    }?;
    if exec_line.is_empty() {
        return None;
    }
    let exec_line = match &desktop_entry_path {
        Some(path) => exec_line.replace("%k", path),
        None => exec_line,
    };
    Some(strip_field_codes(&exec_line))
}

/// `re.sub(r"\%[uUfFdDnNickvm]", "", exec_line).strip()`.
///
/// The character class is exactly `uUfFdDnNickvm`; `%i` takes two arguments in
/// the spec but Ulauncher drops the code and leaves them.
fn strip_field_codes(exec_line: &str) -> String {
    let mut stripped = String::with_capacity(exec_line.len());
    let mut chars = exec_line.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '%' {
            if let Some(next) = chars.peek() {
                if matches!(
                    next,
                    'u' | 'U' | 'f' | 'F' | 'd' | 'D' | 'n' | 'N' | 'i' | 'c' | 'k' | 'v' | 'm'
                ) {
                    chars.next();
                    continue;
                }
            }
        }
        stripped.push(ch);
    }
    stripped.trim().to_string()
}

/// `_split_runnable_terminal_command`: argv, or a warning and `None` when the
/// configured command cannot run.
pub fn split_runnable_terminal_command(terminal_command: &str) -> Option<Vec<String>> {
    let argv = shlex_py::split(terminal_command).ok();
    if let Some(argv) = &argv {
        if let Some(first) = argv.first() {
            if library::which(first).is_some() {
                return argv.clone().into();
            }
        }
    }
    log::warn!(
        "Terminal command {terminal_command:?} can't run. Using the default terminal instead"
    );
    crate::eventbus::EventBus::new().emit(
        "app:show_notification",
        vec![
            Json::Str("terminal_command_unavailable".to_string()),
            Json::Str("Terminal not found".to_string()),
            Json::Str(format!(
                "Could not run the terminal command \"{terminal_command}\", so the default terminal was used. \
                 Click here to change it in the preferences."
            )),
            Json::Str("app.show-preferences".to_string()),
        ],
    );
    None
}

/// `Path(desktop_entry_name).stem` when the name ends in `.desktop`, else the
/// name unchanged.
fn desktop_app_id(desktop_entry_name: &str) -> String {
    if !desktop_entry_name.ends_with(".desktop") {
        return desktop_entry_name.to_string();
    }
    // `Path::file_stem` drops the whole suffix, but `".desktop"` alone has no
    // stem in Python (`Path(".desktop").stem == ".desktop"`), and neither do names
    // made only of dots.
    let path = Path::new(desktop_entry_name);
    match path.file_stem() {
        Some(stem) if !stem.is_empty() => stem.to_string_lossy().into_owned(),
        _ => desktop_entry_name.to_string(),
    }
}

/// What `launch_app` will do once it decides the entry can be started.
#[derive(Debug, Clone, PartialEq)]
pub enum LaunchAction {
    /// Let Gio run a desktop action, the only route for DBus activation or an
    /// action without a usable `Exec`.
    DesktopAction {
        action_name: String,
        /// `GDK_BACKEND` is cleared on the launch context so the started app does
        /// not inherit Ulauncher's backend (X11 apps would open on XWayland).
        unset_gdk_backend: bool,
    },
    /// Spawn the resolved command.
    Spawn {
        cmd: Vec<String>,
        working_dir: Option<String>,
        /// Ask GTK for a startup ID: without one the application cannot raise
        /// itself, and asking when the entry never completes it leaves the busy
        /// cursor on screen until it times out.
        startup_notify: bool,
    },
}

/// The decision `launch_app` makes, before any side effects.
#[derive(Debug, Clone, PartialEq)]
pub struct LaunchPlan {
    /// Try to raise the running app first, and skip spawning when it worked.
    pub raise_app_id: Option<String>,
    pub action: LaunchAction,
}

/// `launch_app`'s resolution step, without starting anything.
///
/// Returns `None` when the entry cannot be launched, after logging why: Python
/// returns `False` from `launch_app` in the same cases.
pub fn plan_launch(
    desktop_entry_name: &str,
    action_name: Option<&str>,
    settings: &Settings,
) -> Option<LaunchPlan> {
    let app_id = desktop_app_id(desktop_entry_name);
    let Some(app) = DesktopAppInfo::new(desktop_entry_name) else {
        log::error!("Could not load app {desktop_entry_name}");
        return None;
    };

    let is_dbus = app.get_boolean("DBusActivatable");
    let is_terminal = app.get_boolean("Terminal");
    let terminal_command = settings.terminal_command();
    let terminal_argv = if is_terminal && !terminal_command.is_empty() {
        split_runnable_terminal_command(&terminal_command)
    } else {
        None
    };
    let app_exec = get_exec(&app, action_name);

    if let Some(action_name) = action_name {
        if is_dbus || app_exec.is_none() || (is_terminal && terminal_argv.is_none()) {
            return Some(LaunchPlan {
                raise_app_id: None,
                action: LaunchAction::DesktopAction {
                    action_name: action_name.to_string(),
                    unset_gdk_backend: std::env::var("GDK_BACKEND").as_deref() != Ok("wayland"),
                },
            });
        }
    }

    let raise_app_id = if action_name.is_none()
        && (settings.raise_if_started() || app.get_boolean("SingleMainWindow"))
    {
        Some(
            app.get_string("StartupWMClass")
                .filter(|value| !value.is_empty())
                .unwrap_or_else(|| match &app_exec {
                    Some(exec) => Path::new(exec)
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_else(|| app_id.clone()),
                    None => app_id.clone(),
                })
                .to_lowercase(),
        )
    } else {
        None
    };

    // `gapplication` and `gtk-launch` read the entry themselves, so they work
    // without a resolved `Exec`.
    let cmd = if is_dbus {
        vec![
            "gapplication".to_string(),
            "launch".to_string(),
            app_id.clone(),
        ]
    } else if is_terminal && terminal_argv.is_none() {
        vec!["gtk-launch".to_string(), app_id.clone()]
    } else if let Some(app_exec) = &app_exec {
        let Some(app_argv) = shlex_py::split(app_exec).ok() else {
            log::error!("Could not parse Exec for app {app_id}: {app_exec:?}");
            return None;
        };
        match &terminal_argv {
            Some(terminal_argv) => terminal_argv
                .iter()
                .chain(app_argv.iter())
                .cloned()
                .collect(),
            None => app_argv,
        }
    } else {
        log::error!("Could not get Exec for app {app_id}");
        return None;
    };

    Some(LaunchPlan {
        raise_app_id,
        // Both apply to every spawn branch: `gapplication launch` and
        // `gtk-launch` also read `Path=` and complete the startup
        // notification.
        action: LaunchAction::Spawn {
            cmd,
            working_dir: app.get_string("Path"),
            startup_notify: app.get_boolean("StartupNotify"),
        },
    })
}

/// `launch_app`: start a desktop entry (or one of its actions).
///
/// Returns whether a launch was attempted, matching the Python return value.
pub fn launch_app(desktop_entry_name: &str, action_name: Option<&str>) -> bool {
    launch_app_with_settings(desktop_entry_name, action_name, &Settings::load())
}

/// `launch_app` with an explicit settings object, so callers that already loaded
/// the settings do not reload them (and tests can pass their own).
pub fn launch_app_with_settings(
    desktop_entry_name: &str,
    action_name: Option<&str>,
    settings: &Settings,
) -> bool {
    let app_id = desktop_app_id(desktop_entry_name);
    let Some(plan) = plan_launch(desktop_entry_name, action_name, settings) else {
        return false;
    };
    if let Some(app_wm_id) = &plan.raise_app_id {
        if try_raise_app(app_wm_id) {
            return true;
        }
    }
    match plan.action {
        LaunchAction::DesktopAction {
            action_name,
            unset_gdk_backend,
        } => {
            let Some(app) = DesktopAppInfo::new(desktop_entry_name) else {
                return false;
            };
            let launch_context = get_launch_context();
            if unset_gdk_backend {
                launch_context.unsetenv("GDK_BACKEND");
            }
            app.launch_action(&action_name, Some(&launch_context));
        }
        LaunchAction::Spawn {
            cmd,
            working_dir,
            startup_notify,
        } => {
            log::info!(
                "Run {} ({}) Exec {cmd:?}",
                match action_name {
                    Some(action_name) => format!("action {action_name}"),
                    None => "application".to_string(),
                },
                app_id
            );
            let startup_notify_id = if startup_notify {
                let app = DesktopAppInfo::new(desktop_entry_name);
                get_launch_context()
                    .startup_notify_id(app.as_ref().map(DesktopAppInfo::as_app_info), &[])
            } else {
                None
            };
            launch_detached(cmd, working_dir.as_deref(), startup_notify_id.as_deref());
        }
    }
    true
}

/// A terminal and the command that runs a program inside it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalEmulator {
    pub name: String,
    pub executable_name: String,
    pub command: String,
}

/// Known terminals and their "run this command" flag.
///
/// Only these terminals, and those whose desktop entry sets `X-TerminalArgExec`,
/// are offered: guessing a flag fails silently, and some (sakura, warp) cannot
/// take the command and its arguments as separate argv items.
pub const EXEC_ARG_BY_EXECUTABLE: &[(&str, &str)] = &[
    ("alacritty", "-e"),
    ("blackbox-terminal", "--"),
    ("cosmic-term", "-e"),
    ("deepin-terminal", "-e"),
    ("foot", "--"),
    ("ghostty", "-e"),
    ("gnome-terminal", "--"),
    ("io.elementary.terminal", "-x"),
    ("kgx", "-e"),
    ("kitty", "--"),
    ("konsole", "-e"),
    ("lxterminal", "-e"),
    ("mate-terminal", "-x"),
    ("ptyxis", "--"),
    ("qterminal", "-e"),
    ("roxterm", "-x"),
    ("st", "-e"),
    ("terminator", "-x"),
    ("tilix", "-e"),
    ("urxvt", "-e"),
    ("wezterm", "--"),
    ("xfce4-terminal", "-x"),
    ("xterm", "-e"),
];

fn exec_arg(app: &DesktopAppInfo, executable_name: &str) -> Option<String> {
    // An empty value is valid and means the terminal takes the command as-is.
    if let Some(exec_arg) = app.get_string("X-TerminalArgExec") {
        return Some(exec_arg);
    }
    EXEC_ARG_BY_EXECUTABLE
        .iter()
        .find(|(name, _)| *name == executable_name)
        .map(|(_, arg)| (*arg).to_string())
}

/// `get_terminal_emulators`: installed terminals, sorted by display name.
pub fn get_terminal_emulators() -> Vec<TerminalEmulator> {
    use indexmap::IndexMap;

    let mut terminals: IndexMap<String, TerminalEmulator> = IndexMap::new();
    let mut executable_names: std::collections::HashSet<String> = std::collections::HashSet::new();
    for app in DesktopAppInfo::get_all() {
        let categories = app.get_categories().unwrap_or_default();
        if !categories
            .split(';')
            .any(|category| category == "TerminalEmulator")
            || app.get_nodisplay()
        {
            continue;
        }
        let Some(exec_line) = get_exec(&app, None) else {
            continue;
        };
        let Some(executable) = app.get_executable() else {
            continue;
        };
        if exec_line.is_empty() || executable.is_empty() {
            continue;
        }
        let executable_name = Path::new(&executable)
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        executable_names.insert(executable_name.clone());
        let Some(exec_arg) = exec_arg(&app, &executable_name) else {
            continue;
        };
        let command = format!("{exec_line} {exec_arg}").trim().to_string();
        terminals
            .entry(command.clone())
            .or_insert(TerminalEmulator {
                name: app.get_display_name(),
                executable_name,
                command,
            });
    }

    for (name, exec_arg) in EXEC_ARG_BY_EXECUTABLE {
        if !executable_names.contains(*name) && library::which(name).is_some() {
            let command = format!("{name} {exec_arg}");
            terminals
                .entry(command.clone())
                .or_insert(TerminalEmulator {
                    name: (*name).to_string(),
                    executable_name: (*name).to_string(),
                    command,
                });
        }
    }

    let mut values: Vec<TerminalEmulator> = terminals.into_values().collect();
    // Python sorts by `name.lower()`; the sort is stable, so ties keep the
    // discovery order.
    values.sort_by_cached_key(|terminal| terminal.name.to_lowercase());
    values
}

/// `AppMode.get_triggers`: every searchable application.
///
/// The Python generator yields lazily; the port collects, because the caller
/// (`UlauncherCore::load_triggers`) needs the whole list to score it anyway.
pub fn get_triggers(settings: &Settings) -> Vec<AppResult> {
    if !settings.enable_application_mode() {
        return Vec::new();
    }

    let own_desktop_id = format!("{}.desktop", crate::paths::application_id());
    let mut triggers = Vec::new();
    for app in DesktopAppInfo::get_all() {
        let executable = app.get_executable();
        if executable.as_deref().unwrap_or_default().is_empty() || app.get_display_name().is_empty()
        {
            continue;
        }
        if !app.get_show_in() && !settings.disable_desktop_filters() {
            continue;
        }
        // `gnome-control-center` is the exception: all of its useful specific
        // settings panels ("Keyboard", "Wi-Fi", "Sound") are NoDisplay entries.
        if app.get_nodisplay() && executable.as_deref() != Some("gnome-control-center") {
            continue;
        }
        // Do not show Ulauncher in its own app list.
        if app.get_id().as_deref() == Some(own_desktop_id.as_str()) {
            continue;
        }
        triggers.push(AppResult::new(&app));
    }
    triggers
}

/// `AppMode.get_home_results`: the most recent apps, most recent first.
pub fn get_home_results(limit: i64, settings: &Settings) -> Vec<AppResult> {
    if !settings.enable_application_mode() {
        return Vec::new();
    }
    let apps: Vec<AppResult> = crate::state::AppRankings::load()
        .get_app_ids()
        .iter()
        .filter_map(|app_id| AppResult::from_id(app_id))
        .collect();
    // `apps[:limit]`: a negative limit drops that many entries from the end.
    let end = if limit >= 0 {
        (limit as usize).min(apps.len())
    } else {
        apps.len().saturating_sub(limit.unsigned_abs() as usize)
    };
    apps.into_iter().take(end).collect()
}

/// `AppMode.handle_query`: the app mode only contributes search triggers, so a
/// directly addressed query renders an empty list.
pub fn handle_query(_query: &crate::internals::Query) -> Vec<Result> {
    Vec::new()
}

/// `AppMode.activate_result`.
///
/// The dispatcher picks the mode from the result it rendered, so the type is
/// already known: Python's `isinstance(result, AppResult)` check happens here,
/// in the caller's choice of this function.
pub fn activate_result(action_id: &str, result: &AppResult) -> Effect {
    activate_app_result(action_id, &result.app_id, &result.result.name)
}

/// `AppMode.activate_result` for a rendered result, which carries only the app id.
pub fn activate_app_result(action_id: &str, app_id: &str, name: &str) -> Effect {
    use crate::internals::{close_window, do_nothing};

    if action_id == "launch" || action_id.starts_with(ACTION_PREFIX) {
        crate::state::AppRankings::load().bump(app_id);
        if action_id == "launch" {
            if !launch_app(app_id, None) {
                log::error!("Could not launch app {app_id}");
            }
        } else {
            let action_name = &action_id[ACTION_PREFIX.len()..];
            if !launch_app(app_id, Some(action_name)) {
                log::error!("Could not run action {action_id} of app {app_id}");
            }
        }
        return close_window();
    }
    log::error!("Unexpected action '{action_id}' for App mode result '{name}'");
    do_nothing()
}

/// `AppMode`: contributes search triggers and home results, and launches apps.
#[derive(Debug, Default, Clone, Copy)]
pub struct AppMode;

impl AppMode {
    pub fn new() -> Self {
        Self
    }
}

impl crate::mode::Trigger for AppResult {
    fn result(&self) -> &Result {
        &self.result
    }

    fn search_score(&self, query_str: &str) -> f64 {
        AppResult::search_score(self, query_str)
    }

    fn class_name(&self) -> &'static str {
        "AppResult"
    }
}

impl crate::mode::Mode for AppMode {
    fn name(&self) -> &'static str {
        "AppMode"
    }

    fn is_app_mode(&self) -> bool {
        true
    }

    fn handle_query(
        &self,
        _query: &crate::internals::Query,
        callback: &crate::mode::EffectCallback,
    ) -> std::result::Result<(), crate::mode::ModeError> {
        // App mode contributes search triggers but does not handle direct
        // query-mode execution.
        callback(crate::internals::render_results(Vec::new()));
        Ok(())
    }

    fn get_triggers(&self) -> Vec<Box<dyn crate::mode::Trigger>> {
        get_triggers(&Settings::load())
            .into_iter()
            .map(|app| Box::new(app) as Box<dyn crate::mode::Trigger>)
            .collect()
    }

    fn get_home_results(&self, limit: i64) -> Vec<Result> {
        get_home_results(limit, &Settings::load())
            .into_iter()
            .map(|app| app.result)
            .collect()
    }

    fn activate_result(
        &self,
        action_id: &str,
        result: &Result,
        _query: &crate::internals::Query,
        callback: &crate::mode::EffectCallback,
    ) {
        let Some(app_id) = result.app_id.clone() else {
            log::error!("Expected AppResult but got a result without an app_id");
            callback(crate::internals::do_nothing());
            return;
        };
        callback(activate_app_result(action_id, &app_id, &result.name));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entries_dir() -> std::path::PathBuf {
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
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
    fn app_result_fields_match_python() {
        let app = AppResult::new(&trueapp());
        assert_eq!(app.result.name, "TrueApp - Full Name");
        assert_eq!(app.result.description, "Your own yes-man");
        assert_eq!(app.result.icon, "dialog-yes");
        assert_eq!(app.app_id, "trueapp.desktop");
        assert_eq!(app.executable, "true");
        assert!(app.result.searchable);
        assert_eq!(
            app.result
                .actions
                .get("launch")
                .map(|action| action.name.as_str()),
            Some("Launch application")
        );
        assert_eq!(app.keywords, Vec::<String>::new());
    }

    #[test]
    fn app_result_serializes_subclass_fields() {
        let app = AppResult::new(&trueapp());
        let json = app.to_json();
        let object = json.as_object().unwrap();
        assert_eq!(
            object.get("app_id"),
            Some(&Json::Str("trueapp.desktop".to_string()))
        );
        assert_eq!(object.get("keywords"), Some(&Json::Array(vec![])));
        assert_eq!(
            object.get("_executable"),
            Some(&Json::Str("true".to_string()))
        );
    }

    #[test]
    fn desktop_app_id_matches_path_stem() {
        assert_eq!(desktop_app_id("termapp.desktop"), "termapp");
        assert_eq!(desktop_app_id("a.b.desktop"), "a.b");
        assert_eq!(desktop_app_id(".hidden.desktop"), ".hidden");
        // `Path(".desktop").stem` is `.desktop` in Python.
        assert_eq!(desktop_app_id(".desktop"), ".desktop");
        // Not a desktop entry suffix: unchanged, no basename applied.
        assert_eq!(desktop_app_id("dir/x.DESKTOP"), "dir/x.DESKTOP");
        assert_eq!(desktop_app_id("foo"), "foo");
    }

    #[test]
    fn field_codes_are_stripped_like_python() {
        let cases = [
            (
                "gnome-disks --restore-disk-image %U",
                "gnome-disks --restore-disk-image",
            ),
            ("foo %f %F %u %U %d %D %n %N %i %c %k %v %m", "foo"),
            ("foo %x", "foo %x"),
            ("foo 100%", "foo 100%"),
            ("  foo %U  ", "foo"),
            ("env GDK_BACKEND=x11 app", "env GDK_BACKEND=x11 app"),
        ];
        for (input, expected) in cases {
            assert_eq!(strip_field_codes(input), expected, "{input:?}");
        }
    }

    #[test]
    fn get_exec_resolves_the_desktop_path() {
        let app = trueapp();
        assert_eq!(get_exec(&app, None).as_deref(), Some("true"));
    }

    #[test]
    fn home_results_skip_missing_entries() {
        assert!(AppResult::from_id("definitely-not-installed.desktop").is_none());
    }
}
