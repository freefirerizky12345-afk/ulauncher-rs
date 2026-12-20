//! Migration of v5 and pre-release v6 data, mirroring `ulauncher/utils/migrate.py`.
//!
//! v5 stored some state in pickle files (`.db`). Those are loaded by the same
//! Python interpreter the extensions run on, which keeps the unpickling
//! faithful - v5's query history even needs the `ulauncher.search.Query` module
//! hack to load. An interpreter that is missing or fails only costs the
//! migration of those files.

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::data::{py_truthy, JsonConf};
use crate::json::{self, Json};
use crate::paths;

/// v5's cache directory, which could not use `$XDG_CACHE_HOME` (see issue #40).
pub fn legacy_cache_path() -> PathBuf {
    std::env::var_os("XDG_CACHE_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| paths::home().join(".cache"))
        .join("ulauncher_cache")
}

/// What `_load_legacy` hands back: the data plus Python's `type(data).__name__`,
/// which the caller needs for its "expected an object" warning.
struct LegacyData {
    data: Json,
    type_name: String,
}

/// Python's `type(value).__name__` for a JSON value.
fn type_name(value: &Json) -> &'static str {
    match value {
        Json::Null => "NoneType",
        Json::Bool(_) => "bool",
        Json::Int(_) => "int",
        Json::Float(_) => "float",
        Json::Str(_) => "str",
        Json::Array(_) => "list",
        Json::Object(_) => "dict",
    }
}

/// `_load_legacy`.
fn load_legacy(path: &Path) -> Option<LegacyData> {
    match path.extension().and_then(|extension| extension.to_str()) {
        Some("db") => load_pickle(path),
        Some("json") => load_json(path),
        _ => None,
    }
}

fn load_json(path: &Path) -> Option<LegacyData> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) => {
            log::warn!("Could not migrate file \"{}\": {error}", path.display());
            return None;
        }
    };
    match json::parse_py(&text) {
        Ok(data) => Some(LegacyData {
            type_name: type_name(&data).to_string(),
            data,
        }),
        Err(error) => {
            log::warn!("Could not migrate file \"{}\": {error}", path.display());
            None
        }
    }
}

/// Unpickles `sys.argv[1]` and prints it as JSON.
///
/// This mirrors `_load_legacy` down to the module hack v5's query history needs:
/// those pickles reference the `ulauncher.search.Query` type, which is replaced
/// by `str` for the load and removed again afterwards. Load failures and data
/// JSON cannot represent both come back as an `error` field.
const PICKLE_LOADER: &str = r#"
import json
import pickle
import sys
import types

path = sys.argv[1]
# Unpickling imports the module chain, so register the parent packages too when
# this standalone interpreter has not imported Ulauncher itself.
for name in ("ulauncher", "ulauncher.search"):
    package = types.ModuleType(name)
    package.__path__ = []
    sys.modules[name] = package
mock_query = types.ModuleType("Query")
mock_query.Query = str
sys.modules["ulauncher.search.Query"] = mock_query
try:
    with open(path, "rb") as file:
        data = pickle.load(file)
    error = None
except Exception as exception:
    data = None
    error = f"{type(exception).__name__}: {exception}"
finally:
    del sys.modules["ulauncher.search.Query"]

if error is not None:
    payload = json.dumps({"error": error})
else:
    type_name = type(data).__name__
    try:
        payload = json.dumps({"data": data, "type": type_name})
    except (TypeError, ValueError) as exception:
        payload = json.dumps({"error": f"{type(exception).__name__}: {exception}", "type": type_name})
sys.stdout.write(payload)
"#;

/// `_load_legacy` for `.db` files.
fn load_pickle(path: &Path) -> Option<LegacyData> {
    let output = Command::new(paths::python_executable())
        .arg("-c")
        .arg(PICKLE_LOADER)
        .arg(path)
        .output();
    let output = match output {
        Ok(output) => output,
        Err(error) => {
            log::warn!("Could not migrate file \"{}\": {error}", path.display());
            return None;
        }
    };

    let stdout = String::from_utf8_lossy(&output.stdout);
    let envelope = match json::parse_py(stdout.trim()) {
        Ok(envelope) => envelope,
        Err(error) => {
            let stderr = String::from_utf8_lossy(&output.stderr);
            log::warn!(
                "Could not migrate file \"{}\": {error} ({})",
                path.display(),
                stderr.trim()
            );
            return None;
        }
    };

    if let Some(Json::Str(message)) = envelope.get("error") {
        log::warn!("Could not migrate file \"{}\": {message}", path.display());
        return None;
    }

    let data = envelope.get("data")?.clone();
    let type_name = envelope
        .get("type")
        .and_then(Json::as_str)
        .unwrap_or_else(|| type_name(&data))
        .to_string();
    Some(LegacyData { data, type_name })
}

