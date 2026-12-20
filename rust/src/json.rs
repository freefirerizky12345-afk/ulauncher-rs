//! JSON handling matching Python's `json` module plus Ulauncher's file helpers.
//!
//! Python distinguishes integers from floats and supports the non-standard `NaN` /
//! `Infinity` tokens in both directions, so `serde_json::Value` is not a suitable
//! representation. `Json` mirrors Python's JSON-compatible values instead.

use std::fmt;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};

use indexmap::IndexMap;

#[derive(Debug, Clone)]
pub enum Json {
    Null,
    Bool(bool),
    Int(i128),
    Float(f64),
    Str(String),
    Array(Vec<Json>),
    Object(IndexMap<String, Json>),
}

impl PartialEq for Json {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Json::Null, Json::Null) => true,
            (Json::Bool(a), Json::Bool(b)) => a == b,
            (Json::Int(a), Json::Int(b)) => a == b,
            // Python treats 1 == 1.0 as true, but JSON round-tripping should preserve
            // the distinction where it matters. For parity in the data layer we keep
            // numeric equality compatible with Python.
            (Json::Int(a), Json::Float(b)) | (Json::Float(b), Json::Int(a)) => (*a as f64) == *b,
            (Json::Float(a), Json::Float(b)) => a == b,
            (Json::Str(a), Json::Str(b)) => a == b,
            (Json::Array(a), Json::Array(b)) => a == b,
            (Json::Object(a), Json::Object(b)) => {
                a.len() == b.len() && a.iter().all(|(k, v)| b.get(k) == Some(v))
            }
            _ => false,
        }
    }
}

impl Eq for Json {}

impl Default for Json {
    fn default() -> Self {
        Json::Null
    }
}

impl Json {
    pub fn object() -> Self {
        Json::Object(IndexMap::new())
    }

    pub fn array(items: Vec<Json>) -> Self {
        Json::Array(items)
    }

    pub fn is_null(&self) -> bool {
        matches!(self, Json::Null)
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Json::Bool(value) => Some(*value),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Json::Str(value) => Some(value),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Json::Int(value) => i64::try_from(*value).ok(),
            Json::Float(value) if value.fract() == 0.0 => Some(*value as i64),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Json::Int(value) => Some(*value as f64),
            Json::Float(value) => Some(*value),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&Vec<Json>> {
        match self {
            Json::Array(value) => Some(value),
            _ => None,
        }
    }

    pub fn as_array_mut(&mut self) -> Option<&mut Vec<Json>> {
        match self {
            Json::Array(value) => Some(value),
            _ => None,
        }
    }

    pub fn as_object(&self) -> Option<&IndexMap<String, Json>> {
        match self {
            Json::Object(value) => Some(value),
            _ => None,
        }
    }

    pub fn as_object_mut(&mut self) -> Option<&mut IndexMap<String, Json>> {
        match self {
            Json::Object(value) => Some(value),
            _ => None,
        }
    }

    pub fn get(&self, key: &str) -> Option<&Json> {
        self.as_object().and_then(|object| object.get(key))
    }

    pub fn get_mut(&mut self, key: &str) -> Option<&mut Json> {
        self.as_object_mut().and_then(|object| object.get_mut(key))
    }

    pub fn insert(&mut self, key: impl Into<String>, value: Json) -> Option<Json> {
        self.as_object_mut()
            .and_then(|object| object.insert(key.into(), value))
    }

    pub fn remove(&mut self, key: &str) -> Option<Json> {
        self.as_object_mut()
            .and_then(|object| object.shift_remove(key))
    }

    pub fn contains_key(&self, key: &str) -> bool {
        self.as_object()
            .is_some_and(|object| object.contains_key(key))
    }

    pub fn len(&self) -> usize {
        match self {
            Json::Array(items) => items.len(),
            Json::Object(map) => map.len(),
            Json::Str(value) => value.chars().count(),
            _ => 0,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn type_name(&self) -> &'static str {
        match self {
            Json::Null => "NoneType",
            Json::Bool(_) => "bool",
            Json::Int(_) => "int",
            Json::Float(_) => "float",
            Json::Str(_) => "str",
            Json::Array(_) => "list",
            Json::Object(_) => "dict",
        }
    }
}

impl From<bool> for Json {
    fn from(value: bool) -> Self {
        Json::Bool(value)
    }
}

impl From<i64> for Json {
    fn from(value: i64) -> Self {
        Json::Int(value as i128)
    }
}

impl From<i32> for Json {
    fn from(value: i32) -> Self {
        Json::Int(value as i128)
    }
}

impl From<usize> for Json {
    fn from(value: usize) -> Self {
        Json::Int(value as i128)
    }
}

impl From<f64> for Json {
    fn from(value: f64) -> Self {
        Json::Float(value)
    }
}

impl From<&str> for Json {
    fn from(value: &str) -> Self {
        Json::Str(value.to_string())
    }
}

impl From<String> for Json {
    fn from(value: String) -> Self {
        Json::Str(value)
    }
}

impl From<Vec<Json>> for Json {
    fn from(value: Vec<Json>) -> Self {
        Json::Array(value)
    }
}

impl From<IndexMap<String, Json>> for Json {
    fn from(value: IndexMap<String, Json>) -> Self {
        Json::Object(value)
    }
}

impl fmt::Display for Json {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&dumps_py(self, None, false, true))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsonParseError {
    pub message: String,
    pub position: usize,
}

impl fmt::Display for JsonParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} at character {}", self.message, self.position)
    }
}

