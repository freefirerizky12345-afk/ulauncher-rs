//! Data classes and file-backed JSON configuration, mirroring:
//! - `ulauncher/data/base_data_class.py`
//! - `ulauncher/data/_file_cache.py`
//! - `ulauncher/data/json_conf.py`
//! - `ulauncher/data/json_key_value_conf.py`
//! - `ulauncher/data/fallible.py`

use std::any::TypeId;
use std::collections::HashMap;
use std::fmt;
use std::marker::PhantomData;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use indexmap::IndexMap;

use crate::json::{self, Json};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fallible<T, E> {
    Ok(T),
    Err(E),
}

impl<T, E> Fallible<T, E> {
    pub fn is_ok(&self) -> bool {
        matches!(self, Fallible::Ok(_))
    }

    pub fn is_err(&self) -> bool {
        matches!(self, Fallible::Err(_))
    }

    pub fn ok(self) -> Option<T> {
        match self {
            Fallible::Ok(value) => Some(value),
            Fallible::Err(_) => None,
        }
    }

    pub fn err(self) -> Option<E> {
        match self {
            Fallible::Ok(_) => None,
            Fallible::Err(error) => Some(error),
        }
    }
}

#[derive(Debug, Clone)]
pub enum ConfError {
    Key(String),
    Parse(String),
    Io(String),
    Convert(String),
}

impl fmt::Display for ConfError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConfError::Key(key) => write!(
                f,
                "Invalid property \"{key}\". Must not override a class member."
            ),
            ConfError::Parse(message) => f.write_str(message),
            ConfError::Io(message) => f.write_str(message),
            ConfError::Convert(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for ConfError {}

/// Conversion between a Rust value and the JSON value stored in a config file.
pub trait JsonConvert: Sized + Clone {
    fn from_json(value: Json) -> Result<Self, ConfError>;
    fn to_json(&self) -> Json;
}

impl JsonConvert for Json {
    fn from_json(value: Json) -> Result<Self, ConfError> {
        Ok(value)
    }

    fn to_json(&self) -> Json {
        self.clone()
    }
}

impl JsonConvert for String {
    fn from_json(value: Json) -> Result<Self, ConfError> {
        Ok(py_str(&value))
    }

    fn to_json(&self) -> Json {
        Json::Str(self.clone())
    }
}

impl JsonConvert for bool {
    fn from_json(value: Json) -> Result<Self, ConfError> {
        Ok(py_truthy(&value))
    }

    fn to_json(&self) -> Json {
        Json::Bool(*self)
    }
}

impl JsonConvert for f64 {
    fn from_json(value: Json) -> Result<Self, ConfError> {
        match value {
            Json::Int(number) => Ok(number as f64),
            Json::Float(number) => Ok(number),
            Json::Bool(value) => Ok(if value { 1.0 } else { 0.0 }),
            Json::Str(text) => text.trim().parse::<f64>().map_err(|_| {
                ConfError::Convert(format!("could not convert string to float: '{text}'"))
            }),
            other => Err(ConfError::Convert(format!(
                "float() argument must be a string or a real number, not '{}'",
                other.type_name()
            ))),
        }
    }

    fn to_json(&self) -> Json {
        Json::Float(*self)
    }
}

impl JsonConvert for i64 {
    fn from_json(value: Json) -> Result<Self, ConfError> {
        match value {
            Json::Int(number) => i64::try_from(number)
                .map_err(|_| ConfError::Convert("integer out of range".to_string())),
            Json::Float(number) => Ok(number.trunc() as i64),
            Json::Bool(value) => Ok(if value { 1 } else { 0 }),
            Json::Str(text) => text
                .trim()
                .parse::<i64>()
                .map_err(|_| ConfError::Convert(format!("invalid literal for int(): '{text}'"))),
            other => Err(ConfError::Convert(format!(
                "int() argument must be a string or a number, not '{}'",
                other.type_name()
            ))),
        }
    }

    fn to_json(&self) -> Json {
        Json::Int(*self as i128)
    }
}

impl JsonConvert for usize {
    fn from_json(value: Json) -> Result<Self, ConfError> {
        let number = i64::from_json(value)?;
        usize::try_from(number).map_err(|_| ConfError::Convert("negative integer".to_string()))
    }

    fn to_json(&self) -> Json {
        Json::Int(*self as i128)
    }
}

impl<C: ConfSpec> JsonConvert for JsonConf<C> {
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
        JsonConf::from_map(&object)
    }

    fn to_json(&self) -> Json {
        JsonConf::to_json(self)
    }
}

impl<S: DataClassSpec> JsonConvert for DataObject<S> {
    fn from_json(value: Json) -> Result<Self, ConfError> {
        DataObject::from_json(value)
    }

    fn to_json(&self) -> Json {
        DataObject::to_json(self)
    }
}

impl JsonConvert for IndexMap<String, Json> {
    fn from_json(value: Json) -> Result<Self, ConfError> {
        match value {
            Json::Object(object) => Ok(object),
            other => Err(ConfError::Convert(format!(
                "expected an object, got {}",
                other.type_name()
            ))),
        }
    }

    fn to_json(&self) -> Json {
        Json::Object(self.clone())
    }
}

/// Python truthiness for JSON-compatible values.
pub fn py_truthy(value: &Json) -> bool {
    match value {
        Json::Null => false,
        Json::Bool(value) => *value,
        Json::Int(value) => *value != 0,
        Json::Float(value) => *value != 0.0,
        Json::Str(value) => !value.is_empty(),
        Json::Array(value) => !value.is_empty(),
        Json::Object(value) => !value.is_empty(),
    }
}