/// `_migrate_file`: copy `from` to `to`, applying `transform` first.
fn migrate_file(from: &Path, to: &Path, transform: Option<&dyn Fn(Json) -> Json>, overwrite: bool) {
    if !from.is_file() || (!overwrite && to.exists()) {
        return;
    }
    let Some(LegacyData { data, type_name }) = load_legacy(from) else {
        return;
    };
    // `if data:` - empty data is not worth migrating.
    if !py_truthy(&data) {
        return;
    }
    // All v5 config files store dicts.
    if data.as_object().is_none() {
        log::warn!(
            "Skipping migration of \"{}\": expected an object, got {type_name}",
            from.display()
        );
        return;
    }
    let data = match transform {
        Some(transform) => transform(data),
        None => data,
    };
    log::info!("Migrating {} to {}", from.display(), to.display());
    if !json::json_save(&data, to, Some(2), false) {
        log::warn!("Could not migrate file \"{}\"", from.display());
    }
}

/// `_migrate_app_state`: v5 keyed entries by path, v6 by app id.
fn migrate_app_state(old_format: Json) -> Json {
    let Some(entries) = old_format.as_object() else {
        return old_format;
    };
    let mut new_format = indexmap::IndexMap::new();
    for (app_path, starts) in entries {
        let name = Path::new(app_path)
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| app_path.clone());
        new_format.insert(name, starts.clone());
    }
    Json::Object(new_format)
}

/// `_normalize_app_rankings`: integer launch counts become the decay scale,
/// keeping their relative order.
fn normalize_app_rankings(old_data: Json) -> Json {
    let Some(entries) = old_data.as_object() else {
        return old_data;
    };
    let decay_rate = 9.0;
    let mut new_data = indexmap::IndexMap::new();
    for (app_id, count) in entries {
        let Some(count) = count.as_i64() else {
            continue;
        };
        if count > 0 {
            new_data.insert(
                app_id.clone(),
                Json::Float(count as f64 / (decay_rate + 1.0)),
            );
        }
    }
    Json::Object(new_data)
}

/// `_migrate_user_prefs`: one flat preferences map becomes `{preferences, triggers}`.
fn migrate_user_prefs(ext_id: &str, user_prefs: Json) -> Json {
    let mut preferences = indexmap::IndexMap::new();
    let mut triggers = indexmap::IndexMap::new();
    let Some(entries) = user_prefs.as_object() else {
        return user_prefs;
    };
    // Already migrated.
    let mut keys: Vec<&str> = entries.keys().map(String::as_str).collect();
    keys.sort_unstable();
    if keys == ["preferences", "triggers"] {
        return user_prefs;
    }

    let manifest = crate::extension_finder::locate(ext_id)
        .and_then(|path| crate::extension_manifest::ExtensionManifest::load(&path, false).ok());
    let manifest_triggers = manifest.as_ref().map(|manifest| manifest.triggers());
    for (key, value) in entries {
        let is_trigger = manifest_triggers
            .as_ref()
            .is_some_and(|triggers| triggers.contains_key(key));
        if is_trigger {
            let mut trigger = indexmap::IndexMap::new();
            trigger.insert("keyword".to_string(), value.clone());
            triggers.insert(key.clone(), Json::Object(trigger));
        } else {
            preferences.insert(key.clone(), value.clone());
        }
    }
    let mut result = indexmap::IndexMap::new();
    result.insert("preferences".to_string(), Json::Object(preferences));
    result.insert("triggers".to_string(), Json::Object(triggers));
    Json::Object(result)
}

/// `v5_to_v6`: migrate pre-release v6 config files in place.
pub fn v5_to_v6() {
    migrate_config_files();
    migrate_extension_preferences();
    migrate_app_statistics();
    migrate_query_history();
    migrate_autostart();
}