impl std::error::Error for JsonParseError {}

/// Parse JSON like Python's `json.loads`, including `NaN`, `Infinity`, and
/// `-Infinity`. Object keys are kept in insertion order and duplicate keys keep
/// the position of their first occurrence with the last value, matching Python.
pub fn parse_py(input: &str) -> Result<Json, JsonParseError> {
    let chars: Vec<char> = input.chars().collect();
    let mut parser = Parser {
        chars: &chars,
        pos: 0,
    };
    parser.skip_whitespace();
    let value = parser.parse_value()?;
    parser.skip_whitespace();
    if parser.pos != parser.chars.len() {
        return Err(parser.error("Extra data"));
    }
    Ok(value)
}

/// `json.loads` with Ulauncher's `sanitize_json` object hook: null-valued keys
/// are dropped from every object, recursively. Nulls inside arrays are kept.
pub fn loads_sanitized(input: &str) -> Result<Json, JsonParseError> {
    let value = parse_py(input)?;
    Ok(sanitize_json(value))
}

pub fn sanitize_json(value: Json) -> Json {
    match value {
        Json::Object(object) => Json::Object(
            object
                .into_iter()
                .filter(|(_, value)| !value.is_null())
                .map(|(key, value)| (key, sanitize_json(value)))
                .collect(),
        ),
        Json::Array(items) => Json::Array(items.into_iter().map(sanitize_json).collect()),
        other => other,
    }
}

/// Recursively remove null values from objects and arrays, matching
/// `_strip_none` in `ulauncher/data/_file_cache.py`.
pub fn strip_none(value: Json) -> Json {
    match value {
        Json::Object(object) => Json::Object(
            object
                .into_iter()
                .filter(|(_, value)| !value.is_null())
                .map(|(key, value)| (key, strip_none(value)))
                .collect(),
        ),
        Json::Array(items) => Json::Array(
            items
                .into_iter()
                .filter(|value| !value.is_null())
                .map(strip_none)
                .collect(),
        ),
        other => other,
    }
}

