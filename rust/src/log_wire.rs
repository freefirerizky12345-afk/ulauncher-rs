//! Extension log wire format, mirroring `ulauncher/internals/log_wire.py`.
//!
//! Extension processes write one JSON line per record. Ulauncher formats and
//! colors them once on its end; anything not in this shape (a bare `print`, an
//! unhandled traceback) is passed through as-is.

use std::fmt;

/// One record as it travels over the pipe.
///
/// `message` is the already-formatted message (the Python formatter uses
/// `%(message)s`, so a traceback appended by `logger.exception` stays inside it).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogRecord {
    pub levelno: i32,
    pub name: String,
    pub pathname: String,
    pub lineno: u32,
    pub func_name: String,
    pub message: String,
}

impl LogRecord {
    pub fn new(
        name: impl Into<String>,
        levelno: i32,
        pathname: impl Into<String>,
        lineno: u32,
        func_name: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            levelno,
            name: name.into(),
            pathname: pathname.into(),
            lineno,
            func_name: func_name.into(),
            message: message.into(),
        }
    }

    /// Render as the single JSON line `WireFormatter.format` produces.
    pub fn to_wire(&self) -> String {
        let mut map = indexmap::IndexMap::new();
        map.insert(
            "levelno".to_string(),
            crate::json::Json::Int(self.levelno as i128),
        );
        map.insert(
            "name".to_string(),
            crate::json::Json::Str(self.name.clone()),
        );
        map.insert(
            "pathname".to_string(),
            crate::json::Json::Str(self.pathname.clone()),
        );
        map.insert(
            "lineno".to_string(),
            crate::json::Json::Int(self.lineno as i128),
        );
        map.insert(
            "funcName".to_string(),
            crate::json::Json::Str(self.func_name.clone()),
        );
        map.insert(
            "message".to_string(),
            crate::json::Json::Str(self.message.clone()),
        );
        crate::json::dumps_compact(&crate::json::Json::Object(map))
    }
}

impl fmt::Display for LogRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_wire())
    }
}

/// Rebuild the record the sender logged, or `None` if the line didn't come from
/// its handler.
pub fn parse(line: &str) -> Option<LogRecord> {
    let value = crate::json::parse_py(line).ok()?;
    let object = value.as_object()?;
    let name = object.get("name")?.as_str()?.to_string();
    let levelno = crate::data::py_int(object.get("levelno")?)?;
    let pathname = object.get("pathname")?.as_str()?.to_string();
    let lineno = crate::data::py_int(object.get("lineno")?)?;
    let func_name = object.get("funcName")?.as_str()?.to_string();
    let message = object.get("message")?.as_str()?.to_string();
    Some(LogRecord {
        levelno: i32::try_from(levelno).ok()?,
        name,
        pathname,
        lineno: u32::try_from(lineno).ok()?,
        func_name,
        message,
    })
}

/// The file a running preview mirrors its records into, for the CLI that started
/// it to tail.
///
/// Python attaches a `logging.FileHandler` to the extension's logger, which only
/// sees records that pass through it. Here every extension record is formatted
/// once by the runtime, so the sink is checked from there.
static PREVIEW_SINK: std::sync::Mutex<Option<PreviewSink>> = std::sync::Mutex::new(None);

struct PreviewSink {
    ext_id: String,
    path: std::path::PathBuf,
}

/// Start mirroring `ext_id`'s records into `path`, replacing any previous sink.
pub fn attach_preview_sink(ext_id: &str, path: &std::path::Path) {
    let mut sink = PREVIEW_SINK.lock().unwrap();
    *sink = Some(PreviewSink {
        ext_id: ext_id.to_string(),
        path: path.to_path_buf(),
    });
}

/// Stop mirroring, if a sink is attached.
pub fn detach_preview_sink() {
    *PREVIEW_SINK.lock().unwrap() = None;
}

/// Whether `ext_id` is the previewed extension the CLI is tailing.
pub fn preview_sink_owns(ext_id: &str) -> bool {
    PREVIEW_SINK
        .lock()
        .unwrap()
        .as_ref()
        .is_some_and(|sink| sink.ext_id == ext_id)
}

/// Append one record to the preview file.
///
/// The CLI polls the file, so a write failure only loses a log line; it must not
/// interfere with the extension.
pub fn write_preview_record(ext_id: &str, record: &LogRecord) {
    let sink = PREVIEW_SINK.lock().unwrap();
    let Some(sink) = sink.as_ref().filter(|sink| sink.ext_id == ext_id) else {
        return;
    };
    use std::io::Write;
    let result = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&sink.path)
        .and_then(|mut file| writeln!(file, "{}", record.to_wire()));
    if let Err(error) = result {
        log::warn!("Could not mirror a preview record to the CLI log: {error}");
    }
}

/// Namespace a record name under the extension id unless it already is.
///
/// Sub-loggers of the extension's own logger are already namespaced.
pub fn namespace_name(ext_id: &str, name: &str) -> String {
    if name == ext_id || name.starts_with(&format!("{ext_id}.")) {
        name.to_string()
    } else {
        format!("{ext_id}.{name}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_preserves_the_record() {
        let message =
            "Traceback (most recent call last):\n  File \"main.py\"\nValueError: back\\slash";
        let record = LogRecord::new("__main__", 30, "/ext/main.py", 12, "run", message);
        let line = record.to_wire();
        assert!(!line.contains('\n'));
        let parsed = parse(&line).unwrap();
        assert_eq!(parsed.levelno, 30);
        assert_eq!(parsed.pathname, "/ext/main.py");
        assert_eq!(parsed.lineno, 12);
        assert_eq!(parsed.func_name, "run");
        assert_eq!(parsed.message, message);
        assert_eq!(parsed.name, "__main__");
    }

    #[test]
    fn parse_rejects_plain_output() {
        assert!(parse("just a print").is_none());
        assert!(parse(r#"{"name": "my.ext"}"#).is_none());
        let line = LogRecord::new("my.ext", 20, "/ext/main.py", 1, "run", "hi").to_wire();
        assert!(parse(&line.replace("\"my.ext\"", "null")).is_none());
    }

    #[test]
    fn the_preview_sink_mirrors_only_its_own_extension() {
        let directory =
            std::env::temp_dir().join(format!("ulauncher-rs-log-wire-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("preview.log");

        attach_preview_sink("my.ext", &path);
        let record = LogRecord::new("my.ext", 20, "/ext/main.py", 3, "run", "hello");
        write_preview_record("my.ext", &record);
        // Another extension's records are not the previewed one's.
        write_preview_record("other.ext", &record);
        let contents = std::fs::read_to_string(&path).unwrap();
        assert_eq!(contents.lines().count(), 1);
        assert_eq!(
            parse(contents.lines().next().unwrap()).unwrap().message,
            "hello"
        );
        assert!(preview_sink_owns("my.ext"));

        detach_preview_sink();
        write_preview_record("my.ext", &record);
        assert_eq!(std::fs::read_to_string(&path).unwrap().lines().count(), 1);
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn namespace_keeps_sub_loggers() {
        assert_eq!(namespace_name("my.ext", "__main__"), "my.ext.__main__");
        assert_eq!(namespace_name("my.ext", "my.ext"), "my.ext");
        assert_eq!(namespace_name("my.ext", "my.ext.sub"), "my.ext.sub");
    }
}
