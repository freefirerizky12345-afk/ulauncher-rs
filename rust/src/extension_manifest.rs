//! Extension manifest, mirroring
//! `ulauncher/modes/extensions/extension_manifest.py` and
//! `ulauncher/modes/extensions/ext_exceptions.py`.
//!
//! Manifests are third-party data, so every conversion below is deliberately
//! strict: bad data becomes a `ManifestError`, never a panic further down.

use std::fmt;
use std::path::PathBuf;

use indexmap::IndexMap;

use crate::data::{ConfError, ConfSpec, DataClassSpec, DataObject, JsonConf};
use crate::json::Json;
use crate::paths;

/// `ext_exceptions.ExtensionError` and its subclasses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExtError {
    Manifest(String),
    Compatibility(String),
    Dependency(String),
}

impl fmt::Display for ExtError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ExtError::Manifest(message)
            | ExtError::Compatibility(message)
            | ExtError::Dependency(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for ExtError {}

pub type ExtResult<T> = Result<T, ExtError>;

impl From<ConfError> for ExtError {
    fn from(error: ConfError) -> Self {
        ExtError::Manifest(error.to_string())
    }
}

fn expected_object(key: &str, value: &Json) -> String {
    format!(
        "Invalid \"{key}\" in extension manifest: expected an object, got {}",
        value.type_name()
    )
}

/// Python `float(value)` for the JSON-compatible values manifests can hold.
fn py_float(value: &Json) -> Result<f64, ()> {
    match value {
        Json::Float(number) => Ok(*number),
        Json::Int(number) => Ok(*number as f64),
        Json::Bool(flag) => Ok(if *flag { 1.0 } else { 0.0 }),
        Json::Str(text) => {
            let text = text.trim();
            if let Ok(number) = text.parse::<f64>() {
                return Ok(number);
            }
            match text.to_ascii_lowercase().as_str() {
                "inf" | "infinity" | "+inf" | "+infinity" => Ok(f64::INFINITY),
                "-inf" | "-infinity" => Ok(f64::NEG_INFINITY),
                "nan" | "+nan" | "-nan" => Ok(f64::NAN),
                _ => Err(()),
            }
        }
        _ => Err(()),
    }
}

/// Python `str(value)` for the scalars a manifest can hold.
fn py_str_scalar(value: &Json) -> String {
    crate::data::py_str(value)
}

/// `urllib.parse.urlparse` as far as `is_http_url` reads it: the lowercased
/// scheme and whether a hostname is present. Malformed authorities (unbalanced
/// IPv6 brackets, a bad bracketed host) make `urlparse` raise, which the caller
/// treats as "not a URL".
fn split_url(url: &str) -> Option<(String, Option<String>)> {
    // `url.lstrip(_WHATWG_C0_CONTROL_OR_SPACE)` followed by removing tab, CR and
    // LF anywhere. Trailing whitespace stays, which `urlparse` keeps too.
    let trimmed = url.trim_start_matches(|ch: char| ch <= ' ');
    let cleaned: String = trimmed
        .chars()
        .filter(|ch| !matches!(ch, '\t' | '\r' | '\n'))
        .collect();

    let mut rest = cleaned.as_str();
    let mut scheme = String::new();
    if let Some(colon) = rest.find(':') {
        let candidate = &rest[..colon];
        if colon > 0
            && candidate.starts_with(|ch: char| ch.is_ascii_alphabetic())
            && candidate
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '+' | '-' | '.'))
        {
            scheme = candidate.to_ascii_lowercase();
            rest = &rest[colon + 1..];
        }
    }

    if !rest.starts_with("//") {
        return Some((scheme, None));
    }
    let authority = &rest[2..];
    let end = authority.find(['/', '?', '#']).unwrap_or(authority.len());
    let netloc = &authority[..end];

    let open = netloc.contains('[');
    let close = netloc.contains(']');
    if open != close {
        return None;
    }
    if open {
        // `_check_bracketed_netloc`: no data before the bracket, only a port
        // delimiter after it.
        let hostinfo = netloc.rsplit_once('@').map_or(netloc, |(_, tail)| tail);
        let (before, bracketed) = hostinfo.split_once('[')?;
        if !before.is_empty() {
            return None;
        }
        let (host, after) = bracketed.split_once(']')?;
        if !after.is_empty() && !after.starts_with(':') {
            return None;
        }
        if !valid_bracketed_host(host) {
            return None;
        }
    }

    let hostinfo = netloc.rsplit_once('@').map_or(netloc, |(_, tail)| tail);
    let hostname = if let Some(stripped) = hostinfo.strip_prefix('[') {
        match stripped.split_once(']') {
            Some((host, _)) => host,
            None => return None,
        }
    } else {
        hostinfo.split(':').next().unwrap_or("")
    };
    let hostname = if hostname.is_empty() {
        None
    } else {
        // `hostname` lowercases everything before the zone separator.
        match hostname.split_once('%') {
            Some((host, zone)) => Some(format!("{}%{zone}", host.to_lowercase())),
            None => Some(hostname.to_lowercase()),
        }
    };
    Some((scheme, hostname))
}

