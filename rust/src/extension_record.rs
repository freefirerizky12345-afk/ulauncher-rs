//! Installed extension records, mirroring
//! `ulauncher/modes/extensions/extension_record.py`.
//!
//! A record combines the extension's files (`path`), its mutable state
//! (`<state>/ext_state/<id>.json`) and the user preferences
//! (`<config>/ext_preferences/<id>.json`).

use std::path::{Path, PathBuf};

use indexmap::IndexMap;

use crate::data::{ConfError, ConfSpec, DataClassSpec, DataObject, JsonConf};
use crate::extension_manifest::{
    is_http_url, ExtError, ExtensionManifest, ManifestPreference, ManifestTrigger,
};
use crate::json::Json;
use crate::paths;

/// `ExtensionErrorType`.
pub const ERROR_TYPES: &[&str] = &[
    "Terminated",
    "Exited",
    "MissingModule",
    "MissingInternals",
    "Incompatible",
    "Invalid",
    "FailedToStart",
];

/// `ExtensionExitCause`: the error types plus the intentional `Stopped`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitCause {
    Stopped,
    Terminated,
    Exited,
    MissingModule,
    MissingInternals,
    Incompatible,
    Invalid,
    FailedToStart,
}

impl ExitCause {
    pub fn as_str(self) -> &'static str {
        match self {
            ExitCause::Stopped => "Stopped",
            ExitCause::Terminated => "Terminated",
            ExitCause::Exited => "Exited",
            ExitCause::MissingModule => "MissingModule",
            ExitCause::MissingInternals => "MissingInternals",
            ExitCause::Incompatible => "Incompatible",
            ExitCause::Invalid => "Invalid",
            ExitCause::FailedToStart => "FailedToStart",
        }
    }

    /// `cause != "Stopped"`: an intentional stop is not an error.
    pub fn is_error(self) -> bool {
        self != ExitCause::Stopped
    }
}

impl std::fmt::Display for ExitCause {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// `ExtensionErrorData`.
pub struct ErrorDataSpec;

impl DataClassSpec for ErrorDataSpec {
    fn defaults() -> IndexMap<String, Json> {
        let mut map = IndexMap::new();
        map.insert("type".to_string(), Json::Str(String::new()));
        map.insert("message".to_string(), Json::Null);
        map
    }
}

pub type ErrorData = DataObject<ErrorDataSpec>;

/// `ExtensionPreference`: a manifest preference plus the user's value.
pub struct PreferenceSpec;

impl DataClassSpec for PreferenceSpec {
    fn defaults() -> IndexMap<String, Json> {
        let mut map =
            <crate::extension_manifest::ManifestPreferenceSpec as DataClassSpec>::defaults();
        map.insert("value".to_string(), Json::Null);
        map
    }
}

pub type Preference = DataObject<PreferenceSpec>;

/// `ExtensionRecordTrigger`: a manifest trigger plus the user's keyword.
pub struct RecordTriggerSpec;

impl DataClassSpec for RecordTriggerSpec {
    fn defaults() -> IndexMap<String, Json> {
        let mut map = IndexMap::new();
        map.insert("name".to_string(), Json::Str(String::new()));
        map.insert("description".to_string(), Json::Str(String::new()));
        map.insert("default_keyword".to_string(), Json::Str(String::new()));
        map.insert("icon".to_string(), Json::Str(String::new()));
        map.insert("keyword".to_string(), Json::Str(String::new()));
        map
    }
}

pub type RecordTrigger = DataObject<RecordTriggerSpec>;

/// `ExtensionState`.
pub struct ExtensionStateSpec;

const STATE_RESERVED: &[&str] = &["accepts_key", "clear", "get", "load", "save", "update"];

impl DataClassSpec for ExtensionStateSpec {
    fn defaults() -> IndexMap<String, Json> {
        let mut map = IndexMap::new();
        map.insert("id".to_string(), Json::Str(String::new()));
        map.insert("url".to_string(), Json::Str(String::new()));
        map.insert("browser_url".to_string(), Json::Str(String::new()));
        map.insert("updated_at".to_string(), Json::Str(String::new()));
        map.insert("commit_hash".to_string(), Json::Str(String::new()));
        map.insert("commit_time".to_string(), Json::Str(String::new()));
        map.insert("is_enabled".to_string(), Json::Bool(true));
        map.insert("error".to_string(), Json::Null);
        map
    }

