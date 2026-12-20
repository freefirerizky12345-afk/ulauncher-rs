//! Startup helpers, mirroring `ulauncher/init_helpers.py`.
//!
//! Logging is installed through the `log` crate with the same levels and output
//! routing as Python's `logging.basicConfig` call.

use std::io::IsTerminal;
use std::sync::OnceLock;

use crate::paths;

/// Validate installation assets and create the runtime directories.
pub fn ensure_runtime_dirs() -> Result<(), std::io::Error> {
    let assets = paths::assets();
    if !assets.exists() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("paths not found: {}", assets.display()),
        ));
    }
    let all = paths::paths();
    for directory in [
        &all.config,
        &all.state,
        &all.user_extensions,
        &all.installed_themes,
        &all.extensions_config,
        &all.user_themes,
    ] {
        std::fs::create_dir_all(directory)?;
    }
    Ok(())
}

/// Apply the <https://no-color.org> convention, letting `NO_COLOR` win over `FORCE_COLOR`.
pub fn use_color(is_tty: bool) -> bool {
    let no_color = std::env::var_os("NO_COLOR").is_some_and(|value| !value.is_empty());
    if no_color {
        return false;
    }
    let force_color = std::env::var("FORCE_COLOR").unwrap_or_else(|_| "0".to_string());
    if force_color != "0" {
        return true;
    }
    is_tty
}

/// Whether stderr is a terminal, the stream the default handler writes to.
pub fn stderr_is_tty() -> bool {
    std::io::stderr().is_terminal()
}

/// `cli.args().verbose`, shared by everything that needs it.
///
/// The CLI sets it from its parsed flags before building the modes, so the
/// extension service reads the same value Python's `cli.get_args().verbose` does.
static VERBOSE: OnceLock<bool> = OnceLock::new();

/// Record the `--verbose` flag. The first caller wins, matching the CLI parsing
/// its arguments once.
pub fn set_verbose(verbose: bool) {
    let _ = VERBOSE.set(verbose);
}