/// `ipaddress.ip_address(host)` for a bracketed literal: IPv6 or IPvFuture.
fn valid_bracketed_host(host: &str) -> bool {
    if host.starts_with(['v', 'V']) {
        let Some((hex, tail)) = host[1..].split_once('.') else {
            return false;
        };
        return !hex.is_empty() && hex.chars().all(|ch| ch.is_ascii_hexdigit()) && !tail.is_empty();
    }
    // Python accepts a scoped address; Rust's parser does not know the zone.
    let plain = host.split_once('%').map_or(host, |(address, _)| address);
    plain.parse::<std::net::Ipv6Addr>().is_ok()
}

/// `is_http_url(url)`.
pub fn is_http_url(url: &Json) -> bool {
    let Json::Str(url) = url else {
        return false;
    };
    let Some((scheme, hostname)) = split_url(url) else {
        return false;
    };
    matches!(scheme.as_str(), "http" | "https") && hostname.is_some_and(|host| !host.is_empty())
}

/// `ExtensionManifestUrls`.
pub struct ManifestUrlsSpec;

impl DataClassSpec for ManifestUrlsSpec {
    fn defaults() -> IndexMap<String, Json> {
        let mut map = IndexMap::new();
        map.insert("remote".to_string(), Json::Null);
        map.insert("website".to_string(), Json::Null);
        map.insert("issues".to_string(), Json::Null);
        map
    }
}

pub type ManifestUrls = DataObject<ManifestUrlsSpec>;

/// `ExtensionManifestTrigger`, including the `keyword` -> `default_keyword` rename.
pub struct ManifestTriggerSpec;

impl DataClassSpec for ManifestTriggerSpec {
    fn defaults() -> IndexMap<String, Json> {
        let mut map = IndexMap::new();
        map.insert("name".to_string(), Json::Str(String::new()));
        map.insert("description".to_string(), Json::Str(String::new()));
        map.insert("default_keyword".to_string(), Json::Str(String::new()));
        map.insert("icon".to_string(), Json::Str(String::new()));
        map
    }

    fn set_item(
        data: &mut IndexMap<String, Json>,
        key: &str,
        value: Json,
    ) -> Result<(), ConfError> {
        // Backwards compatibility: rename "keyword" to "default_keyword".
        let key = if key == "keyword" {
            "default_keyword"
        } else {
            key
        };
        if !Self::accepts_key(key) {
            return Err(ConfError::Key(key.to_string()));
        }
        data.insert(key.to_string(), value);
        Ok(())
    }
}

pub type ManifestTrigger = DataObject<ManifestTriggerSpec>;

/// `ExtensionManifestPreference`.
pub struct ManifestPreferenceSpec;

impl DataClassSpec for ManifestPreferenceSpec {
    fn defaults() -> IndexMap<String, Json> {
        let mut map = IndexMap::new();
        map.insert("name".to_string(), Json::Str(String::new()));
        map.insert("type".to_string(), Json::Str(String::new()));
        map.insert("description".to_string(), Json::Str(String::new()));
        map.insert("options".to_string(), Json::Array(Vec::new()));
        map.insert("default_value".to_string(), Json::Str(String::new()));
        map.insert("max".to_string(), Json::Null);
        map.insert("min".to_string(), Json::Null);
        map
    }
}

pub type ManifestPreference = DataObject<ManifestPreferenceSpec>;

/// The manifest's `__setitem__` conversions, keyed by the names they must not
/// shadow (every `BaseDataClass` member plus this class's own methods).
const RESERVED: &[&str] = &[
    "accepts_key",
    "check_compatibility",
    "clear",
    "copy",
    "fromkeys",
    "get",
    "items",
    "keys",
    "load",
    "pop",
    "popitem",
    "save",
    "setdefault",
    "supports_current_api",
    "update",
    "validate",
    "values",
];

/// `ExtensionManifest`'s data spec.
pub struct ManifestSpec;

impl DataClassSpec for ManifestSpec {
    fn defaults() -> IndexMap<String, Json> {
        let mut map = IndexMap::new();
        map.insert("api_version".to_string(), Json::Str(String::new()));
        map.insert("authors".to_string(), Json::Str(String::new()));
        map.insert("name".to_string(), Json::Str(String::new()));
        map.insert("icon".to_string(), Json::Str(String::new()));
        map.insert("instructions".to_string(), Json::Str(String::new()));
        map.insert("input_debounce".to_string(), Json::Float(0.05));
        map.insert("urls".to_string(), ManifestUrls::new().to_json());
        map.insert("triggers".to_string(), Json::Object(IndexMap::new()));
        map.insert("preferences".to_string(), Json::Object(IndexMap::new()));
        map
    }

    fn accepts_key(key: &str) -> bool {
        !<ManifestSpec as DataClassSpec>::reserved_key(key)
    }

    fn reserved_key(key: &str) -> bool {
        key.starts_with("__") || RESERVED.contains(&key)
    }