/// Python `str(float)` (as opposed to `json.dumps`, which uses `repr`).
pub fn format_str_float_py(value: f64) -> String {
    if value.is_nan() {
        return "nan".to_string();
    }
    if value.is_infinite() {
        return if value.is_sign_negative() {
            "-inf".to_string()
        } else {
            "inf".to_string()
        };
    }
    json::format_float_py(value)
}

/// Python `str(value)` for JSON-compatible values.
pub fn py_str(value: &Json) -> String {
    match value {
        Json::Null => "None".to_string(),
        Json::Bool(true) => "True".to_string(),
        Json::Bool(false) => "False".to_string(),
        Json::Int(number) => number.to_string(),
        Json::Float(number) => format_str_float_py(*number),
        Json::Str(text) => text.clone(),
        Json::Array(items) => {
            let rendered: Vec<String> = items.iter().map(py_repr).collect();
            format!("[{}]", rendered.join(", "))
        }
        Json::Object(object) => {
            let rendered: Vec<String> = object
                .iter()
                .map(|(key, value)| {
                    format!("{}: {}", py_repr(&Json::Str(key.clone())), py_repr(value))
                })
                .collect();
            format!("{{{}}}", rendered.join(", "))
        }
    }
}

/// Python `repr(value)` (close enough for the strings we need in logs/tests).
pub fn py_repr(value: &Json) -> String {
    match value {
        Json::Null => "None".to_string(),
        Json::Bool(true) => "True".to_string(),
        Json::Bool(false) => "False".to_string(),
        Json::Int(number) => number.to_string(),
        Json::Float(number) => format_str_float_py(*number),
        Json::Str(text) => format!("'{}'", text.replace('\\', "\\\\").replace('\'', "\\'")),
        other => py_str(other),
    }
}

/// Python `int(value)` for a JSON-compatible value, used by legacy migrations.
pub fn py_int(value: &Json) -> Option<i128> {
    match value {
        Json::Int(number) => Some(*number),
        Json::Float(number) => Some(number.trunc() as i128),
        Json::Bool(value) => Some(if *value { 1 } else { 0 }),
        Json::Str(text) => text.trim().parse::<i128>().ok(),
        _ => None,
    }
}

/// Spec for a `BaseDataClass` subclass: class defaults plus custom `__setitem__`.
pub trait DataClassSpec: 'static {
    fn defaults() -> IndexMap<String, Json> {
        IndexMap::new()
    }

    /// Whether `key` can be stored without shadowing a class member.
    fn accepts_key(key: &str) -> bool {
        !Self::reserved_key(key)
    }

    fn reserved_key(_key: &str) -> bool {
        false
    }

    /// Mirrors `__setitem__`. Returning an error leaves the map unchanged for that key.
    fn set_item(
        data: &mut IndexMap<String, Json>,
        key: &str,
        value: Json,
    ) -> Result<(), ConfError> {
        if !Self::accepts_key(key) {
            return Err(ConfError::Key(key.to_string()));
        }
        data.insert(key.to_string(), value);
        Ok(())
    }
}

/// Dynamic attribute-dict object with class defaults, mirroring `BaseDataClass`.
pub struct DataObject<S: DataClassSpec> {
    pub data: IndexMap<String, Json>,
    _marker: PhantomData<S>,
}

impl<S: DataClassSpec> Clone for DataObject<S> {
    fn clone(&self) -> Self {
        Self {
            data: self.data.clone(),
            _marker: PhantomData,
        }
    }
}

impl<S: DataClassSpec> fmt::Debug for DataObject<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("DataObject").field(&self.data).finish()
    }
}

impl<S: DataClassSpec> PartialEq for DataObject<S> {
    fn eq(&self, other: &Self) -> bool {
        self.data == other.data
    }
}

impl<S: DataClassSpec> Default for DataObject<S> {
    fn default() -> Self {
        Self::new()
    }
}

impl<S: DataClassSpec> DataObject<S> {
    pub fn new() -> Self {
        Self {
            data: S::defaults(),
            _marker: PhantomData,
        }
    }

    pub fn from_map(map: IndexMap<String, Json>) -> Result<Self, ConfError> {
        let mut object = Self::new();
        object.update_map(&map)?;
        Ok(object)
    }

    pub fn from_json(value: Json) -> Result<Self, ConfError> {
        match value {
            Json::Object(map) => Self::from_map(map),
            other => Err(ConfError::Convert(format!(
                "expected an object, got {}",
                other.type_name()
            ))),
        }
    }

    pub fn clear(&mut self) {
        self.data = S::defaults();
    }

    pub fn update_map(&mut self, map: &IndexMap<String, Json>) -> Result<(), ConfError> {
        for (key, value) in map {
            S::set_item(&mut self.data, key, value.clone())?;
        }
        Ok(())
    }

    pub fn set(&mut self, key: &str, value: Json) -> Result<(), ConfError> {
        S::set_item(&mut self.data, key, value)
    }

    pub fn set_str(&mut self, key: &str, value: impl Into<String>) -> Result<(), ConfError> {
        self.set(key, Json::Str(value.into()))
    }

    pub fn set_bool(&mut self, key: &str, value: bool) -> Result<(), ConfError> {
        self.set(key, Json::Bool(value))
    }