    fn accepts_key(key: &str) -> bool {
        !key.starts_with("__") && !STATE_RESERVED.contains(&key)
    }

    fn set_item(
        data: &mut IndexMap<String, Json>,
        key: &str,
        value: Json,
    ) -> Result<(), ConfError> {
        let mut key = key.to_string();
        let mut value = value;
        match key.as_str() {
            "last_commit" => key = "commit_hash".to_string(),
            "last_commit_time" => key = "commit_time".to_string(),
            "error" => {
                // A dict without a type is "no error"; anything else becomes the
                // error object so `error.type` stays reachable.
                value = match &value {
                    Json::Object(map) => match map.get("type") {
                        Some(type_value) if crate::data::py_truthy(type_value) => {
                            ErrorData::from_map(map.clone())?.to_json()
                        }
                        _ => Json::Null,
                    },
                    _ => value,
                };
            }
            // Legacy error keys are dropped.
            "error_type" | "error_message" => return Ok(()),
            _ => {}
        }
        if !<ExtensionStateSpec as DataClassSpec>::accepts_key(&key) {
            return Err(ConfError::Key(key));
        }
        data.insert(key, value);
        Ok(())
    }
}

impl ConfSpec for ExtensionStateSpec {
    fn defaults() -> IndexMap<String, Json> {
        <ExtensionStateSpec as DataClassSpec>::defaults()
    }

    fn accepts_key(key: &str) -> bool {
        <ExtensionStateSpec as DataClassSpec>::accepts_key(key)
    }

    fn set_item(
        data: &mut IndexMap<String, Json>,
        key: &str,
        value: Json,
    ) -> Result<(), ConfError> {
        <ExtensionStateSpec as DataClassSpec>::set_item(data, key, value)
    }
}

pub type ExtensionState = JsonConf<ExtensionStateSpec>;

/// `_http_url(url)`: the url when it is a usable http(s) one, else empty.
fn http_url(url: Option<&str>) -> Option<String> {
    let url = url?;
    if is_http_url(&Json::Str(url.to_string())) {
        Some(url.to_string())
    } else {
        None
    }
}

/// The directories a record resolves against.
///
/// Python reads them from the global `paths` module, which tests monkeypatch.
/// Carrying them on the record keeps the registry's injected roots in effect
/// (and keeps tests out of the user's real state dir).
#[derive(Clone)]
pub struct RecordDirs {
    pub user_extensions: PathBuf,
    pub extensions_state: PathBuf,
    pub extensions_config: PathBuf,
}

impl Default for RecordDirs {
    fn default() -> Self {
        Self {
            user_extensions: paths::paths().user_extensions.clone(),
            extensions_state: paths::paths().extensions_state.clone(),
            extensions_config: paths::paths().extensions_config.clone(),
        }
    }
}

impl RecordDirs {
    /// Every directory a record resolves against, rooted at `root`.
    pub fn rooted_at(root: impl AsRef<Path>) -> Self {
        let root = root.as_ref();
        Self {
            user_extensions: root.join("extensions"),
            extensions_state: root.join("state"),
            extensions_config: root.join("preferences"),
        }
    }
}

/// `ExtensionRecord`.
#[derive(Clone)]
pub struct ExtensionRecord {
    pub id: String,
    pub path: PathBuf,
    state: ExtensionState,
    state_path: PathBuf,
    is_preview: bool,
    with_debugger: bool,
    dirs: RecordDirs,
}

impl ExtensionRecord {
    /// `ExtensionRecord(ext_id, path)`.
    pub fn new(ext_id: &str, path: impl AsRef<Path>) -> Self {
        Self::with_dirs(ext_id, path, RecordDirs::default(), false, false)
    }