struct Parser<'a> {
    chars: &'a [char],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn error(&self, message: &str) -> JsonParseError {
        JsonParseError {
            message: message.to_string(),
            position: self.pos,
        }
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn next(&mut self) -> Option<char> {
        let value = self.peek();
        if value.is_some() {
            self.pos += 1;
        }
        value
    }

    fn skip_whitespace(&mut self) {
        while matches!(self.peek(), Some(' ' | '\t' | '\n' | '\r')) {
            self.pos += 1;
        }
    }

    fn expect_literal(&mut self, literal: &str) -> Result<(), JsonParseError> {
        for expected in literal.chars() {
            if self.next() != Some(expected) {
                return Err(self.error("Expecting value"));
            }
        }
        Ok(())
    }

    fn starts_with(&self, literal: &str) -> bool {
        literal
            .chars()
            .enumerate()
            .all(|(offset, ch)| self.chars.get(self.pos + offset) == Some(&ch))
    }

    fn parse_value(&mut self) -> Result<Json, JsonParseError> {
        self.skip_whitespace();
        match self.peek() {
            Some('{') => self.parse_object(),
            Some('[') => self.parse_array(),
            Some('"') => self.parse_string().map(Json::Str),
            Some('t') => {
                self.expect_literal("true")?;
                Ok(Json::Bool(true))
            }
            Some('f') => {
                self.expect_literal("false")?;
                Ok(Json::Bool(false))
            }
            Some('n') => {
                self.expect_literal("null")?;
                Ok(Json::Null)
            }
            Some('N') => {
                self.expect_literal("NaN")?;
                Ok(Json::Float(f64::NAN))
            }
            Some('I') => {
                self.expect_literal("Infinity")?;
                Ok(Json::Float(f64::INFINITY))
            }
            Some('-') => {
                if self.starts_with("-Infinity") {
                    self.pos += "-Infinity".chars().count();
                    Ok(Json::Float(f64::NEG_INFINITY))
                } else {
                    self.parse_number()
                }
            }
            Some(ch) if ch.is_ascii_digit() => self.parse_number(),
            Some(_) => Err(self.error("Expecting value")),
            None => Err(self.error("Expecting value")),
        }
    }

    fn parse_object(&mut self) -> Result<Json, JsonParseError> {
        self.next(); // {
        self.skip_whitespace();
        let mut object = IndexMap::new();
        if self.peek() == Some('}') {
            self.next();
            return Ok(Json::Object(object));
        }
        loop {
            self.skip_whitespace();
            if self.peek() != Some('"') {
                return Err(self.error("Expecting property name enclosed in double quotes"));
            }
            let key = self.parse_string()?;
            self.skip_whitespace();
            if self.next() != Some(':') {
                return Err(self.error("Expecting ':' delimiter"));
            }
            let value = self.parse_value()?;
            object.insert(key, value);
            self.skip_whitespace();
            match self.next() {
                Some(',') => continue,
                Some('}') => break,
                _ => return Err(self.error("Expecting ',' delimiter")),
            }
        }
        Ok(Json::Object(object))
    }

    fn parse_array(&mut self) -> Result<Json, JsonParseError> {
        self.next(); // [
        self.skip_whitespace();
        let mut items = Vec::new();
        if self.peek() == Some(']') {
            self.next();
            return Ok(Json::Array(items));
        }
        loop {
            items.push(self.parse_value()?);
            self.skip_whitespace();
            match self.next() {
                Some(',') => continue,
                Some(']') => break,
                _ => return Err(self.error("Expecting ',' delimiter")),
            }
        }
        Ok(Json::Array(items))
    }

    fn parse_string(&mut self) -> Result<String, JsonParseError> {
        self.next(); // opening quote
        let mut output = String::new();
        loop {
            let Some(ch) = self.next() else {
                return Err(self.error("Unterminated string starting at"));
            };
            match ch {
                '"' => return Ok(output),
                '\\' => {
                    let Some(escape) = self.next() else {
                        return Err(self.error("Invalid \\escape"));
                    };
                    match escape {
                        '"' => output.push('"'),
                        '\\' => output.push('\\'),
                        '/' => output.push('/'),
                        'b' => output.push('\u{0008}'),
                        'f' => output.push('\u{000c}'),
                        'n' => output.push('\n'),
                        'r' => output.push('\r'),
                        't' => output.push('\t'),
                        'u' => {
                            let first = self.parse_hex4()?;
                            let code = if (0xD800..=0xDBFF).contains(&first) {
                                if self.peek() == Some('\\')
                                    && self.chars.get(self.pos + 1) == Some(&'u')
                                {
                                    self.pos += 2;
                                    let second = self.parse_hex4()?;
                                    if (0xDC00..=0xDFFF).contains(&second) {
                                        0x10000
                                            + (((first as u32) - 0xD800) << 10)
                                            + ((second as u32) - 0xDC00)
                                    } else {
                                        return Err(self.error("Invalid \\uXXXX escape"));
                                    }
                                } else {
                                    return Err(self.error("Invalid \\uXXXX escape"));
                                }
                            } else if (0xDC00..=0xDFFF).contains(&first) {
                                return Err(self.error("Invalid \\uXXXX escape"));
                            } else {
                                first as u32
                            };
                            let Some(decoded) = char::from_u32(code) else {
                                return Err(self.error("Invalid \\uXXXX escape"));
                            };
                            output.push(decoded);
                        }
                        _ => return Err(self.error("Invalid \\escape")),
                    }
                }
                ch if (ch as u32) < 0x20 => {
                    return Err(self.error("Invalid control character at"));
                }
                other => output.push(other),
            }
        }
    }

    fn parse_hex4(&mut self) -> Result<u16, JsonParseError> {
        let mut value: u16 = 0;
        for _ in 0..4 {
            let Some(ch) = self.next() else {
                return Err(self.error("Invalid \\uXXXX escape"));
            };
            let digit = ch
                .to_digit(16)
                .ok_or_else(|| self.error("Invalid \\uXXXX escape"))?;
            value = (value << 4) | digit as u16;
        }
        Ok(value)
    }

    fn parse_number(&mut self) -> Result<Json, JsonParseError> {
        let start = self.pos;
        if self.peek() == Some('-') {
            self.next();
        }
        match self.peek() {
            Some('0') => {
                self.next();
                if self.peek().is_some_and(|ch| ch.is_ascii_digit()) {
                    return Err(self.error("Leading zeros are not permitted"));
                }
            }
            Some(ch) if ch.is_ascii_digit() => {
                while self.peek().is_some_and(|ch| ch.is_ascii_digit()) {
                    self.next();
                }
            }
            _ => return Err(self.error("Expecting value")),
        }

        let mut is_float = false;
        if self.peek() == Some('.') {
            is_float = true;
            self.next();
            if !self.peek().is_some_and(|ch| ch.is_ascii_digit()) {
                return Err(self.error("Expecting value"));
            }
            while self.peek().is_some_and(|ch| ch.is_ascii_digit()) {
                self.next();
            }
        }
        if matches!(self.peek(), Some('e' | 'E')) {
            is_float = true;
            self.next();
            if matches!(self.peek(), Some('+' | '-')) {
                self.next();
            }
            if !self.peek().is_some_and(|ch| ch.is_ascii_digit()) {
                return Err(self.error("Expecting value"));
            }
            while self.peek().is_some_and(|ch| ch.is_ascii_digit()) {
                self.next();
            }
        }

        let token: String = self.chars[start..self.pos].iter().collect();
        if is_float {
            token
                .parse::<f64>()
                .map(Json::Float)
                .map_err(|_| self.error("Invalid number"))
        } else {
            match token.parse::<i128>() {
                Ok(value) => Ok(Json::Int(value)),
                Err(_) => token
                    .parse::<f64>()
                    .map(Json::Float)
                    .map_err(|_| self.error("Invalid number")),
            }
        }
    }
}

