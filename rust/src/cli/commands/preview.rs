//! `ulauncher preview`, mirroring `ulauncher/cli/commands/preview.py`.
//!
//! The command asks the running app to start a local extension and then tails the
//! log file the app mirrors that extension's records into. It keeps polling until
//! the app removes the file (its signal that the preview fully stopped), because a
//! crashed or killed app cannot remove it and would otherwise leave this command
//! waiting forever.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use crate::cli::CliArguments;
use crate::json::Json;
use crate::log_wire;

/// Where the app's debugger listens, from `extension_runtime.py`.
pub const DEBUGPY_HOST: &str = "127.0.0.1";
pub const DEBUGPY_PORT: u16 = 5678;

const POLL_INTERVAL_SEC: f64 = 0.1;

/// `_validate_extension_path`.
fn validate_extension_path(path: &Path) -> Option<String> {
    if !path.exists() {
        return Some(format!("Path '{}' does not exist", path.display()));
    }
    if !path.is_dir() {
        return Some(format!("Path '{}' is not a directory", path.display()));
    }
    if !crate::extension_finder::is_extension(path) {
        return Some(format!(
            "Path '{}' is not a valid extension directory (missing manifest.json or main.py)",
            path.display()
        ));
    }
    None
}

/// `_ensure_debugger_available`: the debugger lives in the extension's Python.
fn debugger_available() -> bool {
    let available = std::process::Command::new(crate::paths::python_executable())
        .args(["-c", "import debugpy"])
        .status()
        .map(|status| status.success())
        .unwrap_or(false);
    if !available {
        log::error!(
            "Error: debugpy is required for --with-debugger option but is not installed.\n\
             Install it using:\n\
             \x20 Debian/Ubuntu: sudo apt install python3-debugpy\n\
             \x20 Arch Linux: sudo pacman -S python-debugpy\n\
             \x20 Fedora: sudo dnf install python3-debugpy"
        );
    }
    available
}

/// `_validate_manifest`.
fn validate_manifest(path: &Path) -> bool {
    let manifest = match crate::extension_manifest::ExtensionManifest::load(&path, false) {
        Ok(manifest) => manifest,
        Err(error) => {
            log::error!("Error: Extension validation failed\n{error}");
            return false;
        }
    };
    if let Err(error) = manifest.validate() {
        log::error!("Error: Extension validation failed\n{error}");
        return false;
    }
    if let Err(error) = manifest.check_compatibility(true) {
        log::error!("Error: Extension validation failed\n{error}");
        return false;
    }
    true
}

/// `_resolve_ext_id`: prefer the checkout's git remote over the local path, so a
/// development checkout previews under the id it would install as.
fn resolve_ext_id(path: &Path) -> Option<String> {
    let mut url_to_parse = path.to_string_lossy().into_owned();
    match std::process::Command::new("git")
        .args(["remote", "get-url", "origin"])
        .current_dir(path)
        .stderr(std::process::Stdio::null())
        .output()
    {
        Ok(output) if output.status.success() => {
            let git_url = String::from_utf8_lossy(&output.stdout).trim().to_string();
            if !git_url.is_empty() {
                log::debug!("Found git remote URL: {git_url}");
                url_to_parse = git_url;
            }
        }
        // Not a git repository, or git is missing.
        Ok(_) | Err(_) => log::debug!("No git remote found, using path as URL input"),
    }

    match crate::install_source::parse_repo_url(&url_to_parse) {
        Ok(parsed) => Some(parsed.repo_id),
        Err(error) => {
            log::error!("Error: Failed to parse extension URL/path: {error}");
            None
        }
    }
}

/// Prints the previewed extension's records as the app mirrors them, then reports
/// when the preview has ended.
pub struct PreviewLogTail {
    on_end: Option<Box<dyn FnOnce()>>,
    reader: Option<BufReader<std::fs::File>>,
    /// Anything past the last newline, which can be a record read mid-write.
    partial: String,
    /// Set once the app left the bus, so the tail stops even if the file lingers.
    app_vanished: bool,
    color: bool,
}