    /// `ExtensionRecord(ext_id, path)` against specific directories.
    pub fn with_dirs(
        ext_id: &str,
        path: impl AsRef<Path>,
        dirs: RecordDirs,
        is_preview: bool,
        with_debugger: bool,
    ) -> Self {
        let path = path.as_ref();
        let state_path = dirs.extensions_state.join(format!("{ext_id}.json"));
        let state = ExtensionState::load(&state_path);
        let record = Self {
            id: ext_id.to_string(),
            path: path.to_path_buf(),
            state,
            state_path,
            is_preview,
            with_debugger,
            dirs,
        };
        record.seed_default_state();
        record
    }

    /// `PreviewExtensionRecord(ext_id, path, with_debugger)`.
    pub fn preview(ext_id: &str, path: impl AsRef<Path>, with_debugger: bool) -> Self {
        Self::with_dirs(ext_id, path, RecordDirs::default(), true, with_debugger)
    }

    /// `PreviewExtensionRecord` against specific directories.
    pub fn preview_with_dirs(
        ext_id: &str,
        path: impl AsRef<Path>,
        dirs: RecordDirs,
        with_debugger: bool,
    ) -> Self {
        Self::with_dirs(ext_id, path, dirs, true, with_debugger)
    }

    pub fn dirs(&self) -> &RecordDirs {
        &self.dirs
    }

    pub fn is_preview(&self) -> bool {
        self.is_preview
    }

    pub fn with_debugger(&self) -> bool {
        self.with_debugger
    }

    pub fn state(&self) -> &ExtensionState {
        &self.state
    }

    pub fn state_path(&self) -> &Path {
        &self.state_path
    }

    /// Seed a brand-new extension's state from its bundled
    /// `.default-state.json`. No-op once seeded, or while the files are absent.
    fn seed_default_state(&self) {
        if self.state.get_str_or("id", "") != "" || !self.path.exists() {
            return;
        }
        let defaults =
            crate::json::json_load_dict(self.path.join(".default-state.json")).unwrap_or_default();
        let mut accepted = IndexMap::new();
        let mut ignored: Vec<String> = Vec::new();
        for (key, value) in defaults {
            if ExtensionState::accepts_key(&key) {
                accepted.insert(key, value);
            } else {
                ignored.push(key);
            }
        }
        if !ignored.is_empty() {
            ignored.sort();
            log::warn!(
                "Ignoring invalid default state {:?} of extension {}",
                ignored,
                self.id
            );
        }
        let _ = self.state.set_str("id", &self.id);
        let _ = self.state.update_map(&accepted);
    }

    /// A preview must not surface the installed extension's persisted error.
    pub fn get_error(&self) -> Option<ErrorData> {
        if self.is_preview {
            return None;
        }
        match self.state.get("error") {
            Some(Json::Object(map)) => ErrorData::from_map(map).ok(),
            _ => None,
        }
    }

    pub fn has_error(&self) -> bool {
        self.get_error().is_some()
    }

    /// `manifest`: raises when the file cannot be parsed.
    pub fn manifest(&self) -> Result<ExtensionManifest, ExtError> {
        ExtensionManifest::load(&self.path, false)
    }

    /// `display_manifest`: a placeholder instead of an error, so a broken
    /// extension still renders.
    pub fn display_manifest(&self) -> ExtensionManifest {
        match self.manifest() {
            Ok(manifest) => manifest,
            Err(_) => {
                let manifest = ExtensionManifest::new();
                let _ = manifest.set("name", Json::Str(self.id.clone()));
                manifest
            }
        }
    }

    pub fn website_url(&self) -> String {
        http_url(Some(
            &self.display_manifest().urls().get_str_or("website", ""),
        ))
        .or_else(|| http_url(Some(&self.state.get_str_or("browser_url", ""))))
        .unwrap_or_default()
    }

    pub fn issues_url(&self) -> String {
        http_url(Some(
            &self.display_manifest().urls().get_str_or("issues", ""),
        ))
        .unwrap_or_default()
    }