fn migrate_config_files() {
    let config = paths::paths().config.clone();
    let extension_db = json::json_load_dict(config.join("extensions.json")).unwrap_or_default();
    for (_, legacy_state) in extension_db {
        let Some(legacy) = legacy_state.as_object() else {
            continue;
        };
        let Some(Json::Str(ext_id)) = legacy.get("id") else {
            continue;
        };
        let state_path = paths::paths()
            .extensions_state
            .join(format!("{ext_id}.json"));
        let state = JsonConf::<crate::extension_record::ExtensionStateSpec>::load(&state_path);
        if !state.get_str_or("id", "").is_empty() {
            continue;
        }
        let _ = state.update_map(legacy);
        state.save();
    }
}

fn migrate_extension_preferences() {
    let ext_prefs = paths::paths().extensions_config.clone();
    for file in files_with_extension(&ext_prefs, "json") {
        let Ok(data) = json::json_load_dict(&file) else {
            log::warn!(
                "Skipping migration for extension preference {} (extension not installed)",
                file.display()
            );
            continue;
        };
        let mut keys: Vec<&str> = data.keys().map(String::as_str).collect();
        keys.sort_unstable();
        if keys == ["preferences", "triggers"] {
            continue;
        }
        let ext_id = file
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_default();
        migrate_file(
            &file,
            &file,
            Some(&|data| migrate_user_prefs(&ext_id, data)),
            true,
        );
    }
    // A `.db` beside a `.json` never wins: the JSON is newer.
    for file in files_with_extension(&ext_prefs, "db") {
        let ext_id = file
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_default();
        migrate_file(
            &file,
            &file.with_extension("json"),
            Some(&|data| migrate_user_prefs(&ext_id, data)),
            false,
        );
    }
}

fn migrate_app_statistics() {
    let all = paths::paths();
    let old = all.data.join("app_stat_v2.db");
    let starts = all.state.join("app_starts.json");
    let rankings = all.state.join("app_rankings.json");
    migrate_file(&old, &starts, Some(&migrate_app_state), false);
    migrate_file(&starts, &rankings, Some(&normalize_app_rankings), false);
}

fn migrate_query_history() {
    let all = paths::paths();
    migrate_file(
        &all.data.join("query_history.db"),
        &all.state.join("query_history.json"),
        None,
        false,
    );
}

fn migrate_autostart() {
    if !paths::is_first_v6_run() {
        return;
    }
    let autostart_file = match paths::paths().config.parent() {
        Some(parent) => parent.join("autostart").join("ulauncher.desktop"),
        None => return,
    };
    if !autostart_file.exists() {
        return;
    }
    let controller = crate::systemd_controller::SystemdController::new("ulauncher");
    let status = match controller.status() {
        crate::data::Fallible::Ok(status) => status,
        crate::data::Fallible::Err(error) => {
            log::debug!("Could not read the systemd unit status: {error}");
            return;
        }
    };
    if !status.can_start() {
        return;
    }
    let enabled = std::fs::read_to_string(&autostart_file)
        .ok()
        .and_then(|text| {
            text.lines()
                .find_map(|line| line.strip_prefix("X-GNOME-Autostart-enabled="))
                .map(|value| value.trim() == "true")
        })
        .unwrap_or(false);
    if enabled {
        if let Err(error) = controller.toggle(true) {
            log::warn!("Couldn't migrate autostart: {error}");
            return;
        }
    }
    log::info!("Applied autostart settings to systemd");
}

