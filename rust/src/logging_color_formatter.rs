//! ANSI-colored log records, mirroring `ulauncher/utils/logging_color_formatter.py`.
//!
//! Ulauncher's console handler uses a custom format string with a per-name color,
//! a level glyph, and the source location at the end. Extension output arriving
//! over the wire has no real source location, only a stream name.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

/// Terminal color for a logger name, mirroring `_name_color`.
///
/// Python seeds its own `random.Random(name)` and calls `randint(32, 37)`. That
/// generator's state is seeded from the string's hash, so reproducing the exact
/// number would need the same seeding algorithm; the contract that matters is
/// that one name always maps to one color, so this uses a stable hash instead.
fn name_color(name: &str) -> u32 {
    static COLORS: OnceLock<Mutex<HashMap<String, u32>>> = OnceLock::new();
    let cache = COLORS.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(color) = cache.lock().unwrap().get(name) {
        return *color;
    }
    // FNV-1a, stable across runs and platforms.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in name.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    let color = 32 + (hash % 6) as u32;
    cache.lock().unwrap().insert(name.to_string(), color);
    color
}

fn mkcolor(color: impl std::fmt::Display, bold: bool) -> String {
    if bold {
        format!("\x1b[1;{color}m")
    } else {
        format!("\x1b[{color}m")
    }
}

/// `(symbol, level color)` for each level; unknown levels get no prefix.
fn level_format(level: log::Level) -> (&'static str, u32) {
    match level {
        log::Level::Trace | log::Level::Debug => ("\u{2139}\u{fe0f}", 34),
        log::Level::Info => ("\u{2139}\u{fe0f}", 37),
        log::Level::Warn => ("\u{26a0}\u{fe0f}", 33),
        log::Level::Error => ("\u{26a0}\u{fe0f}", 31),
    }
}

fn level_name(level: log::Level) -> &'static str {
    match level {
        log::Level::Trace => "TRACE",
        log::Level::Debug => "DEBUG",
        log::Level::Info => "INFO",
        log::Level::Warn => "WARNING",
        log::Level::Error => "ERROR",
    }
}

/// Timestamp in Python's `asctime` format: `2024-01-02 03:04:05,678`.
fn asctime() -> String {
    let now = glib::DateTime::now_local()
        .unwrap_or_else(|_| glib::DateTime::now_utc().expect("system clock is representable"));
    let formatted = now
        .format("%Y-%m-%d %H:%M:%S")
        .ok()
        .map(|value| value.to_string());
    let base = formatted.unwrap_or_default();
    // `%f` would give microseconds; Python keeps milliseconds.
    let micros = now.microsecond();
    format!("{base},{:03}", micros / 1000)
}

/// Render one record the way `ColoredFormatter.format` does.
///
/// `record.target()` is the logger name. It is not available separately in the
/// `log` crate unless the caller sets `target`, so the colored path uses it when
/// the caller provides one.
pub fn format_record(record: &log::Record<'_>, color: bool) -> String {
    let (symbol, level_color) = level_format(record.level());
    let paint = |value: String, code: u32, bold: bool| {
        if color {
            format!("{}{value}{}", mkcolor(code, bold), mkcolor(0, false))
        } else {
            value
        }
    };
    let mut prefix = format!(
        "{symbol}  {}{}",
        paint(level_name(record.level()).to_string(), level_color, true),
        // The reset belongs to the paint call above, so the name color follows it.
        ""
    );
    let name = record.target();
    if name != "root" {
        let short = name.strip_prefix("ulauncher.").unwrap_or(name);
        prefix.push_str(&format!(
            "{}{short}{}",
            if color {
                mkcolor(name_color(name), true)
            } else {
                String::new()
            },
            if color {
                mkcolor(0, false)
            } else {
                String::new()
            }
        ));
        prefix.push(':');
    }
    // Raw extension output has no source location, only a stream name.
    let location = match (record.file(), record.line()) {
        (Some(file), Some(line)) => format!("{file}:{line}"),
        (Some(file), None) => file.to_string(),
        _ => String::new(),
    };
    let suffix = if color {
        format!("{}{location}{}", mkcolor(2, false), mkcolor(0, false))
    } else {
        location
    };
    format!("{} {prefix} {} {suffix}", asctime(), record.args())
}