    fn set_item(
        data: &mut IndexMap<String, Json>,
        key: &str,
        value: Json,
    ) -> Result<(), ConfError> {
        let mut key = key.to_string();
        let mut value = value;

        match key.as_str() {
            "required_api_version" => key = "api_version".to_string(),
            "developer_name" => key = "authors".to_string(),
            "options" => {
                // Flatten the v2 "options" object into `input_debounce`.
                let debounce = match &value {
                    Json::Object(map) => map
                        .get("query_debounce")
                        .cloned()
                        .unwrap_or(Json::Float(-1.0)),
                    _ => Json::Bool(false),
                };
                let debounce = py_float(&debounce).map_err(|()| {
                    ConfError::Convert(format!(
                        "could not convert options.query_debounce to float: {debounce:?}"
                    ))
                })?;
                if debounce <= 0.0 {
                    return Ok(());
                }
                key = "input_debounce".to_string();
                value = Json::Float(debounce);
            }
            "urls" => {
                let Json::Object(map) = &value else {
                    log::warn!("{} Ignoring it.", expected_object("urls", &value));
                    return Ok(());
                };
                let urls = ManifestUrls::from_map(map.clone())?;
                value = urls.to_json();
            }
            "triggers" => {
                let Json::Object(map) = &value else {
                    return Err(ConfError::Convert(expected_object("triggers", &value)));
                };
                let mut triggers = IndexMap::new();
                for (trigger_id, trigger) in map {
                    let Json::Object(fields) = trigger else {
                        return Err(ConfError::Convert(format!(
                            "argument after ** must be a mapping, not {}",
                            trigger.type_name()
                        )));
                    };
                    let trigger = ManifestTrigger::from_map(fields.clone())?;
                    triggers.insert(trigger_id.clone(), trigger.to_json());
                }
                value = Json::Object(triggers);
            }
            "preferences" => match &value {
                Json::Object(map) => {
                    let mut preferences = IndexMap::new();
                    for (pref_id, pref) in map {
                        let Json::Object(fields) = pref else {
                            return Err(ConfError::Convert(format!(
                                "argument after ** must be a mapping, not {}",
                                pref.type_name()
                            )));
                        };
                        let pref = ManifestPreference::from_map(fields.clone())?;
                        preferences.insert(pref_id.clone(), pref.to_json());
                    }
                    value = Json::Object(preferences);
                }
                Json::Array(items) => {
                    // APIv2 backwards compatibility: the id was a field, and
                    // keyword preferences were triggers.
                    let mut preferences = IndexMap::new();
                    for item in items {
                        let Json::Object(fields) = item else {
                            continue;
                        };
                        let Some(Json::Str(pref_id)) = fields.get("id") else {
                            continue;
                        };
                        let pref_id = pref_id.clone();
                        let without_id: IndexMap<String, Json> = fields
                            .iter()
                            .filter(|(name, _)| name.as_str() != "id")
                            .map(|(name, value)| (name.clone(), value.clone()))
                            .collect();
                        let pref = ManifestPreference::from_map(without_id)?;
                        let kind = pref.get_str_or("type", "");
                        if kind != "keyword" {
                            preferences.insert(pref_id, pref.to_json());
                            continue;
                        }
                        // The id becomes the trigger id, so it is not carried on it.
                        let mut trigger = ManifestTrigger::new();
                        trigger.set_str("name", pref.get_str_or("name", ""))?;
                        trigger.set_str("description", pref.get_str_or("description", ""))?;
                        trigger.set_str(
                            "default_keyword",
                            py_str_scalar(&pref.get_or("default_value", Json::Str(String::new()))),
                        )?;
                        trigger.set_str("icon", pref.get_str_or("icon", ""))?;
                        let mut triggers = match data.get("triggers") {
                            Some(Json::Object(map)) => map.clone(),
                            _ => IndexMap::new(),
                        };
                        triggers.insert(pref_id, trigger.to_json());
                        data.insert("triggers".to_string(), Json::Object(triggers));
                    }
                    value = Json::Object(preferences);
                }
                other => return Err(ConfError::Convert(expected_object("preferences", other))),
            },
            _ => {}
        }

        if !<ManifestSpec as DataClassSpec>::accepts_key(&key) {
            return Err(ConfError::Key(key));
        }
        data.insert(key, value);
        Ok(())
    }
}

impl ConfSpec for ManifestSpec {
    fn defaults() -> IndexMap<String, Json> {
        <ManifestSpec as DataClassSpec>::defaults()
    }

    fn accepts_key(key: &str) -> bool {
        <ManifestSpec as DataClassSpec>::accepts_key(key)
    }

    fn reserved_key(key: &str) -> bool {
        <ManifestSpec as DataClassSpec>::reserved_key(key)
    }

    fn set_item(
        data: &mut IndexMap<String, Json>,
        key: &str,
        value: Json,
    ) -> Result<(), ConfError> {
        <ManifestSpec as DataClassSpec>::set_item(data, key, value)
    }

    /// A rejected reload must raise instead of silently keeping stale data:
    /// `_populate_from_file` re-raises for `ExtensionManifest` only.
    fn fatal_parse_error() -> bool {
        true
    }
}