    pub fn set_int(&mut self, key: &str, value: i64) -> Result<(), ConfError> {
        self.set(key, Json::Int(value as i128))
    }

    pub fn set_float(&mut self, key: &str, value: f64) -> Result<(), ConfError> {
        self.set(key, Json::Float(value))
    }

    pub fn get(&self, key: &str) -> Option<&Json> {
        self.data.get(key)
    }

    pub fn get_or(&self, key: &str, default: Json) -> Json {
        self.data.get(key).cloned().unwrap_or(default)
    }

    pub fn get_str(&self, key: &str) -> Option<String> {
        self.data.get(key).and_then(|value| match value {
            Json::Str(text) => Some(text.clone()),
            _ => None,
        })
    }

    pub fn get_str_or(&self, key: &str, default: &str) -> String {
        self.get_str(key).unwrap_or_else(|| default.to_string())
    }

    pub fn get_bool(&self, key: &str) -> Option<bool> {
        self.data.get(key).and_then(Json::as_bool)
    }

    pub fn get_bool_or(&self, key: &str, default: bool) -> bool {
        self.get_bool(key).unwrap_or(default)
    }

    pub fn get_i64(&self, key: &str) -> Option<i64> {
        self.data.get(key).and_then(Json::as_i64)
    }

    pub fn get_i64_or(&self, key: &str, default: i64) -> i64 {
        self.get_i64(key).unwrap_or(default)
    }

    pub fn get_f64(&self, key: &str) -> Option<f64> {
        self.data.get(key).and_then(Json::as_f64)
    }

    pub fn get_array(&self, key: &str) -> Option<&Vec<Json>> {
        self.data.get(key).and_then(Json::as_array)
    }

    pub fn get_object(&self, key: &str) -> Option<&IndexMap<String, Json>> {
        self.data.get(key).and_then(Json::as_object)
    }

    pub fn contains_key(&self, key: &str) -> bool {
        self.data.contains_key(key)
    }

    pub fn remove(&mut self, key: &str) -> Option<Json> {
        self.data.shift_remove(key)
    }

    pub fn to_json(&self) -> Json {
        Json::Object(self.data.clone())
    }

    pub fn accepts_key(key: &str) -> bool {
        S::accepts_key(key)
    }
}

/// Spec for `JsonConf` subclasses.
pub trait ConfSpec: 'static {
    fn defaults() -> IndexMap<String, Json> {
        IndexMap::new()
    }

    fn accepts_key(key: &str) -> bool {
        !Self::reserved_key(key)
    }

    fn reserved_key(_key: &str) -> bool {
        false
    }

    fn set_item(
        data: &mut IndexMap<String, Json>,
        key: &str,
        value: Json,
    ) -> Result<(), ConfError> {
        if !Self::accepts_key(key) {
            return Err(ConfError::Key(key.to_string()));
        }
        data.insert(key.to_string(), value);
        Ok(())
    }

    /// Whether a parse failure must be re-raised (ExtensionManifest does this).
    fn fatal_parse_error() -> bool {
        false
    }

    /// Hook run on every `load()`, after the cached instance has been populated.
    fn on_load(_path: &Path, _conf: &JsonConf<Self>)
    where
        Self: Sized,
    {
    }
}

struct ConfInner {
    data: IndexMap<String, Json>,
    sorted_cache: Option<Vec<String>>,
}

type SharedConf = Arc<Mutex<ConfInner>>;

fn conf_cache() -> &'static Mutex<HashMap<(TypeId, PathBuf), SharedConf>> {
    static CACHE: OnceLock<Mutex<HashMap<(TypeId, PathBuf), SharedConf>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// File-backed JSON config, mirroring `JsonConf`.
pub struct JsonConf<C: ConfSpec> {
    inner: SharedConf,
    path: Option<PathBuf>,
    _marker: PhantomData<C>,
}

impl<C: ConfSpec> Clone for JsonConf<C> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
            path: self.path.clone(),
            _marker: PhantomData,
        }
    }
}

impl<C: ConfSpec> fmt::Debug for JsonConf<C> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JsonConf")
            .field("path", &self.path)
            .field("data", &self.snapshot())
            .finish()
    }
}