    /// Resolved per update instead of persisted, so the manifest stays the only
    /// place it lives.
    pub fn update_url(&self) -> String {
        http_url(Some(
            &self.display_manifest().urls().get_str_or("remote", ""),
        ))
        .unwrap_or_else(|| self.state.get_str_or("url", ""))
    }

    /// Pick up state another process wrote.
    pub fn reload_state(&self) {
        if self.state_path.is_file() {
            if let Ok(reloaded) = ExtensionState::try_load(&self.state_path, true) {
                // `load_force` repopulates the cached instance in place, and that
                // instance is usually this record's own `state`, so the snapshot
                // has to be taken before `clear()` and not read again after it.
                let snapshot = reloaded.snapshot();
                self.state.clear();
                let _ = self.state.update_map(&snapshot);
            }
        } else {
            // No file means no state, not "unchanged", so a stale `is_enabled`
            // or `error` cannot linger.
            self.state.clear();
        }
        self.seed_default_state();
    }

    pub fn is_enabled(&self) -> bool {
        self.is_preview || (self.state.get_bool_or("is_enabled", true) && !self.has_error())
    }

    pub fn is_manageable(&self) -> bool {
        if self.is_preview {
            return false;
        }
        crate::extension_finder::is_manageable_in(&self.path, &self.dirs.user_extensions)
    }

    /// The user preferences file for this extension.
    pub fn preferences_path(&self) -> PathBuf {
        self.dirs
            .extensions_config
            .join(format!("{}.json", self.id))
    }

    /// `preferences`: every manifest preference with the user's value.
    pub fn preferences(&self) -> IndexMap<String, Preference> {
        let prefs_json = load_preferences(&self.dirs, &self.id);
        let stored = prefs_json
            .get("preferences")
            .and_then(|value| value.as_object().cloned())
            .unwrap_or_default();
        let mut preferences = IndexMap::new();
        for (pref_id, manifest_pref) in self.display_manifest().preferences() {
            let mut pref = Preference::from_map(manifest_pref.data.clone()).unwrap_or_default();
            let value = stored
                .get(&pref_id)
                .cloned()
                .unwrap_or_else(|| manifest_pref.get_or("default_value", Json::Null));
            let _ = pref.set("value", value);
            preferences.insert(pref_id, pref);
        }
        preferences
    }

    /// `triggers`: every manifest trigger with the user's keyword.
    pub fn triggers(&self) -> IndexMap<String, RecordTrigger> {
        let prefs_json = load_preferences(&self.dirs, &self.id);
        let stored = prefs_json
            .get("triggers")
            .and_then(|value| value.as_object().cloned())
            .unwrap_or_default();
        let mut triggers = IndexMap::new();
        for (trigger_id, manifest_trigger) in self.display_manifest().triggers() {
            let mut trigger =
                RecordTrigger::from_map(manifest_trigger.data.clone()).unwrap_or_default();
            let keyword = stored
                .get(&trigger_id)
                .and_then(|value| value.as_object())
                .and_then(|value| value.get("keyword"))
                .and_then(Json::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| trigger.get_str_or("default_keyword", ""));
            let _ = trigger.set_str("keyword", keyword);
            triggers.insert(trigger_id, trigger);
        }
        triggers
    }

    /// Write the preferences to disk.
    pub fn persist_preferences(&self, data: Json) -> bool {
        let prefs_json = load_preferences(&self.dirs, &self.id);
        match data {
            Json::Object(map) => {
                prefs_json.update_map(&map).is_ok() && prefs_json.save_with_sort(false)
            }
            // `JsonConf.save(data)` calls `dict.update(data)`, which raises for a
            // non-mapping.
            _ => false,
        }
    }

    /// `get_icon_value(icon)`: a bundled icon becomes an absolute path.
    pub fn get_icon_value(&self, icon: Option<&str>) -> String {
        let icon_value = icon
            .filter(|icon| !icon.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| self.display_manifest().icon());
        let expanded = self.path.join(&icon_value);
        if expanded.is_file() {
            return expanded.to_string_lossy().into_owned();
        }
        icon_value
    }