/// `ExtensionManifest`.
///
/// Python's `JsonConf` stores the file path outside the data; `JsonConf` does
/// the same here, so a save round trips the same way.
#[derive(Clone)]
pub struct ExtensionManifest {
    conf: JsonConf<ManifestSpec>,
}

impl fmt::Debug for ExtensionManifest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExtensionManifest")
            .field("path", &self.conf.path())
            .field("data", &self.conf.snapshot())
            .finish()
    }
}

impl ExtensionManifest {
    /// An in-memory manifest with class defaults.
    pub fn new() -> Self {
        Self {
            conf: JsonConf::new(),
        }
    }

    pub fn from_map(map: &IndexMap<String, Json>) -> Result<Self, ConfError> {
        Ok(Self {
            conf: JsonConf::from_map(map)?,
        })
    }

    /// `ExtensionManifest.load(path, force=force)`; `path` may name the directory.
    pub fn load(path: &dyn AsRef<std::path::Path>, force: bool) -> ExtResult<Self> {
        let file_path = manifest_path(path);
        match JsonConf::<ManifestSpec>::try_load(&file_path, force) {
            Ok(conf) => Ok(Self { conf }),
            Err(error) => Err(ExtError::Manifest(format!(
                "Could not parse the extension manifest {}: {error}",
                file_path.display()
            ))),
        }
    }

    pub fn save(&self) -> bool {
        self.conf.save()
    }

    pub fn update_map(&self, map: &IndexMap<String, Json>) -> Result<(), ConfError> {
        self.conf.update_map(map)
    }

    pub fn update_pairs(&self, pairs: &[(&str, Json)]) -> Result<(), ConfError> {
        self.conf.update_pairs(pairs)
    }

    pub fn set(&self, key: &str, value: Json) -> Result<(), ConfError> {
        self.conf.set(key, value)
    }

    pub fn get(&self, key: &str) -> Option<Json> {
        self.conf.get(key)
    }

    pub fn to_json(&self) -> Json {
        self.conf.to_json()
    }

    pub fn api_version(&self) -> String {
        self.conf.get_str_or("api_version", "")
    }

    pub fn authors(&self) -> String {
        self.conf.get_str_or("authors", "")
    }

    pub fn name(&self) -> String {
        self.conf.get_str_or("name", "")
    }

    pub fn icon(&self) -> String {
        self.conf.get_str_or("icon", "")
    }

    pub fn instructions(&self) -> String {
        self.conf.get_str_or("instructions", "")
    }

    pub fn input_debounce(&self) -> f64 {
        self.conf.get_f64("input_debounce").unwrap_or(0.05)
    }

    pub fn urls(&self) -> ManifestUrls {
        match self.conf.get("urls") {
            Some(Json::Object(map)) => ManifestUrls::from_map(map).unwrap_or_default(),
            _ => ManifestUrls::new(),
        }
    }

    pub fn triggers(&self) -> IndexMap<String, ManifestTrigger> {
        let mut triggers = IndexMap::new();
        if let Some(Json::Object(map)) = self.conf.get("triggers") {
            for (trigger_id, trigger) in map {
                if let Json::Object(fields) = trigger {
                    if let Ok(trigger) = ManifestTrigger::from_map(fields) {
                        triggers.insert(trigger_id, trigger);
                    }
                }
            }
        }
        triggers
    }

    pub fn preferences(&self) -> IndexMap<String, ManifestPreference> {
        let mut preferences = IndexMap::new();
        if let Some(Json::Object(map)) = self.conf.get("preferences") {
            for (pref_id, pref) in map {
                if let Json::Object(fields) = pref {
                    if let Ok(pref) = ManifestPreference::from_map(fields) {
                        preferences.insert(pref_id, pref);
                    }
                }
            }
        }
        preferences
    }

    /// `supports_current_api()`: false for pre-v3 extensions that only run in v2
    /// compatibility mode.
    pub fn supports_current_api(&self) -> bool {
        crate::version::satisfies(paths::api_version(), &self.api_version())
    }

    /// `validate()`: raise on anything the app cannot run.
    pub fn validate(&self) -> ExtResult<()> {
        let required = ["api_version", "authors", "name", "icon", "triggers"];
        let missing: Vec<&str> = required
            .into_iter()
            .filter(|field| !crate::data::py_truthy(&self.conf.get(field).unwrap_or(Json::Null)))
            .collect();
        if !missing.is_empty() {
            return Err(ExtError::Manifest(format!(
                "Extension manifest is missing required field(s): \"{}\"",
                missing.join(", ")
            )));
        }

        // Not an error: this only runs on activation, so every consumer
        // re-checks the scheme anyway.
        for (name, url) in self.urls().data.iter() {
            if crate::data::py_truthy(url) && !is_http_url(url) {
                log::warn!(
                    "Ignoring \"urls.{name}\" of extension {}: not a http(s) URL: {}",
                    self.name(),
                    crate::data::py_str(url)
                );
            }
        }

        for (trigger_id, trigger) in self.triggers() {
            if trigger.get_str_or("name", "").is_empty() {
                return Err(ExtError::Manifest(format!(
                    "Invalid triggers in Extension manifest: \"{trigger_id}\" missing non-optional field \"name\""
                )));
            }
        }

        for (pref_id, pref) in self.preferences() {
            if let Some(message) = validate_preference(&pref) {
                return Err(ExtError::Manifest(format!(
                    "Invalid preferences in Extension manifest: \"{pref_id}\": {message}"
                )));
            }
        }
        Ok(())
    }