impl<C: ConfSpec> JsonConf<C> {
    /// Construct an in-memory instance with class defaults (not tied to a file).
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(ConfInner {
                data: C::defaults(),
                sorted_cache: None,
            })),
            path: None,
            _marker: PhantomData,
        }
    }

    pub fn from_pairs(pairs: &[(&str, Json)]) -> Result<Self, ConfError> {
        let conf = Self::new();
        for (key, value) in pairs {
            conf.set(key, value.clone())?;
        }
        Ok(conf)
    }

    pub fn from_map(map: &IndexMap<String, Json>) -> Result<Self, ConfError> {
        let conf = Self::new();
        conf.update_map(map)?;
        Ok(conf)
    }

    fn populate(&self, file_path: &Path) -> Result<(), ConfError> {
        let loaded = match json::json_load_dict(file_path) {
            Ok(data) => data,
            Err(error) => {
                log::error!(
                    "Could not read {} - keeping the cached data: {}",
                    file_path.display(),
                    error
                );
                return Ok(());
            }
        };
        let mut parsed = C::defaults();
        for (key, value) in loaded {
            if let Err(error) = C::set_item(&mut parsed, &key, value) {
                log::error!(
                    "Could not parse {} - keeping the cached data: {}",
                    file_path.display(),
                    error
                );
                if C::fatal_parse_error() {
                    return Err(ConfError::Parse(format!(
                        "Could not parse {}: {}",
                        file_path.display(),
                        error
                    )));
                }
                return Ok(());
            }
        }
        let mut inner = self.inner.lock().unwrap();
        inner.data = parsed;
        inner.sorted_cache = None;
        Ok(())
    }

    fn load_cached(file_path: PathBuf, force: bool) -> Result<Self, ConfError> {
        let key = (TypeId::of::<C>(), json::resolve_path(&file_path));
        let existing = {
            let cache = conf_cache().lock().unwrap();
            cache.get(&key).cloned()
        };
        let (inner, created) = match existing {
            Some(inner) => (inner, false),
            None => {
                let inner: SharedConf = Arc::new(Mutex::new(ConfInner {
                    data: C::defaults(),
                    sorted_cache: None,
                }));
                let mut cache = conf_cache().lock().unwrap();
                let entry = cache
                    .entry(key.clone())
                    .or_insert_with(|| Arc::clone(&inner));
                (Arc::clone(entry), true)
            }
        };
        let conf = Self {
            inner,
            path: Some(file_path.clone()),
            _marker: PhantomData,
        };
        if created || force {
            if let Err(error) = conf.populate(&file_path) {
                // `_get_or_create_instance` raises before `lru_cache` stores the
                // instance, so a fatal parse error must not leave the cache entry
                // behind: the next load retries and raises again.
                if created {
                    conf_cache().lock().unwrap().remove(&key);
                }
                return Err(error);
            }
        }
        C::on_load(&file_path, &conf);
        Ok(conf)
    }

    /// `JsonConf.load(path)` — returns the cached instance without re-reading the file.
    pub fn load(file_path: impl AsRef<Path>) -> Self {
        match Self::load_cached(file_path.as_ref().to_path_buf(), false) {
            Ok(conf) => conf,
            Err(error) => {
                log::error!("Could not load {}: {}", file_path.as_ref().display(), error);
                Self::new()
            }
        }
    }

    /// `JsonConf.load(path, force=True)` — re-reads the file, preserving defaults and
    /// removing keys absent from the file.
    pub fn load_force(file_path: impl AsRef<Path>) -> Self {
        match Self::load_cached(file_path.as_ref().to_path_buf(), true) {
            Ok(conf) => conf,
            Err(error) => {
                log::error!("Could not load {}: {}", file_path.as_ref().display(), error);
                Self::new()
            }
        }
    }

    pub fn try_load(file_path: impl AsRef<Path>, force: bool) -> Result<Self, ConfError> {
        Self::load_cached(file_path.as_ref().to_path_buf(), force)
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    pub fn snapshot(&self) -> IndexMap<String, Json> {
        self.inner.lock().unwrap().data.clone()
    }

    pub fn clear(&self) {
        let mut inner = self.inner.lock().unwrap();
        inner.data = C::defaults();
        inner.sorted_cache = None;
    }

    pub fn set(&self, key: &str, value: Json) -> Result<(), ConfError> {
        let mut inner = self.inner.lock().unwrap();
        C::set_item(&mut inner.data, key, value)?;
        inner.sorted_cache = None;
        Ok(())
    }

    pub fn set_str(&self, key: &str, value: impl Into<String>) -> Result<(), ConfError> {
        self.set(key, Json::Str(value.into()))
    }

    pub fn set_bool(&self, key: &str, value: bool) -> Result<(), ConfError> {
        self.set(key, Json::Bool(value))
    }

    pub fn set_int(&self, key: &str, value: i64) -> Result<(), ConfError> {
        self.set(key, Json::Int(value as i128))
    }

    pub fn update_map(&self, map: &IndexMap<String, Json>) -> Result<(), ConfError> {
        let mut inner = self.inner.lock().unwrap();
        for (key, value) in map {
            C::set_item(&mut inner.data, key, value.clone())?;
        }
        inner.sorted_cache = None;
        Ok(())
    }

    pub fn update_pairs(&self, pairs: &[(&str, Json)]) -> Result<(), ConfError> {
        for (key, value) in pairs {
            self.set(key, value.clone())?;
        }
        Ok(())
    }

    pub fn get(&self, key: &str) -> Option<Json> {
        self.inner.lock().unwrap().data.get(key).cloned()
    }

    pub fn get_str(&self, key: &str) -> Option<String> {
        self.get(key).and_then(|value| match value {
            Json::Str(text) => Some(text),
            _ => None,
        })
    }

    pub fn get_str_or(&self, key: &str, default: &str) -> String {
        self.get_str(key).unwrap_or_else(|| default.to_string())
    }

    pub fn get_bool(&self, key: &str) -> Option<bool> {
        self.get(key).and_then(|value| value.as_bool())
    }

    pub fn get_bool_or(&self, key: &str, default: bool) -> bool {
        self.get_bool(key).unwrap_or(default)
    }

    pub fn get_i64(&self, key: &str) -> Option<i64> {
        self.get(key).and_then(|value| value.as_i64())
    }

    pub fn get_i64_or(&self, key: &str, default: i64) -> i64 {
        self.get_i64(key).unwrap_or(default)
    }

    pub fn get_f64(&self, key: &str) -> Option<f64> {
        self.get(key).and_then(|value| value.as_f64())
    }

    pub fn contains_key(&self, key: &str) -> bool {
        self.inner.lock().unwrap().data.contains_key(key)
    }

    pub fn remove(&self, key: &str) -> Option<Json> {
        let mut inner = self.inner.lock().unwrap();
        let value = inner.data.shift_remove(key);
        inner.sorted_cache = None;
        value
    }

    pub fn keys(&self) -> Vec<String> {
        self.inner.lock().unwrap().data.keys().cloned().collect()
    }

    pub fn len(&self) -> usize {
        self.inner.lock().unwrap().data.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn to_json(&self) -> Json {
        Json::Object(self.snapshot())
    }

    /// Save to the cached file path. `sort_keys` matches `JsonConf.save` (true).
    pub fn save(&self) -> bool {
        self.save_with_sort(true)
    }

    pub fn save_with_sort(&self, sort_keys: bool) -> bool {
        let Some(path) = &self.path else {
            log::error!(
                "Could not resolve file path for instance {}",
                std::any::type_name::<C>()
            );
            return false;
        };
        let data = json::strip_none(Json::Object(self.snapshot()));
        json::json_save(&data, path, Some(2), sort_keys)
    }

    pub fn save_updates(&self, pairs: &[(&str, Json)]) -> Result<bool, ConfError> {
        self.update_pairs(pairs)?;
        Ok(self.save())
    }

    pub fn save_map(&self, map: &IndexMap<String, Json>) -> Result<bool, ConfError> {
        self.update_map(map)?;
        Ok(self.save())
    }

    pub fn accepts_key(key: &str) -> bool {
        C::accepts_key(key)
    }
}

impl<C: ConfSpec> Default for JsonConf<C> {
    fn default() -> Self {
        Self::new()
    }
}

/// Spec for `JsonKeyValueConf` subclasses.
pub trait KeyValueSpec: 'static {
    type Value: JsonConvert;

    fn fatal_parse_error() -> bool {
        false
    }

    fn on_load(_path: &Path, _conf: &KeyValueConf<Self>)
    where
        Self: Sized,
    {
    }
}