/// Format an f64 like Python's `repr(float)` (which `json.dumps` uses).
pub fn format_float_py(value: f64) -> String {
    if value.is_nan() {
        return "NaN".to_string();
    }
    if value.is_infinite() {
        return if value.is_sign_negative() {
            "-Infinity".to_string()
        } else {
            "Infinity".to_string()
        };
    }

    // Rust's Debug formatting uses the shortest round-tripping decimal
    // representation, matching Python's repr digits and fixed/scientific
    // threshold. Only the exponent spelling differs (`1e16` vs `1e+16`).
    let mut rendered = format!("{value:?}");
    if let Some(exponent_index) = rendered.find('e') {
        let (mantissa, exponent_part) = rendered.split_at(exponent_index);
        let exponent = exponent_part[1..].parse::<i32>().unwrap_or(0);
        rendered = format!("{mantissa}e{exponent:+03}");
    }
    rendered
}

fn escape_string(output: &mut String, value: &str, ensure_ascii: bool) {
    output.push('"');
    for ch in value.chars() {
        match ch {
            '"' => output.push_str("\\\""),
            '\\' => output.push_str("\\\\"),
            '\u{0008}' => output.push_str("\\b"),
            '\u{000c}' => output.push_str("\\f"),
            '\n' => output.push_str("\\n"),
            '\r' => output.push_str("\\r"),
            '\t' => output.push_str("\\t"),
            ch if (ch as u32) < 0x20 || (ensure_ascii && (ch as u32) >= 0x7f) => {
                let code = ch as u32;
                if code <= 0xFFFF {
                    output.push_str(&format!("\\u{code:04x}"));
                } else {
                    let adjusted = code - 0x10000;
                    let high = 0xD800 + (adjusted >> 10);
                    let low = 0xDC00 + (adjusted & 0x3FF);
                    output.push_str(&format!("\\u{high:04x}\\u{low:04x}"));
                }
            }
            ch => output.push(ch),
        }
    }
    output.push('"');
}