    /// `check_compatibility(verbose)`.
    pub fn check_compatibility(&self, verbose: bool) -> ExtResult<()> {
        if crate::version::satisfies(paths::api_version(), &self.api_version()) {
            return Ok(());
        }
        if crate::version::satisfies("2.0", &self.api_version()) {
            // Show a warning for v2 -> v3 instead of aborting. Most v2
            // extensions run in v3.
            if verbose {
                log::warn!(
                    "Extension {} has not yet been updated to support API v{}. Running in compatibility mode, which may not be fully functional.",
                    self.name(),
                    paths::api_version()
                );
            }
            return Ok(());
        }
        Err(ExtError::Compatibility(format!(
            "{} does not support Ulauncher API v{}.",
            self.name(),
            paths::api_version()
        )))
    }
}

impl Default for ExtensionManifest {
    fn default() -> Self {
        Self::new()
    }
}

/// `f"{path}/manifest.json"` unless the path already names the file.
fn manifest_path(path: &dyn AsRef<std::path::Path>) -> PathBuf {
    let path = path.as_ref();
    if path.ends_with("manifest.json") {
        path.to_path_buf()
    } else {
        path.join("manifest.json")
    }
}

/// `_validate_pref`: the reason a preference is invalid, if it is.
fn validate_preference(pref: &ManifestPreference) -> Option<String> {
    const VALID_TYPES: &[&str] = &["input", "checkbox", "number", "select", "text"];

    let name = pref.get_str_or("name", "");
    if name.is_empty() {
        return Some("missing non-optional field \"name\"".to_string());
    }
    let kind = pref.get_str_or("type", "");
    if kind.is_empty() {
        return Some("missing non-optional field \"type\"".to_string());
    }
    if !VALID_TYPES.contains(&kind.as_str()) {
        return Some(format!(
            "invalid type \"{kind}\" (should be either \"{}\")",
            VALID_TYPES.join(", ")
        ));
    }
    let min = pref.get_or("min", Json::Null);
    let max = pref.get_or("max", Json::Null);
    if !min.is_null() && kind != "number" {
        return Some("\"min\" must be a number type".to_string());
    }
    if !max.is_null() && kind != "number" {
        return Some("\"max\" must be a number type".to_string());
    }

    // `default_value` defaults to "", which is the "unset" sentinel only for
    // checkboxes.
    let default_value = pref.get_or("default_value", Json::Str(String::new()));
    if kind == "checkbox"
        && default_value != Json::Str(String::new())
        && !matches!(default_value, Json::Bool(_))
    {
        return Some("\"default_value\" must be a boolean".to_string());
    }

    if kind == "number" {
        let Json::Int(default) = default_value else {
            // `type(x) is int` in Python: bools and floats are rejected too.
            return Some("default_value must be a non-decimal number".to_string());
        };
        if let Json::Int(min) = min {
            if default < min {
                return Some("\"min\" value must not be higher than \"default_value\"".to_string());
            }
        } else if !min.is_null() {
            return Some("\"min\" value must be a non-decimal number".to_string());
        }
        if let Json::Int(max) = max {
            if default > max {
                return Some("\"default_value\" must not be higher than \"max\"".to_string());
            }
        } else if !max.is_null() {
            return Some("\"max\" value must be a non-decimal number".to_string());
        }
        if let (Json::Int(min), Json::Int(max)) = (&min, &max) {
            if min >= max {
                return Some("\"min\" value must be lower than \"max\"".to_string());
            }
        }
    }

    if kind == "select" {
        let options = pref.get_or("options", Json::Null);
        let Json::Array(options) = options else {
            return Some("options field must be a list".to_string());
        };
        if options.is_empty() {
            return Some("option cannot be empty for select type".to_string());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "ulauncher-rs-manifest-{}-{name}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn valid_manifest() -> IndexMap<String, Json> {
        let mut map = IndexMap::new();
        map.insert("api_version".to_string(), Json::Str("1".to_string()));
        map.insert("name".to_string(), Json::Str("Timer".to_string()));
        map.insert(
            "authors".to_string(),
            Json::Str("Aleksandr Gornostal".to_string()),
        );
        map.insert(
            "icon".to_string(),
            Json::Str("images/timer.png".to_string()),
        );
        let mut trigger = IndexMap::new();
        trigger.insert("name".to_string(), Json::Str("Timer".to_string()));
        trigger.insert("keyword".to_string(), Json::Str("ti".to_string()));
        let mut triggers = IndexMap::new();
        triggers.insert("keyword".to_string(), Json::Object(trigger));
        map.insert("triggers".to_string(), Json::Object(triggers));
        map
    }

    fn manifest_with(overrides: &[(&str, Json)]) -> ExtensionManifest {
        let mut map = valid_manifest();
        for (key, value) in overrides {
            map.insert((*key).to_string(), value.clone());
        }
        ExtensionManifest::from_map(&map).unwrap()
    }

    fn preferences(pairs: &[(&str, Json)]) -> Json {
        Json::Object(
            pairs
                .iter()
                .map(|(key, value)| ((*key).to_string(), value.clone()))
                .collect(),
        )
    }

    fn pref(pairs: &[(&str, Json)]) -> Json {
        Json::Object(
            pairs
                .iter()
                .map(|(key, value)| ((*key).to_string(), value.clone()))
                .collect(),
        )
    }

    #[test]
    fn validates_a_complete_manifest() {
        manifest_with(&[]).validate().unwrap();
        // Missing required fields are all reported together.
        let only_api = ExtensionManifest::from_map(&{
            let mut map = IndexMap::new();
            map.insert("api_version".to_string(), Json::Str("1".to_string()));
            map
        })
        .unwrap();
        let error = only_api.validate().unwrap_err();
        assert_eq!(
            error.to_string(),
            "Extension manifest is missing required field(s): \"authors, name, icon, triggers\""
        );
    }

    #[test]
    fn renames_legacy_keys_and_flattens_options() {
        let manifest = manifest_with(&[
            ("required_api_version", Json::Str("3".to_string())),
            ("developer_name", Json::Str("John".to_string())),
            (
                "options",
                Json::Object(
                    [("query_debounce".to_string(), Json::Float(0.555))]
                        .into_iter()
                        .collect(),
                ),
            ),
        ]);
        assert_eq!(manifest.get("options"), None);
        assert_eq!(manifest.get("required_api_version"), None);
        assert_eq!(manifest.get("developer_name"), None);
        assert_eq!(manifest.api_version(), "3");
        assert_eq!(manifest.authors(), "John");
        assert_eq!(manifest.input_debounce(), 0.555);

        // A non-object options value is dropped, and a non-positive debounce too.
        for options in [Json::Str("x".to_string()), Json::Bool(false)] {
            let manifest = manifest_with(&[("options", options)]);
            assert_eq!(manifest.input_debounce(), 0.05);
        }
    }

    #[test]
    fn renames_trigger_keyword() {
        let manifest = manifest_with(&[]);
        let triggers = manifest.triggers();
        assert_eq!(triggers["keyword"].get_str_or("default_keyword", ""), "ti");
        assert_eq!(triggers["keyword"].get_str_or("name", ""), "Timer");
        assert!(triggers["keyword"].get("keyword").is_none());
    }

    #[test]
    fn converts_urls_and_keeps_the_previous_value_when_not_an_object() {
        let manifest = manifest_with(&[(
            "urls",
            pref(&[
                ("remote", Json::Str("https://host.tld/u/r.git".to_string())),
                (
                    "issues",
                    Json::Str("https://host.tld/u/r/issues".to_string()),
                ),
            ]),
        )]);
        let urls = manifest.urls();
        assert_eq!(
            urls.get("remote"),
            Some(&Json::Str("https://host.tld/u/r.git".to_string()))
        );
        assert_eq!(
            urls.get("issues"),
            Some(&Json::Str("https://host.tld/u/r/issues".to_string()))
        );
        assert_eq!(urls.get("website"), Some(&Json::Null));

        // The key was undeclared until this field existed, so an extension may
        // already use it for anything: warn and ignore instead of rejecting.
        let manifest = manifest_with(&[("urls", Json::Str("https://host.tld/u/r".to_string()))]);
        assert_eq!(manifest.urls().get("website"), Some(&Json::Null));
        manifest.validate().unwrap();
    }

    #[test]
    fn converts_v2_preference_lists_into_preferences_and_triggers() {
        let list = Json::Array(vec![
            pref(&[
                ("id", Json::Str("asdf".to_string())),
                ("name", Json::Str("ghjk".to_string())),
            ]),
            pref(&[
                ("id", Json::Str("kw".to_string())),
                ("type", Json::Str("keyword".to_string())),
                ("name", Json::Str("My Keyword".to_string())),
                ("default_value", Json::Str("mk".to_string())),
            ]),
            // Not an object, and an object without a string id: both skipped.
            Json::Int(5),
            pref(&[("name", Json::Str("No id".to_string()))]),
        ]);
        let manifest = manifest_with(&[("preferences", list)]);
        let preferences = manifest.preferences();
        assert_eq!(preferences.len(), 1);
        assert_eq!(preferences["asdf"].get_str_or("name", ""), "ghjk");
        let triggers = manifest.triggers();
        assert_eq!(triggers["kw"].get_str_or("name", ""), "My Keyword");
        assert_eq!(triggers["kw"].get_str_or("default_keyword", ""), "mk");
    }

    #[test]
    fn rejects_a_key_that_shadows_a_class_member() {
        let error = ExtensionManifest::from_map(&{
            let mut map = valid_manifest();
            map.insert("validate".to_string(), Json::Int(1));
            map
        })
        .unwrap_err();
        assert!(matches!(error, ConfError::Key(_)));
    }

    #[test]
    fn validates_preferences() {
        let cases: Vec<(&str, &dyn Fn() -> Json)> = vec![
            ("missing name", &|| {
                pref(&[("type", Json::Str("input".to_string()))])
            }),
            ("missing type", &|| {
                pref(&[("name", Json::Str("P".to_string()))])
            }),
            ("bad type", &|| {
                pref(&[
                    ("name", Json::Str("P".to_string())),
                    ("type", Json::Str("incorrect".to_string())),
                ])
            }),
            ("min on input", &|| {
                pref(&[
                    ("name", Json::Str("P".to_string())),
                    ("type", Json::Str("input".to_string())),
                    ("min", Json::Int(5)),
                ])
            }),
            ("max on text", &|| {
                pref(&[
                    ("name", Json::Str("P".to_string())),
                    ("type", Json::Str("text".to_string())),
                    ("max", Json::Int(5)),
                ])
            }),
            ("checkbox string default", &|| {
                pref(&[
                    ("name", Json::Str("Flag".to_string())),
                    ("type", Json::Str("checkbox".to_string())),
                    ("default_value", Json::Str("yes".to_string())),
                ])
            }),
            ("number without default", &|| {
                pref(&[
                    ("name", Json::Str("Count".to_string())),
                    ("type", Json::Str("number".to_string())),
                ])
            }),
            ("number with bool default", &|| {
                pref(&[
                    ("name", Json::Str("Count".to_string())),
                    ("type", Json::Str("number".to_string())),
                    ("default_value", Json::Bool(true)),
                ])
            }),
            ("number below min", &|| {
                pref(&[
                    ("name", Json::Str("Count".to_string())),
                    ("type", Json::Str("number".to_string())),
                    ("default_value", Json::Int(3)),
                    ("min", Json::Int(5)),
                ])
            }),
            ("number above max", &|| {
                pref(&[
                    ("name", Json::Str("Count".to_string())),
                    ("type", Json::Str("number".to_string())),
                    ("default_value", Json::Int(15)),
                    ("max", Json::Int(10)),
                ])
            }),
            ("number min above max", &|| {
                pref(&[
                    ("name", Json::Str("Count".to_string())),
                    ("type", Json::Str("number".to_string())),
                    ("default_value", Json::Int(10)),
                    ("min", Json::Int(8)),
                    ("max", Json::Int(3)),
                ])
            }),
            ("number bool min", &|| {
                pref(&[
                    ("name", Json::Str("Count".to_string())),
                    ("type", Json::Str("number".to_string())),
                    ("default_value", Json::Int(5)),
                    ("min", Json::Bool(true)),
                ])
            }),
            ("select without options", &|| {
                pref(&[
                    ("name", Json::Str("Choice".to_string())),
                    ("type", Json::Str("select".to_string())),
                ])
            }),
        ];
        for (label, build) in cases {
            let manifest = manifest_with(&[("preferences", preferences(&[("p", build())]))]);
            assert!(manifest.validate().is_err(), "{label} should be rejected");
        }

        let valid: Vec<Json> = vec![
            pref(&[
                ("name", Json::Str("Flag".to_string())),
                ("type", Json::Str("checkbox".to_string())),
                ("default_value", Json::Bool(true)),
            ]),
            pref(&[
                ("name", Json::Str("Flag".to_string())),
                ("type", Json::Str("checkbox".to_string())),
            ]),
            pref(&[
                ("name", Json::Str("Count".to_string())),
                ("type", Json::Str("number".to_string())),
                ("default_value", Json::Int(5)),
            ]),
            pref(&[
                ("name", Json::Str("Count".to_string())),
                ("type", Json::Str("number".to_string())),
                ("default_value", Json::Int(0)),
                ("min", Json::Int(0)),
            ]),
            pref(&[
                ("name", Json::Str("Choice".to_string())),
                ("type", Json::Str("select".to_string())),
                (
                    "options",
                    Json::Array(vec![pref(&[
                        ("value", Json::Str("a".to_string())),
                        ("text", Json::Str("A".to_string())),
                    ])]),
                ),
            ]),
            pref(&[
                ("name", Json::Str("City".to_string())),
                ("type", Json::Str("input".to_string())),
            ]),
        ];
        for preference in valid {
            let manifest = manifest_with(&[("preferences", preferences(&[("p", preference)]))]);
            manifest.validate().unwrap();
        }
    }

    #[test]
    fn reports_non_http_urls_without_raising() {
        for url in [
            Json::Str("javascript:alert(1)".to_string()),
            Json::Str("file:///home/user/repo".to_string()),
            Json::Array(vec![Json::Str("https://host.tld/u/r".to_string())]),
            Json::Str("http://[::1".to_string()),
            Json::Str("https://".to_string()),
        ] {
            let manifest = manifest_with(&[("urls", pref(&[("website", url)]))]);
            // The console sink cannot be inspected here; validate must not raise.
            manifest.validate().unwrap();
        }

        // Undeclared url keys are checked too.
        let manifest = manifest_with(&[(
            "urls",
            pref(&[("docs", Json::Str("javascript:alert(1)".to_string()))]),
        )]);
        manifest.validate().unwrap();
    }

    #[test]
    fn checks_compatibility_with_the_running_api() {
        assert_eq!(paths::api_version(), "3.0");
        let manifest = manifest_with(&[("api_version", Json::Str("0".to_string()))]);
        let error = manifest.check_compatibility(false).unwrap_err();
        assert_eq!(
            error.to_string(),
            "Timer does not support Ulauncher API v3.0."
        );

        let manifest = manifest_with(&[("api_version", Json::Str("3".to_string()))]);
        manifest.check_compatibility(false).unwrap();
        assert!(manifest.supports_current_api());

        // v2 extensions run in compatibility mode instead of failing.
        let manifest = manifest_with(&[("api_version", Json::Str("2".to_string()))]);
        manifest.check_compatibility(true).unwrap();
        assert!(!manifest.supports_current_api());
    }

    #[test]
    fn saves_and_reloads_without_nulls() {
        let dir = temp_dir("save");
        let path = dir.join("manifest.json");
        let manifest = ExtensionManifest::load(&dir, false).unwrap();
        manifest
            .update_map(&{
                let mut map = IndexMap::new();
                map.insert(
                    "preferences".to_string(),
                    preferences(&[("ns", pref(&[("k", Json::Str("v".to_string()))]))]),
                );
                map.insert(
                    "urls".to_string(),
                    pref(&[("website", Json::Str("https://example.com".to_string()))]),
                );
                map
            })
            .unwrap();
        assert!(manifest.save());
        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(!saved.contains("null"), "{saved}");

        let reloaded = ExtensionManifest::load(&dir, true).unwrap();
        assert_eq!(reloaded.to_json(), manifest.to_json());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unparsable_manifests_are_manifest_errors_and_keep_the_last_one() {
        let dir = temp_dir("errors");
        let path = dir.join("manifest.json");
        std::fs::write(&path, json::dumps_compact(&Json::Object(valid_manifest()))).unwrap();
        let manifest = ExtensionManifest::load(&dir, false).unwrap();
        assert_eq!(manifest.name(), "Timer");

        for (label, overrides) in [
            ("key shadowing a class member", ("validate", Json::Int(1))),
            (
                "non-numeric query_debounce",
                (
                    "options",
                    pref(&[("query_debounce", Json::Str("abc".to_string()))]),
                ),
            ),
            (
                "trigger that is not a mapping",
                ("triggers", pref(&[("t", Json::Array(vec![Json::Int(1)]))])),
            ),
            (
                "preference that is not a mapping",
                ("preferences", pref(&[("p", Json::Int(5))])),
            ),
            (
                "triggers that is not an object",
                ("triggers", Json::Str("abc".to_string())),
            ),
            (
                "preferences that are neither an object nor a list",
                ("preferences", Json::Str("abc".to_string())),
            ),
        ] {
            let mut map = valid_manifest();
            map.insert(overrides.0.to_string(), overrides.1);
            std::fs::write(&path, json::dumps_compact(&Json::Object(map))).unwrap();
            let error = ExtensionManifest::load(&dir, true).unwrap_err();
            assert!(matches!(error, ExtError::Manifest(_)), "{label}: {error}");

            // The instance is shared by everything that loaded this path, so a
            // rejected reload must not leave it half-populated.
            assert_eq!(
                ExtensionManifest::load(&dir, false).unwrap().name(),
                "Timer",
                "{label}"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_keys_are_converted_when_loading() {
        let dir = temp_dir("legacy");
        let mut map = valid_manifest();
        map.insert(
            "options".to_string(),
            pref(&[("query_debounce", Json::Float(0.5))]),
        );
        std::fs::write(
            dir.join("manifest.json"),
            json::dumps_compact(&Json::Object(map)),
        )
        .unwrap();
        let manifest = ExtensionManifest::load(&dir, false).unwrap();
        assert_eq!(manifest.get("options"), None);
        assert_eq!(manifest.input_debounce(), 0.5);
        assert_eq!(
            manifest.triggers()["keyword"].get_str_or("default_keyword", ""),
            "ti"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn is_http_url_matches_urlparse() {
        for url in [
            "https://host.tld/u/r.git",
            "http://host",
            "HTTP://Example.COM",
            "http://a b",
            " http://host/path",
            "http://host:99999",
            "http://[::1]:80/",
            "http://[fe80::1%25eth0]/",
        ] {
            assert!(is_http_url(&Json::Str(url.to_string())), "{url}");
        }
        for url in [
            "javascript:alert(1)",
            "file:///home/user/repo",
            "https://",
            "https:///path",
            "http:/x",
            "http://[::1",
            "http://[zz]/",
            "http://abc[::1]def",
            "",
        ] {
            assert!(!is_http_url(&Json::Str(url.to_string())), "{url}");
        }
        assert!(!is_http_url(&Json::Int(5)));
        assert!(!is_http_url(&Json::Array(vec![Json::Str(
            "https://host.tld/u/r".to_string()
        )])));
    }
}
