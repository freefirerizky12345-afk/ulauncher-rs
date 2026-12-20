//! Application settings with legacy key migration, mirroring
//! `ulauncher/utils/settings.py`.

use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::OnceLock;

use indexmap::IndexMap;

use crate::data::{ConfError, ConfSpec, JsonConf, JsonConvert};
use crate::json::{self, Json};
use crate::paths;

const LEGACY_TERMINAL_COMMANDS: &[(&str, &str)] = &[
    ("blackbox -c", "blackbox --"),
    ("gnome-terminal -e", "gnome-terminal --"),
    ("mate-terminal -e", "mate-terminal -x"),
    ("ptyxis -x", "ptyxis --"),
    ("terminator -e", "terminator -x"),
    ("xfce4-terminal -e", "xfce4-terminal -x"),
];

fn default_jump_keys() -> String {
    "1234567890abcdefghijklmnopqrstuvwxyz".to_string()
}

fn settings_file() -> PathBuf {
    paths::config().join("settings.json")
}

pub struct SettingsSpec;

impl ConfSpec for SettingsSpec {
    fn defaults() -> IndexMap<String, Json> {
        let mut map = IndexMap::new();
        map.insert(
            "arrow_key_aliases".to_string(),
            Json::Str("hjkl".to_string()),
        );
        map.insert("auto_resume".to_string(), Json::Bool(false));
        map.insert("base_width".to_string(), Json::Int(750));
        map.insert("close_on_focus_out".to_string(), Json::Bool(true));
        map.insert("disable_desktop_filters".to_string(), Json::Bool(false));
        map.insert("display_backend".to_string(), Json::Str("auto".to_string()));
        map.insert("enable_application_mode".to_string(), Json::Bool(true));
        map.insert("grab_mouse_pointer".to_string(), Json::Bool(false));
        map.insert("hotkey_show_app".to_string(), Json::Str(String::new()));
        map.insert("jump_keys".to_string(), Json::Str(default_jump_keys()));
        map.insert("keep_alive".to_string(), Json::Bool(true));
        map.insert("layer_shell".to_string(), Json::Bool(true));
        map.insert("max_recent_apps".to_string(), Json::Int(0));
        map.insert("raise_if_started".to_string(), Json::Bool(false));
        map.insert(
            "render_on_screen".to_string(),
            Json::Str("mouse-pointer-monitor".to_string()),
        );
        map.insert("show_tray_icon".to_string(), Json::Bool(true));
        map.insert("terminal_command".to_string(), Json::Str(String::new()));
        map.insert("theme_name".to_string(), Json::Str("light".to_string()));
        map.insert(
            "tray_icon_name".to_string(),
            Json::Str("ulauncher-indicator-symbolic".to_string()),
        );
        map.insert("window_shadow".to_string(), Json::Int(5));
        map
    }

    fn set_item(
        data: &mut IndexMap<String, Json>,
        key: &str,
        value: Json,
    ) -> Result<(), ConfError> {
        let mut normalized = key.replace('-', "_");
        let mut value = value;
        match normalized.as_str() {
            "show_indicator_icon" => {
                normalized = "show_tray_icon".to_string();
            }
            "daemonless" => {
                normalized = "keep_alive".to_string();
                value = Json::Bool(!crate::data::py_truthy(&value));
            }
            "clear_previous_query" => {
                normalized = "auto_resume".to_string();
                value = Json::Bool(!crate::data::py_truthy(&value));
            }
            "show_recent_apps" => {
                let text = crate::data::py_str(&value);
                let parsed = if text.chars().all(|ch| ch.is_numeric()) && !text.is_empty() {
                    text.parse::<i128>().unwrap_or(0)
                } else {
                    0
                };
                value = Json::Int(parsed);
                normalized = "max_recent_apps".to_string();
            }
            "terminal_command" => {
                let collapsed = crate::data::py_str(&value)
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ");
                if let Some((_, mapped)) = LEGACY_TERMINAL_COMMANDS
                    .iter()
                    .find(|(legacy, _)| *legacy == collapsed)
                {
                    value = Json::Str((*mapped).to_string());
                }
            }
            _ => {}
        }
        data.insert(normalized, value);
        Ok(())
    }