fn files_with_extension(root: &Path, extension: &str) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut queue = vec![root.to_path_buf()];
    while let Some(directory) = queue.pop() {
        let Ok(entries) = std::fs::read_dir(&directory) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                queue.push(path);
            } else if path.extension().and_then(|value| value.to_str()) == Some(extension) {
                found.push(path);
            }
        }
    }
    found.sort();
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn temp_dir() -> PathBuf {
        let index = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "ulauncher-rs-migrate-{}-{index}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Write `path` by running `script`, which gets it as `sys.argv[1]`.
    fn write_pickle(path: &Path, script: &str) {
        let output = Command::new(paths::python_executable())
            .arg("-c")
            .arg(script)
            .arg(path)
            .output()
            .expect("python3 runs");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn app_state_keys_become_app_ids() {
        let data = json::parse_py(r#"{"usr/share/applications/foo.desktop": 3}"#).unwrap();
        let migrated = migrate_app_state(data);
        let object = migrated.as_object().unwrap();
        assert_eq!(object.get("foo.desktop"), Some(&Json::Int(3)));
    }

    #[test]
    fn rankings_scale_and_drop_zero_counts() {
        let data = json::parse_py(r#"{"a": 10, "b": 0}"#).unwrap();
        let migrated = normalize_app_rankings(data);
        let object = migrated.as_object().unwrap();
        assert_eq!(object.len(), 1);
        match object.get("a") {
            Some(Json::Float(value)) => assert!((value - 1.0).abs() < f64::EPSILON),
            other => panic!("unexpected value {other:?}"),
        }
    }

    #[test]
    fn legacy_pickle_files_are_skipped_without_failing() {
        assert!(load_legacy(Path::new("/tmp/does-not-exist.db")).is_none());

        let path = temp_dir().join("broken.db");
        std::fs::write(&path, b"definitely not a pickle").unwrap();
        assert!(load_legacy(&path).is_none());
    }

    #[test]
    fn legacy_pickle_files_are_read_through_python() {
        let path = temp_dir().join("app_stat_v2.db");
        write_pickle(
            &path,
            "import pickle, sys\nwith open(sys.argv[1], 'wb') as f:\n    pickle.dump({'/usr/share/applications/foo.desktop': 3}, f)\n",
        );

        let legacy = load_legacy(&path).expect("the pickle loaded");
        assert_eq!(legacy.type_name, "dict");
        assert_eq!(
            legacy.data.get("/usr/share/applications/foo.desktop"),
            Some(&Json::Int(3))
        );
    }

    #[test]
    fn query_history_pickles_need_the_module_hack() {
        // v5 stored the query history keys as `ulauncher.search.Query` objects,
        // which only load because the loader maps that type to `str`.
        let path = temp_dir().join("query_history.db");
        write_pickle(
            &path,
            concat!(
                "import pickle, sys, types\n",
                "package = types.ModuleType('ulauncher')\n",
                "package.__path__ = []\n",
                "search = types.ModuleType('ulauncher.search')\n",
                "search.__path__ = []\n",
                "module = types.ModuleType('ulauncher.search.Query')\n",
                "class Query(str):\n",
                "    pass\n",
                "Query.__module__ = 'ulauncher.search.Query'\n",
                "Query.__qualname__ = 'Query'\n",
                "module.Query = Query\n",
                "sys.modules['ulauncher'] = package\n",
                "sys.modules['ulauncher.search'] = search\n",
                "sys.modules['ulauncher.search.Query'] = module\n",
                "with open(sys.argv[1], 'wb') as f:\n",
                "    pickle.dump({Query('hello'): 2}, f)\n",
            ),
        );

        let legacy = load_legacy(&path).expect("the pickle loaded");
        assert_eq!(legacy.data.get("hello"), Some(&Json::Int(2)));
    }

    #[test]
    fn only_truthy_objects_are_migrated() {
        let dir = temp_dir();

        // A list is truthy but not an object, so it is reported and skipped.
        let from = dir.join("list.json");
        let to = dir.join("list-out.json");
        std::fs::write(&from, "[1, 2]").unwrap();
        migrate_file(&from, &to, None, false);
        assert!(!to.exists());

        // An empty object is falsy, so there is nothing to migrate.
        let from = dir.join("empty.json");
        let to = dir.join("empty-out.json");
        std::fs::write(&from, "{}").unwrap();
        migrate_file(&from, &to, None, false);
        assert!(!to.exists());

        let from = dir.join("data.json");
        let to = dir.join("data-out.json");
        std::fs::write(&from, r#"{"a": 1}"#).unwrap();
        migrate_file(&from, &to, None, false);
        assert_eq!(
            json::json_load_dict(&to).unwrap().get("a"),
            Some(&Json::Int(1))
        );
    }

    #[test]
    fn preferences_split_unknown_keys_into_preferences() {
        let data = json::parse_py(r#"{"some_setting": "x"}"#).unwrap();
        let migrated = migrate_user_prefs("definitely.not.installed", data);
        let object = migrated.as_object().unwrap();
        assert!(object.contains_key("preferences"));
        assert!(object.contains_key("triggers"));
    }
}