fn write_indent(output: &mut String, depth: usize, indent: usize) {
    for _ in 0..depth * indent {
        output.push(' ');
    }
}

fn dumps_inner(
    value: &Json,
    output: &mut String,
    depth: usize,
    indent: Option<usize>,
    sort_keys: bool,
    ensure_ascii: bool,
) {
    match value {
        Json::Null => output.push_str("null"),
        Json::Bool(true) => output.push_str("true"),
        Json::Bool(false) => output.push_str("false"),
        Json::Int(value) => output.push_str(&value.to_string()),
        Json::Float(value) => output.push_str(&format_float_py(*value)),
        Json::Str(value) => escape_string(output, value, ensure_ascii),
        Json::Array(items) => {
            if items.is_empty() {
                output.push_str("[]");
                return;
            }
            output.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    output.push(',');
                }
                if let Some(step) = indent {
                    output.push('\n');
                    write_indent(output, depth + 1, step);
                } else if index > 0 {
                    output.push(' ');
                }
                dumps_inner(item, output, depth + 1, indent, sort_keys, ensure_ascii);
            }
            if let Some(step) = indent {
                output.push('\n');
                write_indent(output, depth, step);
            }
            output.push(']');
        }
        Json::Object(object) => {
            if object.is_empty() {
                output.push_str("{}");
                return;
            }
            let mut entries: Vec<(&String, &Json)> = object.iter().collect();
            if sort_keys {
                entries.sort_by(|a, b| a.0.cmp(b.0));
            }
            output.push('{');
            for (index, (key, item)) in entries.into_iter().enumerate() {
                if index > 0 {
                    output.push(',');
                }
                if let Some(step) = indent {
                    output.push('\n');
                    write_indent(output, depth + 1, step);
                } else if index > 0 {
                    output.push(' ');
                }
                escape_string(output, key, ensure_ascii);
                output.push_str(": ");
                dumps_inner(item, output, depth + 1, indent, sort_keys, ensure_ascii);
            }
            if let Some(step) = indent {
                output.push('\n');
                write_indent(output, depth, step);
            }
            output.push('}');
        }
    }
}

/// Serialize like Python's `json.dumps` with `ensure_ascii=True` by default.
pub fn dumps_py(
    value: &Json,
    indent: Option<usize>,
    sort_keys: bool,
    ensure_ascii: bool,
) -> String {
    let mut output = String::new();
    dumps_inner(value, &mut output, 0, indent, sort_keys, ensure_ascii);
    output
}

/// Serialize with the default compact style used by `json.dumps(data)`.
pub fn dumps_compact(value: &Json) -> String {
    dumps_py(value, None, false, true)
}

/// Python's `Path.resolve()` equivalent. Existing paths are canonicalized
/// (resolving symlinks); missing paths are made absolute and lexically cleaned.
pub fn resolve_path(path: impl AsRef<Path>) -> PathBuf {
    let path = path.as_ref();
    if let Ok(canonical) = fs::canonicalize(path) {
        return canonical;
    }
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("/"))
            .join(path)
    };
    normalize_lexically(&absolute)
}

fn normalize_lexically(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized
}

fn now_local_isoformat() -> String {
    unsafe {
        let mut now: libc::timeval = std::mem::zeroed();
        if libc::gettimeofday(&mut now, std::ptr::null_mut()) != 0 {
            return "unknown".to_string();
        }
        let mut local: libc::tm = std::mem::zeroed();
        let seconds = now.tv_sec as libc::time_t;
        if libc::localtime_r(&seconds, &mut local).is_null() {
            return "unknown".to_string();
        }
        let base = format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
            local.tm_year + 1900,
            local.tm_mon + 1,
            local.tm_mday,
            local.tm_hour,
            local.tm_min,
            local.tm_sec
        );
        if now.tv_usec == 0 {
            base
        } else {
            format!("{base}.{:06}", now.tv_usec)
        }
    }
}