impl PreviewLogTail {
    pub fn new<F: FnOnce() + 'static>(on_end: F) -> Self {
        Self {
            on_end: Some(Box::new(on_end)),
            reader: None,
            partial: String::new(),
            app_vanished: false,
            color: crate::init_helpers::use_color(crate::init_helpers::stderr_is_tty()),
        }
    }

    /// Whether records are still being waited for.
    pub fn is_tailing(&self) -> bool {
        self.reader.is_some()
    }

    /// Clear any stale file so the app's new one is ours alone.
    pub fn start(&mut self) {
        let _ = std::fs::remove_file(&crate::paths::paths().preview_log_file);
    }

    /// One poll: read what the app appended, then stop once it is done.
    pub fn poll(&mut self) {
        if self.reader.is_none() {
            match std::fs::File::open(&crate::paths::paths().preview_log_file) {
                Ok(file) => self.reader = Some(BufReader::new(file)),
                Err(_) => return,
            }
        }
        let reader = self.reader.as_mut().expect("the file was just opened");
        // No links left means the app is done with the file. Checked on the fd
        // rather than the path, so a file recreated at the path is not ours.
        let ended = link_count(reader).is_some_and(|links| links == 0);

        let mut chunk = String::new();
        loop {
            let mut line = String::new();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => chunk.push_str(&line),
            }
        }
        self.partial.push_str(&chunk);
        let completed = match self.partial.rfind('\n') {
            Some(position) => {
                let completed = self.partial[..position].to_string();
                self.partial = self.partial[position + 1..].to_string();
                completed
            }
            None => String::new(),
        };
        for line in completed.lines() {
            match log_wire::parse(line) {
                Some(record) => eprintln!(
                    "{}",
                    crate::logging_color_formatter::format_wire_record(&record, self.color)
                ),
                // Raw extension output (a bare `print`) passes through as-is.
                None => eprintln!("{line}"),
            }
        }

        if ended || self.app_vanished {
            self.end();
        }
    }

    /// The app left the bus: read whatever is left, then finish. A crashed app
    /// removes no file, so this is the only end signal in that case.
    pub fn on_app_vanished(&mut self) {
        self.app_vanished = true;
        self.poll();
        self.end();
    }

    fn end(&mut self) {
        if self.reader.is_none() && self.on_end.is_none() {
            return;
        }
        self.reader = None;
        if let Some(on_end) = self.on_end.take() {
            on_end();
        }
    }
}

/// The open file's link count, the app's end-of-preview signal.
fn link_count(reader: &BufReader<std::fs::File>) -> Option<u64> {
    use std::os::unix::io::AsRawFd;
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    let result = unsafe { libc::fstat(reader.get_ref().as_raw_fd(), &mut stat) };
    (result == 0).then_some(stat.st_nlink)
}

pub fn run(args: &CliArguments) -> i32 {
    match app_running() {
        Ok(true) => {}
        Ok(false) => {
            log::error!("Error: Ulauncher needs to be running in order to preview extensions.");
            return 1;
        }
        Err(error) => {
            log::error!("Error: Ulauncher needs to be running in order to preview extensions.");
            log::debug!("{error}");
            return 1;
        }
    }

    if args.with_debugger && !debugger_available() {
        return 1;
    }

    let path = Path::new(&args.path)
        .canonicalize()
        .unwrap_or_else(|_| PathBuf::from(&args.path));
    if let Some(error) = validate_extension_path(&path) {
        log::error!("Error: {error}");
        return 1;
    }
    if !validate_manifest(&path) {
        return 1;
    }
    let Some(ext_id) = resolve_ext_id(&path) else {
        return 1;
    };
    log::info!("Extension ID: {ext_id}");

    let loop_ = glib::MainLoop::new(None, false);
    let quit_loop = loop_.clone();
    let tail = Rc::new(std::cell::RefCell::new(PreviewLogTail::new(move || {
        quit_loop.quit()
    })));
    tail.borrow_mut().start();

    let mut exit_code = 0;
    if (path.join("requirements.txt")).is_file() {
        log::info!("Installing extension dependencies in the '.dependencies' folder...");
        // The install has to finish before the app may launch the extension, so
        // it runs on its own loop first, like the Python version.
        let dependencies =
            crate::extension_dependencies::ExtensionDependencies::new(&ext_id, &path);
        let install_result = super::run_blocking(move |done, fail| {
            dependencies.install(
                Box::new(move |stdout: &str| done(stdout.to_string())),
                Box::new(move |error: crate::extension_manifest::ExtError| {
                    fail(crate::install_errors::InstallError::Install(
                        error.to_string(),
                    ));
                }),
            );
        });
        if let Err(error) = install_result {
            log::error!("Error: Failed to install extension dependencies: {error}");
            exit_code = 1;
            return exit_code;
        }
    }

    start_preview(&ext_id, &path, args.with_debugger);
    watch_until_end(&loop_, &tail, &ext_id);
    loop_.run();
    exit_code
}