    fn on_load(path: &std::path::Path, _conf: &JsonConf<Self>) {
        drop_legacy_recent_apps(path);
    }
}

type SettingsConf = JsonConf<SettingsSpec>;

/// Cached so it only runs once per session, matching `_drop_legacy_recent_apps`.
pub fn drop_legacy_recent_apps(path: &std::path::Path) {
    static RUN: OnceLock<Mutex<std::collections::HashSet<PathBuf>>> = OnceLock::new();
    let run = RUN.get_or_init(|| Mutex::new(std::collections::HashSet::new()));
    let resolved = json::resolve_path(path);
    {
        let mut seen = run.lock().unwrap();
        if !seen.insert(resolved) {
            return;
        }
    }
    let Ok(mut data) = json::json_load_dict(path) else {
        return;
    };
    if data.contains_key("max_recent_apps")
        && (data.contains_key("show_recent_apps") || data.contains_key("show-recent-apps"))
    {
        data.shift_remove("show_recent_apps");
        data.shift_remove("show-recent-apps");
        json::json_save(&Json::Object(data), path, Some(2), true);
    }
}

/// Wrapper around `JsonConf<SettingsSpec>` with the typed accessors used by the app.
#[derive(Clone, Debug)]
pub struct Settings {
    pub conf: SettingsConf,
}

impl Default for Settings {
    fn default() -> Self {
        Self::new()
    }
}

impl Settings {
    pub fn new() -> Self {
        Self {
            conf: JsonConf::new(),
        }
    }

    pub fn from_pairs(pairs: &[(&str, Json)]) -> Result<Self, ConfError> {
        let conf = JsonConf::new();
        conf.update_pairs(pairs)?;
        Ok(Self { conf })
    }

    pub fn load() -> Self {
        Self {
            conf: SettingsConf::load(settings_file()),
        }
    }

    pub fn load_force() -> Self {
        Self {
            conf: SettingsConf::load_force(settings_file()),
        }
    }

    pub fn from_conf(conf: SettingsConf) -> Self {
        Self { conf }
    }

    pub fn set(&self, key: &str, value: Json) -> Result<(), ConfError> {
        self.conf.set(key, value)
    }

    pub fn get(&self, key: &str) -> Option<Json> {
        self.conf.get(key)
    }

    pub fn save(&self) -> bool {
        self.conf.save()
    }

    pub fn arrow_key_aliases(&self) -> String {
        self.conf.get_str_or("arrow_key_aliases", "hjkl")
    }

    pub fn auto_resume(&self) -> bool {
        self.conf.get_bool_or("auto_resume", false)
    }

    pub fn base_width(&self) -> i64 {
        self.conf.get_i64_or("base_width", 750)
    }

    pub fn close_on_focus_out(&self) -> bool {
        self.conf.get_bool_or("close_on_focus_out", true)
    }

    pub fn disable_desktop_filters(&self) -> bool {
        self.conf.get_bool_or("disable_desktop_filters", false)
    }

    pub fn display_backend(&self) -> String {
        self.conf.get_str_or("display_backend", "auto")
    }

    pub fn enable_application_mode(&self) -> bool {
        self.conf.get_bool_or("enable_application_mode", true)
    }

    pub fn grab_mouse_pointer(&self) -> bool {
        self.conf.get_bool_or("grab_mouse_pointer", false)
    }

    pub fn hotkey_show_app(&self) -> String {
        self.conf.get_str_or("hotkey_show_app", "")
    }

    pub fn jump_keys(&self) -> String {
        self.conf.get_str_or("jump_keys", &default_jump_keys())
    }

    pub fn keep_alive(&self) -> bool {
        self.conf.get_bool_or("keep_alive", true)
    }

    pub fn layer_shell(&self) -> bool {
        self.conf.get_bool_or("layer_shell", true)
    }

    pub fn max_recent_apps(&self) -> i64 {
        self.conf.get_i64_or("max_recent_apps", 0)
    }

    pub fn raise_if_started(&self) -> bool {
        self.conf.get_bool_or("raise_if_started", false)
    }

    pub fn render_on_screen(&self) -> String {
        self.conf
            .get_str_or("render_on_screen", "mouse-pointer-monitor")
    }

    pub fn show_tray_icon(&self) -> bool {
        self.conf.get_bool_or("show_tray_icon", true)
    }