fn atomic_write_text(file_path: &Path, content: &str) -> io::Result<()> {
    let file_name = file_path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let tmp_path = file_path.with_file_name(format!(".{file_name}.{}.tmp", std::process::id()));
    let result = (|| -> io::Result<()> {
        fs::write(&tmp_path, content)?;
        if let Ok(metadata) = fs::metadata(file_path) {
            let mode = metadata.permissions().mode() & 0o777;
            fs::set_permissions(&tmp_path, fs::Permissions::from_mode(mode))?;
        }
        fs::rename(&tmp_path, file_path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    result
}

/// Load a JSON object from `path`, matching `json_load_dict`.
///
/// Missing files and files containing invalid JSON return an empty object;
/// invalid JSON is moved aside to `{path}.{iso}.backup`. Other I/O failures
/// are returned as errors so callers can keep their cached data.
pub fn json_load_dict(path: impl AsRef<Path>) -> io::Result<IndexMap<String, Json>> {
    let file_path = resolve_path(path);
    let content = match fs::read_to_string(&file_path) {
        Ok(content) => content,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(IndexMap::new()),
        Err(error) => return Err(error),
    };
    let trimmed = content.trim();
    let source = if trimmed.is_empty() { "{}" } else { trimmed };
    let parsed = match parse_py(source) {
        Ok(value) => value,
        Err(error) => {
            let backup_path = format!("{}.{}.backup", file_path.display(), now_local_isoformat());
            eprintln!(
                "Error opening JSON file \"{}\": {}",
                file_path.display(),
                error
            );
            eprintln!("Moving invalid JSON file to \"{backup_path}\"");
            if let Err(move_error) = fs::rename(&file_path, &backup_path) {
                eprintln!(
                    "Could not backup invalid JSON file \"{}\": {}",
                    file_path.display(),
                    move_error
                );
            }
            return Ok(IndexMap::new());
        }
    };
    match sanitize_json(parsed) {
        Json::Object(object) => Ok(object),
        other => {
            eprintln!(
                "Expected a JSON object in \"{}\", got {} - file ignored",
                file_path.display(),
                other.type_name()
            );
            Ok(IndexMap::new())
        }
    }
}

/// Save JSON to `path`, matching `json_save`. Returns whether it was written.
pub fn json_save(
    data: &Json,
    path: impl AsRef<Path>,
    indent: Option<usize>,
    sort_keys: bool,
) -> bool {
    let file_path = resolve_path(path);
    let result = (|| -> io::Result<()> {
        if let Some(parent) = file_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let stringified = dumps_py(data, indent, sort_keys, true);
        atomic_write_text(&file_path, &stringified)
    })();
    match result {
        Ok(()) => true,
        Err(error) => {
            eprintln!(
                "Could not write to JSON file \"{}\": {}",
                file_path.display(),
                error
            );
            false
        }
    }
}

/// Convenience wrapper for saving a JSON object with Ulauncher's defaults.
pub fn json_save_object(
    data: &IndexMap<String, Json>,
    path: impl AsRef<Path>,
    indent: Option<usize>,
    sort_keys: bool,
) -> bool {
    json_save(&Json::Object(data.clone()), path, indent, sort_keys)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obj(entries: &[(&str, Json)]) -> Json {
        let mut map = IndexMap::new();
        for (key, value) in entries {
            map.insert((*key).to_string(), value.clone());
        }
        Json::Object(map)
    }

    #[test]
    fn parses_and_serializes_python_json() {
        let parsed = parse_py(r#"{"b": 1, "a": [1, 2.5, null, true, false]}"#).unwrap();
        assert_eq!(parsed.get("b"), Some(&Json::Int(1)));
        assert_eq!(
            parsed.get("a"),
            Some(&Json::Array(vec![
                Json::Int(1),
                Json::Float(2.5),
                Json::Null,
                Json::Bool(true),
                Json::Bool(false),
            ]))
        );
        assert_eq!(
            dumps_py(&parsed, None, false, true),
            r#"{"b": 1, "a": [1, 2.5, null, true, false]}"#
        );
    }

    #[test]
    fn parses_nan_and_infinity() {
        assert!(matches!(parse_py("NaN").unwrap(), Json::Float(v) if v.is_nan()));
        assert_eq!(parse_py("Infinity").unwrap(), Json::Float(f64::INFINITY));
        assert_eq!(
            parse_py("-Infinity").unwrap(),
            Json::Float(f64::NEG_INFINITY)
        );
    }

    #[test]
    fn dumps_pretty_with_sort_keys_and_no_trailing_newline() {
        let value = obj(&[
            ("b", Json::Int(1)),
            (
                "a",
                Json::Array(vec![
                    Json::Int(1),
                    obj(&[("z", Json::Null), ("y", Json::Int(2))]),
                ]),
            ),
        ]);
        assert_eq!(
            dumps_py(&value, Some(2), true, true),
            "{\n  \"a\": [\n    1,\n    {\n      \"y\": 2,\n      \"z\": null\n    }\n  ],\n  \"b\": 1\n}"
        );
        assert_eq!(dumps_py(&Json::object(), Some(2), true, true), "{}");
        assert_eq!(dumps_py(&Json::Array(vec![]), Some(2), true, true), "[]");
    }

    #[test]
    fn escapes_like_python_ensure_ascii() {
        let value = Json::Str("\u{7f}\u{e9}\u{1f600}\u{8}\t\n\u{c}\r/<>&\u{2028}".to_string());
        assert_eq!(
            dumps_py(&value, None, false, true),
            r#""\u007f\u00e9\ud83d\ude00\b\t\n\f\r/<>&\u2028""#
        );
    }

    #[test]
    fn formats_floats_like_python_repr() {
        let cases = [
            (1.0, "1.0"),
            (0.0, "0.0"),
            (-0.0, "-0.0"),
            (1e15, "1000000000000000.0"),
            (1e16, "1e+16"),
            (1e-4, "0.0001"),
            (1e-5, "1e-05"),
            (1.2345678901234567, "1.2345678901234567"),
            (1e100, "1e+100"),
            (1e-100, "1e-100"),
            (1234567890123456.0, "1234567890123456.0"),
            (12345678901234567.0, "1.2345678901234568e+16"),
            (0.000123, "0.000123"),
            (f64::MAX, "1.7976931348623157e+308"),
            (5e-324, "5e-324"),
        ];
        for (value, expected) in cases {
            assert_eq!(format_float_py(value), expected, "value={value}");
        }
        assert_eq!(format_float_py(f64::NAN), "NaN");
        assert_eq!(format_float_py(f64::INFINITY), "Infinity");
        assert_eq!(format_float_py(f64::NEG_INFINITY), "-Infinity");
    }

    #[test]
    fn sanitize_removes_nulls_from_objects_but_not_arrays() {
        let value =
            parse_py(r#"{"a": null, "b": {"c": null, "d": 1}, "e": [null, {"f": null}]}"#).unwrap();
        assert_eq!(
            sanitize_json(value),
            parse_py(r#"{"b": {"d": 1}, "e": [null, {}]}"#).unwrap()
        );
        assert_eq!(
            strip_none(parse_py(r#"{"a": null, "b": [null, 1, {"c": null}]}"#).unwrap()),
            parse_py(r#"{"b": [1, {}]}"#).unwrap()
        );
    }

    #[test]
    fn atomic_save_preserves_mode_and_leaves_no_temp() {
        let dir =
            std::env::temp_dir().join(format!("ulauncher-rs-json-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("conf.json");
        assert!(json_save(
            &obj(&[("a", Json::Int(1))]),
            &file,
            Some(2),
            false
        ));
        fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(json_save(
            &obj(&[("a", Json::Int(2))]),
            &file,
            Some(2),
            false
        ));
        let mode = fs::metadata(&file).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        assert_eq!(json_load_dict(&file).unwrap().get("a"), Some(&Json::Int(2)));
        let names: Vec<String> = fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["conf.json"]);
        let _ = fs::remove_dir_all(&dir);
    }
}