    /// Delete the extension's files and state. Returns whether they were removed.
    pub fn remove(&self) -> bool {
        if !self.is_manageable() {
            log::warn!(
                "Extension {} is not manageable. Cannot remove it automatically. Please remove it manually from the extensions directory: {}",
                self.id,
                self.path.display()
            );
            return false;
        }
        crate::fs::rmtree_ignore_errors(&self.path);
        log::info!("Extension {} uninstalled successfully", self.id);

        if self.state_path.is_file() {
            let _ = std::fs::remove_file(&self.state_path);
        }
        // The cache keeps the state instance alive, so clearing it ensures the
        // old data will not resurface.
        self.state.clear();
        crate::install_source::clear_repo_cache(&self.id);
        true
    }

    /// Refresh the manifest cache and state after an install or update swapped
    /// in new files.
    pub fn save_installed_state(
        &self,
        commit_hash: &str,
        commit_timestamp: f64,
        extra_state: &[(&str, Json)],
    ) {
        // Bust the path cache so the swapped-in files win.
        let _ = ExtensionManifest::load(&self.path, true);
        self.seed_default_state();
        let mut pairs: Vec<(&str, Json)> = extra_state.to_vec();
        pairs.push(("commit_hash", Json::Str(commit_hash.to_string())));
        pairs.push((
            "commit_time",
            Json::Str(isoformat_utc(Some(commit_timestamp)).unwrap_or_default()),
        ));
        pairs.push((
            "updated_at",
            Json::Str(isoformat_utc(None).unwrap_or_default()),
        ));
        pairs.push(("error", Json::Null));
        // `**extra_state, commit_hash=...` puts the explicit keywords after the
        // extra ones, so they win on a collision.
        let _ = self.state.update_pairs(&pairs);
        self.state.save();
    }
}

/// `datetime.fromtimestamp(ts, timezone.utc).isoformat()`, or "now" for `None`.
///
/// Python omits the fraction when it is zero and keeps six digits otherwise.
fn isoformat_utc(timestamp: Option<f64>) -> Option<String> {
    let timestamp = timestamp.unwrap_or_else(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_secs_f64())
            .unwrap_or(0.0)
    });
    if !timestamp.is_finite() {
        return None;
    }
    let seconds = timestamp.trunc();
    let nanos = ((timestamp - seconds) * 1e9).round() as i64;
    let utc = glib::DateTime::from_unix_utc(seconds as i64).ok()?;
    let base = utc.format("%Y-%m-%dT%H:%M:%S").ok()?.to_string();
    let suffix = if nanos == 0 {
        String::new()
    } else {
        let micros = (nanos / 1000).abs();
        if micros == 0 {
            String::new()
        } else {
            let text = format!("{micros:06}");
            format!(".{}", text.trim_end_matches('0'))
        }
    };
    Some(format!("{base}{suffix}+00:00"))
}

/// The preferences file is a plain `JsonConf` in Python, without the manifest's
/// `__setitem__` conversions, so nested data is stored verbatim.
pub struct PreferencesSpec;

impl ConfSpec for PreferencesSpec {}

type PreferencesConf = JsonConf<PreferencesSpec>;

/// `_load_preferences(ext_id)`.
fn load_preferences(dirs: &RecordDirs, ext_id: &str) -> PreferencesConf {
    PreferencesConf::load(dirs.extensions_config.join(format!("{ext_id}.json")))
}

/// Convenience: a manifest preference's value type, for callers building UI.
pub fn preference_value(pref: &Preference) -> Json {
    pref.get_or("value", Json::Null)
}

/// Convenience: a trigger's keyword after the user's overrides.
pub fn trigger_keyword(trigger: &RecordTrigger) -> String {
    trigger.get_str_or("keyword", "")
}