fn app_running() -> Result<bool, crate::dbus::DbusError> {
    let bus = crate::dbus::session_bus()?;
    crate::dbus::check_app_running(crate::paths::application_id(), bus)
}

/// Ask the app to start the preview and explain what happens next.
fn start_preview(ext_id: &str, path: &Path, with_debugger: bool) {
    crate::dbus::dbus_trigger_event(
        "extensions:preview_ext",
        &[
            Json::Str(ext_id.to_string()),
            Json::Str(path.to_string_lossy().into_owned()),
            Json::Bool(with_debugger),
        ],
    );
    log::info!(
        "Previewing extension '{ext_id}'. Its output is shown below, and in {} along with Ulauncher's.",
        crate::paths::paths().log_file.display()
    );
    if with_debugger {
        log::info!(
            "Connect your debugger to: {DEBUGPY_HOST}:{DEBUGPY_PORT}\n\
             See https://github.com/Ulauncher/Ulauncher/wiki/How-to-debug-an-extension for instructions."
        );
    }
    log::info!("Press Ctrl+C to stop previewing extension '{ext_id}'...");
}

/// Sources that end the preview's wait, cancelled together when it ends.
struct EndWatcher {
    poller: crate::scheduling::Context,
    bus_watch: Option<gio::WatcherId>,
}

impl Drop for EndWatcher {
    fn drop(&mut self) {
        self.poller.cancel();
        if let Some(watcher) = self.bus_watch.take() {
            gio::bus_unwatch_name(watcher);
        }
    }
}

/// Poll the mirrored log and stop the loop when the preview ends.
fn watch_until_end(
    loop_: &glib::MainLoop,
    tail: &Rc<std::cell::RefCell<PreviewLogTail>>,
    ext_id: &str,
) {
    let poll_tail = Rc::clone(tail);
    let poller = crate::scheduling::interval(POLL_INTERVAL_SEC, move || {
        poll_tail.borrow_mut().poll();
    });

    // A crashed or killed app removes no file, so its name vanishing is the
    // other end signal.
    let vanished_tail = Rc::clone(tail);
    let bus_watch = Some(gio::bus_watch_name(
        gio::BusType::Session,
        crate::paths::application_id(),
        gio::BusNameWatcherFlags::NONE,
        |_connection, _name, _owner| {},
        move |_connection, _name| vanished_tail.borrow_mut().on_app_vanished(),
    ));

    // Ctrl+C asks the app to stop, which then removes the file the poller sees.
    let interrupt_name = ext_id.to_string();
    let stop_requested = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    crate::signal_watch::on_termination(move || {
        if !stop_requested.swap(true, std::sync::atomic::Ordering::SeqCst) {
            log::info!("Stopping '{interrupt_name}'...");
            crate::dbus::dbus_trigger_event("extensions:stop_preview", &[]);
            return true;
        }
        false
    });

    // Dropping the watcher cancels the sources, so it is leaked for the loop's
    // lifetime and reclaimed when the process exits.
    std::mem::forget(EndWatcher { poller, bus_watch });
    let _ = loop_;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_rejects_a_missing_path() {
        let missing = Path::new("/nonexistent/ulauncher-preview-test");
        assert!(
            validate_extension_path(missing).is_some_and(|error| error.contains("does not exist"))
        );
    }

    #[test]
    fn validate_rejects_a_plain_directory() {
        let directory =
            std::env::temp_dir().join(format!("ulauncher-rs-preview-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).unwrap();
        let error = validate_extension_path(&directory).unwrap();
        assert!(error.contains("not a valid extension directory"));
        let _ = std::fs::remove_dir_all(&directory);
    }
}