    pub fn terminal_command(&self) -> String {
        self.conf.get_str_or("terminal_command", "")
    }

    pub fn theme_name(&self) -> String {
        self.conf.get_str_or("theme_name", "light")
    }

    pub fn tray_icon_name(&self) -> String {
        self.conf
            .get_str_or("tray_icon_name", "ulauncher-indicator-symbolic")
    }

    pub fn window_shadow(&self) -> i64 {
        self.conf.get_i64_or("window_shadow", 5)
    }

    /// Whether the app should stay alive after its last window closes.
    ///
    /// A `Type=dbus` unit decides this when systemd supervises Ulauncher;
    /// otherwise the `keep_alive` setting does.
    pub fn is_persistent(&self) -> bool {
        let controller = crate::systemd_controller::SystemdController::new("ulauncher");
        match controller.status() {
            crate::data::Fallible::Err(_) => self.keep_alive(),
            crate::data::Fallible::Ok(status) => {
                if status.can_start() {
                    status.is_enabled()
                } else {
                    self.keep_alive()
                }
            }
        }
    }

    /// Convert to a list and filter out duplicates, preserving order.
    pub fn get_jump_keys(&self) -> Vec<String> {
        let mut seen = std::collections::HashSet::new();
        self.jump_keys()
            .chars()
            .filter(|ch| seen.insert(*ch))
            .map(|ch| ch.to_string())
            .collect()
    }

    pub fn update(&self, map: &IndexMap<String, Json>) -> Result<(), ConfError> {
        self.conf.update_map(map)
    }
}

impl JsonConvert for Settings {
    fn from_json(value: Json) -> Result<Self, ConfError> {
        let object = match value {
            Json::Object(map) => map,
            other => {
                return Err(ConfError::Convert(format!(
                    "expected an object, got {}",
                    other.type_name()
                )))
            }
        };
        Ok(Self {
            conf: JsonConf::from_map(&object)?,
        })
    }

    fn to_json(&self) -> Json {
        self.conf.to_json()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults() {
        let settings = Settings::new();
        assert_eq!(settings.theme_name(), "light");
        assert_eq!(settings.max_recent_apps(), 0);
        assert!(settings.keep_alive());
        assert!(settings.enable_application_mode());
        assert_eq!(settings.display_backend(), "auto");
        assert_eq!(settings.jump_keys(), "1234567890abcdefghijklmnopqrstuvwxyz");
    }

    #[test]
    fn dash_to_underscore() {
        let settings = Settings::new();
        settings
            .update(
                &[("theme-name".to_string(), Json::Str("asdf".to_string()))]
                    .into_iter()
                    .collect(),
            )
            .unwrap();
        assert!(!settings.conf.contains_key("theme-name"));
        assert_eq!(settings.theme_name(), "asdf");
    }

    #[test]
    fn legacy_mappings() {
        let settings = Settings::new();
        settings
            .update(
                &[
                    ("show-indicator-icon".to_string(), Json::Bool(false)),
                    ("daemonless".to_string(), Json::Bool(true)),
                    ("clear-previous-query".to_string(), Json::Bool(true)),
                    ("show_recent_apps".to_string(), Json::Str("5".to_string())),
                    (
                        "terminal_command".to_string(),
                        Json::Str("gnome-terminal  -e ".to_string()),
                    ),
                ]
                .into_iter()
                .collect(),
            )
            .unwrap();
        assert_eq!(settings.show_tray_icon(), false);
        assert_eq!(settings.keep_alive(), false);
        assert_eq!(settings.auto_resume(), false);
        assert_eq!(settings.max_recent_apps(), 5);
        assert_eq!(settings.terminal_command(), "gnome-terminal --");
    }

    #[test]
    fn show_recent_apps_non_numeric_becomes_zero() {
        let settings = Settings::new();
        settings
            .set("show_recent_apps", Json::Str("yes".to_string()))
            .unwrap();
        assert_eq!(settings.max_recent_apps(), 0);
    }

    #[test]
    fn jump_keys_filters_duplicates() {
        let settings =
            Settings::from_pairs(&[("jump_keys", Json::Str("aabbcc".to_string()))]).unwrap();
        assert_eq!(settings.get_jump_keys(), vec!["a", "b", "c"]);
    }
}