/// The `--verbose` flag, falling back to the environment when the CLI has not
/// recorded it (as in tests).
pub fn verbose() -> bool {
    *VERBOSE.get_or_init(|| {
        std::env::var("ULAUNCHER_VERBOSE").is_ok_and(|value| value != "0" && !value.is_empty())
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogTarget {
    /// CLI output: `%(message)s` at INFO (DEBUG with `--verbose`).
    Cli { verbose: bool },
    /// The UI process: colored console output plus a file at `last.log`.
    App,
}

/// Install the process-wide logger. Calling it more than once is a no-op.
///
/// Python replaces the root handlers on every call, but the CLI only configures
/// logging once and `preview` builds a private logger, so a single install is
/// enough here.
pub fn configure_logging(target: LogTarget) {
    static LOGGER_INSTALLED: OnceLock<()> = OnceLock::new();
    let _ = LOGGER_INSTALLED.get_or_init(|| install_handlers(target));
}

fn install_handlers(target: LogTarget) {
    let level = match target {
        LogTarget::Cli { verbose: true } => log::LevelFilter::Debug,
        LogTarget::Cli { verbose: false } => log::LevelFilter::Info,
        // App logging keeps DEBUG in the file and filters on the console handler.
        LogTarget::App => log::LevelFilter::Debug,
    };

    let console = match target {
        LogTarget::App => {
            let color = use_color(stderr_is_tty());
            Box::new(ConsoleLogger::new(
                LogFormat::Colored,
                color,
                log::LevelFilter::Debug,
            )) as Box<dyn log::Log>
        }
        LogTarget::Cli { verbose } => Box::new(ConsoleLogger::new(
            LogFormat::Plain,
            false,
            if verbose {
                log::LevelFilter::Debug
            } else {
                log::LevelFilter::Info
            },
        )),
    };

    // Extensions log through the app logger too, under their extension id.
    let logger: Box<dyn log::Log> = match target {
        LogTarget::App => match FileLogger::open(&paths::paths().log_file) {
            Ok(file) => Box::new(TeeLogger { file, console }),
            Err(error) => {
                console.log(
                    &log::Record::builder()
                        .level(log::Level::Warn)
                        .args(format_args!("Could not open the log file: {error}"))
                        .build(),
                );
                console
            }
        },
        LogTarget::Cli { .. } => console,
    };

    if log::set_boxed_logger(logger).is_ok() {
        log::set_max_level(level);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LogFormat {
    Plain,
    Colored,
}

/// Console handler writing one line per record to stderr.
struct ConsoleLogger {
    format: LogFormat,
    color: bool,
    filter: log::LevelFilter,
}

impl ConsoleLogger {
    fn new(format: LogFormat, color: bool, filter: log::LevelFilter) -> Self {
        Self {
            format,
            color,
            filter,
        }
    }
}

impl log::Log for ConsoleLogger {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        metadata.level() <= self.filter
    }

    fn log(&self, record: &log::Record<'_>) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let line = match self.format {
            LogFormat::Plain => record.args().to_string(),
            LogFormat::Colored => crate::logging_color_formatter::format_record(record, self.color),
        };
        eprintln!("{line}");
    }

    fn flush(&self) {
        use std::io::Write;
        let _ = std::io::stderr().flush();
    }
}

/// File handler matching the `%(asctime)s | %(levelname)s | ...` line format.
struct FileLogger {
    file: std::sync::Mutex<std::fs::File>,
}

impl FileLogger {
    fn open(path: &std::path::Path) -> std::io::Result<Self> {
        // `w+`: the log only covers the current run.
        let file = std::fs::File::create(path)?;
        Ok(Self {
            file: std::sync::Mutex::new(file),
        })
    }
}

impl log::Log for FileLogger {
    fn enabled(&self, _metadata: &log::Metadata<'_>) -> bool {
        true
    }

    fn log(&self, record: &log::Record<'_>) {
        use std::io::Write;
        let line = crate::logging_color_formatter::format_file_line(record);
        if let Ok(mut file) = self.file.lock() {
            let _ = writeln!(file, "{line}");
        }
    }

    fn flush(&self) {
        use std::io::Write;
        if let Ok(mut file) = self.file.lock() {
            let _ = file.flush();
        }
    }
}

/// Fan a record out to the file and the console.
struct TeeLogger {
    file: FileLogger,
    console: Box<dyn log::Log>,
}

impl log::Log for TeeLogger {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        self.file.enabled(metadata) || self.console.enabled(metadata)
    }

    fn log(&self, record: &log::Record<'_>) {
        match record.level() {
            // INFO goes to the console, everything else only to the file, matching the
            // app's console handler filtering at INFO.
            log::Level::Info | log::Level::Warn | log::Level::Error => {
                self.console.log(record);
                self.file.log(record);
            }
            _ => self.file.log(record),
        }
    }

    fn flush(&self) {
        self.console.flush();
        self.file.flush();
    }
}

/// Initialize Xlib thread support before GTK is loaded on X11-compatible sessions.
///
/// `XInitThreads` must run before any other X11 call, otherwise Xlib's globals are
/// unsynchronized and a second thread can corrupt them.
pub fn init_x11_threads() -> Result<(), String> {
    use crate::library;

    if !crate::environment::is_x11_compatible() {
        return Ok(());
    }
    // The soname has been stable since 2009 and a bump is very unlikely.
    // The handle must outlive the symbol lookup below, so keep it in scope.
    let _library_handle = library::library("libX11.so.6").ok_or_else(|| {
        "Failed to load libX11.so.6. Ensure X11 libraries are installed on your system.".to_string()
    })?;
    let init_threads: Option<unsafe extern "C" fn() -> libc::c_int> =
        unsafe { library::symbol("libX11.so.6", "XInitThreads") };
    let init_threads =
        init_threads.ok_or_else(|| "XInitThreads is missing from libX11".to_string())?;
    unsafe { init_threads() };
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn x11_init_is_a_no_op_off_x11() {
        // The test session is Wayland or headless, so this returns without loading Xlib.
        let _ = init_x11_threads();
    }
}