/// Keeps the manifest types used by the record in one place for callers.
pub type ManifestPreferenceValue = ManifestPreference;
pub type ManifestTriggerValue = ManifestTrigger;

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("ulauncher-rs-record-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_extension(root: &Path, ext_id: &str) -> PathBuf {
        let path = root.join(ext_id);
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(
            path.join("manifest.json"),
            r#"{
                "api_version": "3",
                "authors": "Tester",
                "name": "Test Extension",
                "icon": "images/icon.png",
                "triggers": {"t": {"name": "Trigger", "default_keyword": "tk"}},
                "preferences": {"p": {"name": "Pref", "type": "text", "default_value": "abc"}}
            }"#,
        )
        .unwrap();
        std::fs::write(path.join("main.py"), "").unwrap();
        path
    }

    /// A record whose state and preferences resolve inside the test's temp dir.
    ///
    /// `ExtensionRecord::new` resolves against the user's real Ulauncher
    /// directories, so persisting preferences through it would write into
    /// `~/.config/ulauncher/ext_preferences` (and read the user's own state).
    fn record_in(root: &Path, ext_id: &str, path: &Path) -> ExtensionRecord {
        ExtensionRecord::with_dirs(ext_id, path, RecordDirs::rooted_at(root), false, false)
    }

    #[test]
    fn seeds_state_from_default_state_file() {
        let root = temp_dir("seed");
        let ext_path = write_extension(&root, "com.example.seed");
        std::fs::write(
            ext_path.join(".default-state.json"),
            r#"{"url": "https://example.com/ext", "save": 5}"#,
        )
        .unwrap();

        let record = record_in(&root, "com.example.seed", &ext_path);
        assert_eq!(
            record.state.get_str_or("id", ""),
            "com.example.seed".to_string()
        );
        assert_eq!(
            record.state.get_str_or("url", ""),
            "https://example.com/ext"
        );
        // The default state file ships with the extension, so a key that the
        // state refuses is only warned about.
        assert!(record.state.get("save").is_none());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn state_conversion_matches_python() {
        let state = ExtensionState::new();
        state
            .set("last_commit", Json::Str("abc".to_string()))
            .unwrap();
        state
            .set("last_commit_time", Json::Str("today".to_string()))
            .unwrap();
        state
            .set("error_type", Json::Str("Exited".to_string()))
            .unwrap();
        state
            .set("error_message", Json::Str("boom".to_string()))
            .unwrap();
        state
            .set(
                "error",
                Json::Object(
                    [
                        ("type".to_string(), Json::Str("MissingModule".to_string())),
                        ("message".to_string(), Json::Str("no module".to_string())),
                    ]
                    .into_iter()
                    .collect(),
                ),
            )
            .unwrap();

        assert_eq!(state.get_str_or("commit_hash", ""), "abc");
        assert_eq!(state.get_str_or("commit_time", ""), "today");
        assert!(state.get("last_commit").is_none());
        assert!(state.get("error_type").is_none());
        assert!(state.get("error_message").is_none());
        let error = state.get("error").unwrap();
        assert_eq!(
            error.get("type").and_then(Json::as_str),
            Some("MissingModule")
        );
        // A dict without a type means "no error".
        state.set("error", Json::Object(IndexMap::new())).unwrap();
        assert_eq!(state.get("error"), Some(Json::Null));
    }

    #[test]
    fn reports_manifest_details_and_user_overrides() {
        let root = temp_dir("prefs");
        let ext_path = write_extension(&root, "com.example.prefs");
        let record = record_in(&root, "com.example.prefs", &ext_path);
        let prefs_path = record.preferences_path();

        assert_eq!(record.display_manifest().name(), "Test Extension");
        let preferences = record.preferences();
        assert_eq!(
            preference_value(&preferences["p"]),
            Json::Str("abc".to_string())
        );
        let triggers = record.triggers();
        assert_eq!(trigger_keyword(&triggers["t"]), "tk");

        // The user's keyword and preference win over the manifest defaults.
        std::fs::create_dir_all(prefs_path.parent().unwrap()).unwrap();
        assert!(record.persist_preferences(Json::Object(
            [
                (
                    "triggers".to_string(),
                    Json::Object(
                        [(
                            "t".to_string(),
                            Json::Object(
                                [("keyword".to_string(), Json::Str("mine".to_string()))]
                                    .into_iter()
                                    .collect(),
                            ),
                        )]
                        .into_iter()
                        .collect(),
                    ),
                ),
                (
                    "preferences".to_string(),
                    Json::Object(
                        [("p".to_string(), Json::Str("xyz".to_string()))]
                            .into_iter()
                            .collect(),
                    ),
                ),
            ]
            .into_iter()
            .collect(),
        )));
        let record = record_in(&root, "com.example.prefs", &ext_path);
        assert_eq!(
            preference_value(&record.preferences()["p"]),
            Json::Str("xyz".to_string())
        );
        assert_eq!(trigger_keyword(&record.triggers()["t"]), "mine");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn placeholder_manifest_keeps_a_broken_extension_renderable() {
        let root = temp_dir("broken");
        let ext_path = root.join("com.example.broken");
        std::fs::create_dir_all(&ext_path).unwrap();
        std::fs::write(
            ext_path.join("manifest.json"),
            r#"{"triggers": {"t": [1, 2]}}"#,
        )
        .unwrap();
        let record = record_in(&root, "com.example.broken", &ext_path);
        assert!(record.manifest().is_err());
        assert_eq!(record.display_manifest().name(), "com.example.broken");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn urls_fall_back_to_the_installed_state() {
        let root = temp_dir("urls");
        let ext_path = write_extension(&root, "com.example.urls");
        let record = record_in(&root, "com.example.urls", &ext_path);
        assert_eq!(record.website_url(), "");
        assert_eq!(record.issues_url(), "");
        assert_eq!(record.update_url(), "");

        record
            .state
            .set_str("browser_url", "https://example.com/browser")
            .unwrap();
        record
            .state
            .set_str("url", "https://example.com/installed")
            .unwrap();
        assert_eq!(record.website_url(), "https://example.com/browser");
        assert_eq!(record.update_url(), "https://example.com/installed");
        // The installed url is not scheme-checked; only the manifest is.
        record.state.set_str("url", "javascript:alert(1)").unwrap();
        assert_eq!(record.update_url(), "javascript:alert(1)");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn errors_disable_the_extension_unless_it_is_a_preview() {
        let root = temp_dir("errors");
        let ext_path = write_extension(&root, "com.example.errors");
        let record = record_in(&root, "com.example.errors", &ext_path);
        assert!(record.is_enabled());
        record.state.set_bool("is_enabled", false).unwrap();
        assert!(!record.is_enabled());
        record.state.set_bool("is_enabled", true).unwrap();

        record
            .state
            .set(
                "error",
                Json::Object(
                    [
                        ("type".to_string(), Json::Str("Exited".to_string())),
                        ("message".to_string(), Json::Null),
                    ]
                    .into_iter()
                    .collect(),
                ),
            )
            .unwrap();
        assert!(record.has_error());
        assert!(!record.is_enabled());

        let preview = ExtensionRecord::preview_with_dirs(
            "com.example.errors",
            &ext_path,
            RecordDirs::rooted_at(&root),
            false,
        );
        assert!(preview.is_preview());
        assert!(preview.get_error().is_none());
        assert!(preview.is_enabled());
        // A preview is never manageable, so its dev checkout cannot be removed.
        assert!(!preview.is_manageable());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn bundled_icons_become_paths() {
        let root = temp_dir("icon");
        let ext_path = write_extension(&root, "com.example.icon");
        std::fs::create_dir_all(ext_path.join("images")).unwrap();
        std::fs::write(ext_path.join("images/icon.png"), b"").unwrap();
        let record = record_in(&root, "com.example.icon", &ext_path);
        assert_eq!(
            record.get_icon_value(None),
            ext_path.join("images/icon.png").to_string_lossy()
        );
        // A theme icon name is passed through.
        assert_eq!(record.get_icon_value(Some("system-run")), "system-run");
        let _ = std::fs::remove_dir_all(&root);
    }
}