struct KvInner {
    data: IndexMap<String, Json>,
    sorted_cache: Option<Vec<String>>,
}

type SharedKv = Arc<Mutex<KvInner>>;

fn kv_cache() -> &'static Mutex<HashMap<(TypeId, PathBuf), SharedKv>> {
    static CACHE: OnceLock<Mutex<HashMap<(TypeId, PathBuf), SharedKv>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// File-backed mapping config for JSON objects with arbitrary string keys,
/// mirroring `JsonKeyValueConf`.
pub struct KeyValueConf<C: KeyValueSpec> {
    inner: SharedKv,
    path: Option<PathBuf>,
    _marker: PhantomData<C>,
}

impl<C: KeyValueSpec> Clone for KeyValueConf<C> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
            path: self.path.clone(),
            _marker: PhantomData,
        }
    }
}

impl<C: KeyValueSpec> fmt::Debug for KeyValueConf<C> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KeyValueConf")
            .field("path", &self.path)
            .field("data", &self.entries_json())
            .finish()
    }
}

impl<C: KeyValueSpec> KeyValueConf<C> {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(KvInner {
                data: IndexMap::new(),
                sorted_cache: None,
            })),
            path: None,
            _marker: PhantomData,
        }
    }

    pub fn from_pairs(pairs: &[(&str, C::Value)]) -> Result<Self, ConfError> {
        let conf = Self::new();
        for (key, value) in pairs {
            conf.set(key, Some(value.clone()))?;
        }
        Ok(conf)
    }

    fn populate(&self, file_path: &Path) -> Result<(), ConfError> {
        let loaded = match json::json_load_dict(file_path) {
            Ok(data) => data,
            Err(error) => {
                log::error!(
                    "Could not read {} - keeping the cached data: {}",
                    file_path.display(),
                    error
                );
                return Ok(());
            }
        };
        let mut parsed = IndexMap::new();
        for (key, value) in loaded {
            match C::Value::from_json(value) {
                Ok(converted) => {
                    parsed.insert(key, converted.to_json());
                }
                Err(error) => {
                    log::error!(
                        "Could not parse {} - keeping the cached data: {}",
                        file_path.display(),
                        error
                    );
                    if C::fatal_parse_error() {
                        return Err(ConfError::Parse(format!(
                            "Could not parse {}: {}",
                            file_path.display(),
                            error
                        )));
                    }
                    return Ok(());
                }
            }
        }
        let mut inner = self.inner.lock().unwrap();
        inner.data = parsed;
        inner.sorted_cache = None;
        Ok(())
    }

    fn load_cached(file_path: PathBuf, force: bool) -> Result<Self, ConfError> {
        let key = (TypeId::of::<C>(), json::resolve_path(&file_path));
        let existing = {
            let cache = kv_cache().lock().unwrap();
            cache.get(&key).cloned()
        };
        let (inner, created) = match existing {
            Some(inner) => (inner, false),
            None => {
                let inner: SharedKv = Arc::new(Mutex::new(KvInner {
                    data: IndexMap::new(),
                    sorted_cache: None,
                }));
                let mut cache = kv_cache().lock().unwrap();
                let entry = cache
                    .entry(key.clone())
                    .or_insert_with(|| Arc::clone(&inner));
                (Arc::clone(entry), true)
            }
        };
        let conf = Self {
            inner,
            path: Some(file_path.clone()),
            _marker: PhantomData,
        };
        if created || force {
            if let Err(error) = conf.populate(&file_path) {
                // `_get_or_create_instance` raises before `lru_cache` stores the
                // instance, so a fatal parse error must not leave the cache entry
                // behind: the next load retries and raises again.
                if created {
                    conf_cache().lock().unwrap().remove(&key);
                }
                return Err(error);
            }
        }
        C::on_load(&file_path, &conf);
        Ok(conf)
    }

    pub fn load(file_path: impl AsRef<Path>) -> Self {
        match Self::load_cached(file_path.as_ref().to_path_buf(), false) {
            Ok(conf) => conf,
            Err(error) => {
                log::error!("Could not load {}: {}", file_path.as_ref().display(), error);
                Self::new()
            }
        }
    }

    pub fn load_force(file_path: impl AsRef<Path>) -> Self {
        match Self::load_cached(file_path.as_ref().to_path_buf(), true) {
            Ok(conf) => conf,
            Err(error) => {
                log::error!("Could not load {}: {}", file_path.as_ref().display(), error);
                Self::new()
            }
        }
    }

    pub fn try_load(file_path: impl AsRef<Path>, force: bool) -> Result<Self, ConfError> {
        Self::load_cached(file_path.as_ref().to_path_buf(), force)
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    pub fn clear(&self) {
        let mut inner = self.inner.lock().unwrap();
        inner.data.clear();
        inner.sorted_cache = None;
    }

    pub fn get(&self, key: &str) -> Option<C::Value> {
        let raw = self.inner.lock().unwrap().data.get(key).cloned()?;
        C::Value::from_json(raw).ok()
    }

    pub fn get_json(&self, key: &str) -> Option<Json> {
        self.inner.lock().unwrap().data.get(key).cloned()
    }

    /// Set a key; `None` deletes it, matching `JsonKeyValueConf.__setitem__`.
    pub fn set(&self, key: &str, value: Option<C::Value>) -> Result<(), ConfError> {
        let mut inner = self.inner.lock().unwrap();
        match value {
            None => {
                inner.data.shift_remove(key);
            }
            Some(value) => {
                inner.data.insert(key.to_string(), value.to_json());
            }
        }
        inner.sorted_cache = None;
        Ok(())
    }

    pub fn set_json(&self, key: &str, value: Option<Json>) -> Result<(), ConfError> {
        let mut inner = self.inner.lock().unwrap();
        match value {
            None => {
                inner.data.shift_remove(key);
            }
            Some(value) => {
                let converted = C::Value::from_json(value)?;
                inner.data.insert(key.to_string(), converted.to_json());
            }
        }
        inner.sorted_cache = None;
        Ok(())
    }

    pub fn remove(&self, key: &str) -> Option<Json> {
        let mut inner = self.inner.lock().unwrap();
        let value = inner.data.shift_remove(key);
        inner.sorted_cache = None;
        value
    }

    pub fn contains_key(&self, key: &str) -> bool {
        self.inner.lock().unwrap().data.contains_key(key)
    }

    pub fn len(&self) -> usize {
        self.inner.lock().unwrap().data.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn keys(&self) -> Vec<String> {
        self.inner.lock().unwrap().data.keys().cloned().collect()
    }

    pub fn entries_json(&self) -> IndexMap<String, Json> {
        self.inner.lock().unwrap().data.clone()
    }

    pub fn values(&self) -> Vec<C::Value> {
        let entries = self.entries_json();
        entries
            .into_values()
            .filter_map(|value| C::Value::from_json(value).ok())
            .collect()
    }

    pub fn iter(&self) -> Vec<(String, C::Value)> {
        let entries = self.entries_json();
        entries
            .into_iter()
            .filter_map(|(key, value)| C::Value::from_json(value).ok().map(|value| (key, value)))
            .collect()
    }

    pub fn update_map(&self, map: &IndexMap<String, Json>) -> Result<(), ConfError> {
        let mut inner = self.inner.lock().unwrap();
        for (key, value) in map {
            let converted = C::Value::from_json(value.clone())?;
            inner.data.insert(key.clone(), converted.to_json());
        }
        inner.sorted_cache = None;
        Ok(())
    }

    pub fn to_json(&self) -> Json {
        Json::Object(self.entries_json())
    }

    /// Sorted keys (descending by numeric value), cached on the shared instance.
    pub fn sorted_keys_by_float_desc(&self) -> Vec<String> {
        let mut inner = self.inner.lock().unwrap();
        if let Some(cache) = &inner.sorted_cache {
            return cache.clone();
        }
        let mut keys: Vec<(String, f64)> = inner
            .data
            .iter()
            .map(|(key, value)| (key.clone(), value.as_f64().unwrap_or(0.0)))
            .collect();
        keys.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        let result: Vec<String> = keys.into_iter().map(|(key, _)| key).collect();
        inner.sorted_cache = Some(result.clone());
        result
    }

    pub fn save(&self) -> bool {
        let Some(path) = &self.path else {
            log::error!(
                "Could not resolve file path for instance {}",
                std::any::type_name::<C>()
            );
            return false;
        };
        let data = json::strip_none(Json::Object(self.entries_json()));
        json::json_save(&data, path, Some(2), false)
    }

    pub fn save_map(&self, map: &IndexMap<String, Json>) -> Result<bool, ConfError> {
        self.update_map(map)?;
        Ok(self.save())
    }
}

impl<C: KeyValueSpec> Default for KeyValueConf<C> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn temp_dir(name: &str) -> PathBuf {
        let id = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "ulauncher-rs-data-{}-{}-{name}",
            std::process::id(),
            id
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    struct PlainConf;
    impl ConfSpec for PlainConf {}

    struct DefaultsConf;
    impl ConfSpec for DefaultsConf {
        fn defaults() -> IndexMap<String, Json> {
            let mut map = IndexMap::new();
            map.insert("b".to_string(), Json::Int(1));
            map.insert("a".to_string(), Json::Int(2));
            map
        }
        fn reserved_key(key: &str) -> bool {
            key == "get"
        }
    }

    #[test]
    fn json_conf_attr_methods_and_comparison() {
        let jc: JsonConf<PlainConf> = JsonConf::new();
        assert!(jc.get("a").is_none());
        jc.set("a", Json::Bool(false)).unwrap();
        assert_eq!(jc.get("a"), Some(Json::Bool(false)));
        jc.set("a", Json::Int(1)).unwrap();
        jc.update_map(
            &[
                ("b".to_string(), Json::Int(2)),
                ("c".to_string(), Json::Int(3)),
            ]
            .into_iter()
            .collect(),
        )
        .unwrap();
        jc.set("d", Json::Int(4)).unwrap();
        let expected: JsonConf<PlainConf> = JsonConf::from_pairs(&[
            ("a", Json::Int(1)),
            ("b", Json::Int(2)),
            ("c", Json::Int(3)),
            ("d", Json::Int(4)),
        ])
        .unwrap();
        assert_eq!(jc.snapshot(), expected.snapshot());
        let other: JsonConf<PlainConf> =
            JsonConf::from_pairs(&[("a", Json::Int(1)), ("b", Json::Int(2))]).unwrap();
        assert_ne!(jc.snapshot(), other.snapshot());
    }

    #[test]
    fn json_conf_save_and_cache() {
        let dir = temp_dir("jsonconf");
        let file = dir.join("jsonconf.json");
        let jc: JsonConf<PlainConf> = JsonConf::load(&file);
        jc.set("asdf", Json::Str("xyz".to_string())).unwrap();
        assert!(jc.save());
        assert_eq!(
            json::json_load_dict(&file).unwrap().get("asdf"),
            Some(&Json::Str("xyz".to_string()))
        );

        jc.update_pairs(&[("asdf", Json::Str("zyx".to_string()))])
            .unwrap();
        assert!(jc.save());
        assert_eq!(
            json::json_load_dict(&file).unwrap().get("asdf"),
            Some(&Json::Str("zyx".to_string()))
        );

        let same: JsonConf<PlainConf> = JsonConf::load(&file);
        assert_eq!(same.get("asdf"), Some(Json::Str("zyx".to_string())));
    }

    #[test]
    fn json_conf_load_is_lazy_and_force_reloads() {
        let dir = temp_dir("jsonconf-lazy");
        let file = dir.join("jsonconf.json");
        json::json_save(
            &Json::Object([("a".to_string(), Json::Int(1))].into_iter().collect()),
            &file,
            Some(2),
            false,
        );
        let jc: JsonConf<PlainConf> = JsonConf::load(&file);
        assert_eq!(jc.get("a"), Some(Json::Int(1)));

        json::json_save(
            &Json::Object([("a".to_string(), Json::Int(2))].into_iter().collect()),
            &file,
            Some(2),
            false,
        );
        let again: JsonConf<PlainConf> = JsonConf::load(&file);
        assert_eq!(again.get("a"), Some(Json::Int(1)));

        JsonConf::<PlainConf>::load_force(&file);
        assert_eq!(again.get("a"), Some(Json::Int(2)));
    }

    struct DefaultKeyConf;
    impl ConfSpec for DefaultKeyConf {
        fn defaults() -> IndexMap<String, Json> {
            let mut map = IndexMap::new();
            map.insert("default_key".to_string(), Json::Str("default".to_string()));
            map
        }
    }

    #[test]
    fn json_conf_force_removes_deleted_keys_and_keeps_defaults() {
        let dir = temp_dir("jsonconf-force-defaults");
        let file = dir.join("jsonconf.json");
        json::json_save(
            &Json::Object(
                [
                    ("a".to_string(), Json::Int(1)),
                    ("b".to_string(), Json::Int(2)),
                ]
                .into_iter()
                .collect(),
            ),
            &file,
            Some(2),
            false,
        );
        let jc: JsonConf<DefaultKeyConf> = JsonConf::load(&file);
        assert_eq!(jc.get("a"), Some(Json::Int(1)));
        assert_eq!(jc.get("b"), Some(Json::Int(2)));
        assert_eq!(jc.get_str("default_key").as_deref(), Some("default"));

        json::json_save(
            &Json::Object([("a".to_string(), Json::Int(3))].into_iter().collect()),
            &file,
            Some(2),
            false,
        );
        JsonConf::<DefaultKeyConf>::load_force(&file);
        assert_eq!(jc.get("a"), Some(Json::Int(3)));
        assert!(!jc.contains_key("b"));
        assert_eq!(jc.get_str("default_key").as_deref(), Some("default"));
    }

    #[test]
    fn json_conf_cannot_override_methods() {
        let jc: JsonConf<DefaultsConf> = JsonConf::new();
        assert!(matches!(
            jc.set("get", Json::Int(1)),
            Err(ConfError::Key(_))
        ));
    }

    #[test]
    fn json_conf_inheritance_defaults_and_key_order() {
        let dir = temp_dir("jsonconf-inheritance");
        let file = dir.join("key-order.json");
        let jc: JsonConf<DefaultsConf> = JsonConf::load(&file);
        assert!(jc.save());
        let keys: Vec<String> = json::json_load_dict(&file)
            .unwrap()
            .keys()
            .cloned()
            .collect();
        assert_eq!(keys, vec!["a", "b"]);
    }

    struct RecordSpec;
    impl ConfSpec for RecordSpec {
        fn defaults() -> IndexMap<String, Json> {
            let mut map = IndexMap::new();
            map.insert("value".to_string(), Json::Str(String::new()));
            map
        }
    }
    type Record = JsonConf<RecordSpec>;

    struct RecordKv;
    impl KeyValueSpec for RecordKv {
        type Value = Record;
    }

    struct StrKv;
    impl KeyValueSpec for StrKv {
        type Value = String;
    }

    struct FloatKv;
    impl KeyValueSpec for FloatKv {
        type Value = f64;
    }

    #[test]
    fn kv_conf_save_and_insertion_order() {
        let dir = temp_dir("kvconf");
        let file = dir.join("kvconf.json");
        let store: KeyValueConf<StrKv> = KeyValueConf::load(&file);
        store.set("z", Some("last".to_string())).unwrap();
        store.set("a", Some("first".to_string())).unwrap();
        assert!(store.save());
        assert_eq!(
            fs::read_to_string(&file).unwrap(),
            "{\n  \"z\": \"last\",\n  \"a\": \"first\"\n}"
        );
    }

    #[test]
    fn kv_conf_none_deletes_key() {
        let store: KeyValueConf<StrKv> =
            KeyValueConf::from_pairs(&[("custom", "value".to_string())]).unwrap();
        assert!(store.contains_key("custom"));
        store.set("custom", None).unwrap();
        assert!(!store.contains_key("custom"));
        store.set("custom", None).unwrap();
    }

    #[test]
    fn kv_conf_value_coercion_and_instances() {
        let dir = temp_dir("kvconf-coerce");
        let file = dir.join("kvconf.json");
        let store: KeyValueConf<RecordKv> = KeyValueConf::load(&file);
        store
            .set_json(
                "one",
                Some(Json::Object(
                    [("value".to_string(), Json::Str("1".to_string()))]
                        .into_iter()
                        .collect(),
                )),
            )
            .unwrap();
        assert_eq!(
            store.get("one").unwrap().get_str("value").as_deref(),
            Some("1")
        );
        assert!(store.save());
        assert_eq!(
            json::json_load_dict(&file).unwrap().get("one"),
            Some(&Json::Object(
                [("value".to_string(), Json::Str("1".to_string()))]
                    .into_iter()
                    .collect()
            ))
        );
    }

    #[test]
    fn kv_conf_float_coercion_and_sorted_keys() {
        let dir = temp_dir("kvconf-float");
        let file = dir.join("rankings.json");
        let rankings: KeyValueConf<FloatKv> = KeyValueConf::load(&file);
        rankings.set("a.desktop", Some(2.0)).unwrap();
        rankings.set("b.desktop", Some(5.0)).unwrap();
        rankings.set("c.desktop", Some(1.0)).unwrap();
        assert_eq!(
            rankings.sorted_keys_by_float_desc(),
            vec!["b.desktop", "a.desktop", "c.desktop"]
        );
    }

    #[test]
    fn kv_conf_load_force_removes_deleted_keys() {
        let dir = temp_dir("kvconf-force");
        let file = dir.join("kvconf.json");
        json::json_save(
            &Json::Object(
                [
                    ("a".to_string(), Json::Int(1)),
                    ("b".to_string(), Json::Int(2)),
                ]
                .into_iter()
                .collect(),
            ),
            &file,
            Some(2),
            false,
        );
        let store: KeyValueConf<StrKv> = KeyValueConf::load(&file);
        assert_eq!(store.get("a").as_deref(), Some("1"));
        assert_eq!(store.get("b").as_deref(), Some("2"));

        json::json_save(
            &Json::Object([("a".to_string(), Json::Int(3))].into_iter().collect()),
            &file,
            Some(2),
            false,
        );
        KeyValueConf::<StrKv>::load_force(&file);
        assert_eq!(store.get("a").as_deref(), Some("3"));
        assert!(!store.contains_key("b"));
    }

    #[test]
    fn data_object_defaults_are_cloned_and_methods_are_reserved() {
        struct SubSpec;
        impl DataClassSpec for SubSpec {
            fn defaults() -> IndexMap<String, Json> {
                let mut map = IndexMap::new();
                map.insert("subdict".to_string(), Json::object());
                map
            }
            fn reserved_key(key: &str) -> bool {
                key == "get"
            }
        }
        let mut first: DataObject<SubSpec> = DataObject::new();
        first
            .set(
                "subdict",
                Json::Object(
                    [("k".to_string(), Json::Str("v".to_string()))]
                        .into_iter()
                        .collect(),
                ),
            )
            .unwrap();
        let second: DataObject<SubSpec> = DataObject::new();
        assert!(second.get_object("subdict").unwrap().is_empty());
        assert_eq!(
            first.get_object("subdict").unwrap().get("k"),
            Some(&Json::Str("v".to_string()))
        );
        assert!(matches!(
            first.set("get", Json::Int(1)),
            Err(ConfError::Key(_))
        ));
    }
}