/// Render one wire record (a previewed extension's output) the way the app's
/// console handler formats its own: `asctime symbol LEVEL name: message func:line`.
pub fn format_wire_record(record: &crate::log_wire::LogRecord, color: bool) -> String {
    let level = match record.levelno {
        ..=10 => log::Level::Trace,
        11..=20 => log::Level::Debug,
        21..=30 => log::Level::Info,
        31..=40 => log::Level::Warn,
        _ => log::Level::Error,
    };
    let (symbol, level_color) = level_format(level);
    let paint = |value: &str, code: u32, bold: bool| {
        if color {
            format!("{}{value}{}", mkcolor(code, bold), mkcolor(0, false))
        } else {
            value.to_string()
        }
    };
    let mut prefix = format!("{symbol}  {}", paint(level_name(level), level_color, true));
    if record.name != "root" {
        let short = record
            .name
            .strip_prefix("ulauncher.")
            .unwrap_or(&record.name);
        prefix.push_str(&format!(
            "{} {short}{}:",
            paint("", name_color(&record.name), true),
            if color {
                mkcolor(0, false)
            } else {
                String::new()
            }
        ));
    }
    // Raw extension output has no source location, only a function name.
    let location = if record.lineno > 0 {
        format!("{}:{}", record.func_name, record.lineno)
    } else {
        record.func_name.clone()
    };
    let suffix = if color {
        format!("{}{location}{}", mkcolor(2, false), mkcolor(0, false))
    } else {
        location
    };
    format!("{} {prefix} {} {suffix}", asctime(), record.message)
}

/// Render one record for the app log file:
/// `%(asctime)s | %(levelname)s | %(name)s | %(message)s | %(module)s.%(funcName)s():%(lineno)s`.
///
/// The `log` crate records the module path and line but not the function name, so
/// the location is `module:line` here.
pub fn format_file_line(record: &log::Record<'_>) -> String {
    let module = record
        .module_path()
        .or_else(|| record.file())
        .map(|path| {
            let trimmed = path.trim_end_matches(".rs");
            trimmed
                .rsplit(['/', ':'])
                .next()
                .unwrap_or(trimmed)
                .to_string()
        })
        .unwrap_or_default();
    let location = match (module.is_empty(), record.line()) {
        (true, _) => String::new(),
        (false, Some(line)) => format!("{module}:{line}"),
        (false, None) => module,
    };
    format!(
        "{} | {} | {} | {} | {location}",
        asctime(),
        level_name(record.level()),
        record.target(),
        record.args()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn name_colors_are_stable_and_in_range() {
        let first = name_color("ulauncher.modes.apps");
        let second = name_color("ulauncher.modes.apps");
        assert_eq!(first, second);
        assert!((32..=37).contains(&first));
        assert!((32..=37).contains(&name_color("ulauncher")));
    }

    #[test]
    fn plain_format_has_no_escape_codes() {
        let record = log::Record::builder()
            .level(log::Level::Warn)
            .target("ulauncher.test")
            .args(format_args!("careful"))
            .file(Some("main.rs"))
            .line(Some(7))
            .build();
        let line = format_record(&record, false);
        assert!(!line.contains('\x1b'));
        assert!(line.contains("WARNING"));
        // The `ulauncher.` prefix is stripped, like Python's formatter does.
        assert!(line.contains("test:"));
        assert!(!line.contains("ulauncher.test"));
        assert!(line.contains("careful"));
        assert!(line.contains("main.rs:7"));
    }

    #[test]
    fn colored_format_wraps_the_level_and_name() {
        let record = log::Record::builder()
            .level(log::Level::Error)
            .target("ulauncher.test")
            .args(format_args!("broke"))
            .build();
        let line = format_record(&record, true);
        assert!(line.contains("\x1b[1;31m"));
        assert!(line.contains("\x1b[0m"));
        assert!(line.contains("ERROR"));
    }

    #[test]
    fn root_target_has_no_name_section() {
        let record = log::Record::builder()
            .level(log::Level::Info)
            .target("root")
            .args(format_args!("hi"))
            .build();
        let line = format_record(&record, false);
        let after_prefix = line.split("INFO").nth(1).unwrap();
        assert!(!after_prefix.trim_start().starts_with("root"));
    }

    #[test]
    fn file_line_is_pipe_separated() {
        let record = log::Record::builder()
            .level(log::Level::Info)
            .target("ulauncher.modes.apps")
            .args(format_args!("launched app"))
            .file(Some("src/modes/apps.rs"))
            .line(Some(42))
            .build();
        let line = format_file_line(&record);
        assert!(line.contains(" | INFO | ulauncher.modes.apps | launched app | "));
        // The file extension is stripped, matching Python's `%(module)s`.
        assert!(line.contains("apps:42"));
    }
}
