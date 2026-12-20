//! Extension subprocess runtime, mirroring
//! `ulauncher/modes/extensions/extension_runtime.py`.
//!
//! A runtime owns one extension process: the socket pair it talks JSON over, its
//! stdout/stderr readers, and the exit classification Ulauncher persists as the
//! extension's error.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::rc::Rc;

use gio::prelude::*;

use crate::extension_record::ExitCause;
use crate::json::Json;
use crate::log_wire;
use crate::socket_msg_controller::SocketMsgController;

pub const DEBUGPY_HOST: &str = "127.0.0.1";
pub const DEBUGPY_PORT: u16 = 5678;

/// A spawn failure, standing in for the `OSError`/`GLib.Error` Python raises.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RuntimeError {
    /// `socketpair()` failed.
    Socket(String),
    /// The launcher could not start the process.
    Spawn(String),
    /// The pipes the flags asked for were not created.
    MissingPipes,
}

impl std::fmt::Display for RuntimeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RuntimeError::Socket(error) | RuntimeError::Spawn(error) => f.write_str(error),
            RuntimeError::MissingPipes => f.write_str(
                "Subprocess must be created with Gio.SubprocessFlags.STDOUT_PIPE and STDERR_PIPE",
            ),
        }
    }
}

impl std::error::Error for RuntimeError {}

type ExitHandler = Box<dyn Fn(ExitCause, &str)>;
type MessageHandler = Box<dyn Fn(Json)>;

/// `ExtensionExitCause` plus the message Python passes to the handler.
pub struct ExtensionRuntime {
    ext_id: String,
    subprocess: gio::Subprocess,
    start_time: f64,
    msg_controller: SocketMsgController,
    /// Kept alive (and closed by the controller's cleanup) while the child runs.
    parent_socket: Rc<RefCell<Option<UnixStream>>>,
    output_streams: Vec<(&'static str, gio::DataInputStream)>,
    /// `deque(maxlen=1)`: only the last stderr message survives.
    recent_errors: RefCell<VecDeque<String>>,
    exit_handler: ExitHandler,
    message_handler: Option<MessageHandler>,
    /// Set by `stop()`; `handle_exit` reads it to report `Stopped` instead of a
    /// crash. Python keeps a `WeakSet` of subprocesses for the same purpose.
    aborted: Cell<bool>,
}

impl ExtensionRuntime {
    /// Spawn the extension and start reading its pipes and socket.
    ///
    /// `env` holds the caller's environment overrides; the runtime adds
    /// `SOCKETPAIR_FD`, `ULAUNCHER_EXTENSION_ID` and `PYTHONUNBUFFERED`.
    pub fn new(
        ext_id: &str,
        cmd: &[String],
        env: &[(&str, &str)],
        exit_handler: ExitHandler,
        message_handler: Option<MessageHandler>,
    ) -> Result<Rc<Self>, RuntimeError> {
        let start_time = now_seconds();
        let launcher = gio::SubprocessLauncher::new(
            gio::SubprocessFlags::STDOUT_PIPE | gio::SubprocessFlags::STDERR_PIPE,
        );
        if std::env::var("GDK_BACKEND").ok().as_deref() != Some("wayland") {
            launcher.unsetenv("GDK_BACKEND");
        }
        for (name, value) in env {
            launcher.setenv(name, value, true);
        }
        launcher.setenv("ULAUNCHER_EXTENSION_ID", ext_id, true);
        // Python block-buffers stdout when it is not a terminal, which would hold
        // `print` output back until exit.
        launcher.setenv("PYTHONUNBUFFERED", "1", true);

        let (parent, child) = UnixStream::pair().map_err(|error| {
            RuntimeError::Socket(format!(
                "Could not create the extension socket pair: {error}"
            ))
        })?;
        let parent_fd = parent.as_raw_fd();
        let child_fd = child.into_raw_fd();
        launcher.setenv("SOCKETPAIR_FD", child_fd.to_string(), true);
        // The launcher takes ownership of the child end and maps it to the same
        // number in the child, which is what SOCKETPAIR_FD refers to.
        unsafe {
            launcher.take_fd(
                OwnedFd::from_raw_fd(child_fd),
                std::os::fd::BorrowedFd::borrow_raw(child_fd),
            );
        }

        let argv: Vec<&std::ffi::OsStr> = cmd.iter().map(|arg| std::ffi::OsStr::new(arg)).collect();
        let subprocess = match launcher.spawn(&argv) {
            Ok(subprocess) => subprocess,
            Err(error) => {
                // The child end went to the launcher, which never spawned; the
                // parent closes with `parent` when it drops.
                log::error!("Failed to spawn extension {ext_id}: {error}");
                return Err(RuntimeError::Spawn(error.to_string()));
            }
        };

        let parent_socket = Rc::new(RefCell::new(Some(parent)));
        let socket_for_cleanup = Rc::clone(&parent_socket);
        let ext_id_for_cleanup = ext_id.to_string();
        let msg_controller = SocketMsgController::new(
            parent_fd,
            Some(Box::new(move || {
                if socket_for_cleanup.borrow_mut().take().is_some() {
                    log::info!("Extension {ext_id_for_cleanup} connection closed");
                }
            })),
        );

        let (Some(stdout), Some(stderr)) = (subprocess.stdout_pipe(), subprocess.stderr_pipe())
        else {
            return Err(RuntimeError::MissingPipes);
        };
        let output_streams = vec![
            ("stdout", gio::DataInputStream::new(&stdout)),
            ("stderr", gio::DataInputStream::new(&stderr)),
        ];

        log::debug!("Launched {ext_id} using Gio.Subprocess");
        let runtime = Rc::new(Self {
            ext_id: ext_id.to_string(),
            subprocess,
            start_time,
            msg_controller,
            parent_socket,
            output_streams,
            recent_errors: RefCell::new(VecDeque::with_capacity(1)),
            exit_handler,
            message_handler,
            aborted: Cell::new(false),
        });

        let runtime_for_exit = Rc::clone(&runtime);
        runtime
            .subprocess
            .wait_async(None::<&gio::Cancellable>, move |_result| {
                runtime_for_exit.handle_exit();
            });
        for (stream_name, _) in &runtime.output_streams {
            runtime.read_output_line(stream_name);
        }
        let runtime_for_messages = Rc::clone(&runtime);
        runtime.msg_controller.listen(move |message| {
            runtime_for_messages.handle_message(message);
        });
        Ok(runtime)
    }

    pub fn ext_id(&self) -> &str {
        &self.ext_id
    }

    pub fn is_aborted(&self) -> bool {
        self.aborted.get()
    }

    /// Whether the process is still running (`get_identifier` is `None` once reaped).
    pub fn has_process(&self) -> bool {
        self.subprocess.identifier().is_some()
    }

    /// Terminate the extension: close its socket, then SIGKILL if it is still
    /// alive after half a second.
    pub fn stop(self: &Rc<Self>) {
        self.aborted.set(true);

        if !self.has_process() {
            log::info!(
                "Cannot stop '{}'. It has already been terminated, or was never started",
                self.ext_id
            );
            return;
        }

        log::info!("Terminating extension \"{}\"", self.ext_id);
        self.msg_controller.close();
        // Wait for a graceful shutdown before forcibly killing.
        let runtime = Rc::clone(self);
        crate::scheduling::timer(0.5, move || runtime.kill());
    }

    fn kill(self: &Rc<Self>) {
        if self.has_process() {
            log::info!("Sending SIGKILL to extension {}", self.ext_id);
            // The process may exit between this check and the signal; Gio
            // delivers it race-free.
            self.subprocess.send_signal(libc::SIGKILL);
        }
    }

    fn stream(&self, stream_name: &str) -> Option<gio::DataInputStream> {
        self.output_streams
            .iter()
            .find(|(name, _)| *name == stream_name)
            .map(|(_, stream)| stream.clone())
    }

    fn read_output_line(self: &Rc<Self>, stream_name: &'static str) {
        let Some(stream) = self.stream(stream_name) else {
            return;
        };
        let runtime = Rc::clone(self);
        stream.read_line_utf8_async(
            glib::Priority::DEFAULT,
            gio::Cancellable::NONE,
            move |result| runtime.handle_output(result, stream_name),
        );
    }

    fn handle_output(
        self: &Rc<Self>,
        result: Result<Option<glib::GString>, glib::Error>,
        stream_name: &'static str,
    ) {
        let output = match result {
            // I/O error or decode failure.
            Err(error) => {
                // A decode error only fails its own line, so keep reading. Any
                // other error means the stream is broken, and re-reading it would
                // fail the same way.
                if error.matches(glib::ConvertError::IllegalSequence) {
                    log::warn!(
                        "Skipping undecodable {stream_name} line for {}",
                        self.ext_id
                    );
                    self.read_output_line(stream_name);
                    return;
                }
                log::error!(
                    "Failed to read {stream_name} line for {}: {error}",
                    self.ext_id
                );
                return;
            }
            // Only EOF ends the stream.
            Ok(None) => return,
            Ok(Some(line)) => line.to_string(),
        };

        // A blank line reads as "" and must keep the loop going, but is not
        // emitted: `recent_errors` holds one line, which a blank would evict.
        if !output.is_empty() {
            let message = self.emit_output(&output, stream_name);
            if stream_name == "stderr" {
                let mut errors = self.recent_errors.borrow_mut();
                while errors.len() >= 1 {
                    errors.pop_front();
                }
                errors.push_back(message);
            }
        }
        self.read_output_line(stream_name);
    }

    /// Re-emit what the extension wrote through Ulauncher's logger. Returns the
    /// message.
    fn emit_output(&self, output: &str, stream_name: &str) -> String {
        // Rebuild the record Python would hand to its handlers, so the mirror and
        // the app logger both see the same fields.
        let wire = match log_wire::parse(output) {
            Some(record) => log_wire::LogRecord {
                // Sub-loggers of the extension's own logger are already namespaced.
                name: log_wire::namespace_name(&self.ext_id, &record.name),
                ..record
            },
            None => {
                // Unformatted stderr is a traceback or warning, and has to clear
                // the app's WARNING level.
                let levelno = if stream_name == "stderr" { 30 } else { 20 };
                log_wire::LogRecord::new(
                    &self.ext_id,
                    levelno,
                    // Python uses the stream name as the record's funcName, which
                    // its formatter shows in place of a source file.
                    "",
                    0,
                    stream_name,
                    output,
                )
            }
        };

        // A previewed extension's records are mirrored to the file the CLI tails,
        // in the wire format, so it can restore and color them itself.
        log_wire::write_preview_record(&self.ext_id, &wire);

        // `Logger.handle` in Python bypasses level filtering and only the handlers
        // decide, which is what `logger().log()` does here too.
        let level = log_level(wire.levelno);
        let args = format_args!("{}", wire.message);
        let mut builder = log::Record::builder();
        builder.target(&wire.name).level(level).args(args);
        if !wire.pathname.is_empty() {
            builder.file(Some(&wire.pathname));
        }
        if wire.lineno != 0 {
            builder.line(Some(wire.lineno));
        }
        log::logger().log(&builder.build());
        wire.message
    }

    /// Send an event to the extension, awaiting its reply under `request_id`.
    pub fn send_message(&self, message: &Json, request_id: Option<i64>) {
        self.msg_controller.send(&Json::Array(vec![
            message.clone(),
            request_id
                .map(|id| Json::Int(id as i128))
                .unwrap_or(Json::Null),
        ]));
        log::debug!(
            "Sent message to {}: {} (request_id={:?})",
            self.ext_id,
            crate::data::py_repr(message),
            request_id
        );
    }

    fn handle_message(self: &Rc<Self>, message: Json) {
        // The message went through the IPC JSON layer, which converts Results to
        // dicts; ExtensionMode rehydrates them.
        let valid = message
            .as_object()
            .is_some_and(|object| object.contains_key("name"));
        if !valid {
            log::warn!(
                "Extension {} sent invalid message format: {}",
                self.ext_id,
                crate::data::py_repr(&message)
            );
            return;
        }
        let Some(handler) = &self.message_handler else {
            return;
        };
        // Barrier: a raising handler must not unwind into Gio.
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| handler(message)));
        if outcome.is_err() {
            log::error!("Error handling message from extension {}", self.ext_id);
        }
    }

    fn handle_exit(self: &Rc<Self>) {
        self.msg_controller.close();

        if self.aborted.get() {
            self.run_exit_handler(ExitCause::Stopped, "Extension was stopped by the user");
            log::info!("Extension \"{}\" was stopped by the user", self.ext_id);
            return;
        }

        let uptime_seconds = now_seconds() - self.start_time;
        let error_msg = self
            .recent_errors
            .borrow()
            .iter()
            .cloned()
            .collect::<Vec<_>>()
            .join("\n");
        if error_msg.contains("ModuleNotFoundError") {
            if let Some(package_name) = missing_module_name(&error_msg) {
                if package_name == "ulauncher" {
                    self.run_exit_handler(ExitCause::MissingInternals, &error_msg);
                    return;
                }
                self.run_exit_handler(ExitCause::MissingModule, &package_name);
                return;
            }
        }
        if uptime_seconds < 1.0 {
            log::error!(
                "Extension \"{}\" terminated before it could start",
                self.ext_id
            );
            self.run_exit_handler(ExitCause::Terminated, &error_msg);
            return;
        }

        self.run_exit_handler(ExitCause::Exited, &error_msg);
    }

    fn run_exit_handler(&self, cause: ExitCause, message: &str) {
        // Barrier: a raising handler must not unwind into Gio.
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            (self.exit_handler)(cause, message)
        }));
        if outcome.is_err() {
            log::error!("Error handling exit of extension {}", self.ext_id);
        }
    }

    /// Drop the parent socket and the controller (used when a runtime is
    /// discarded before exit).
    pub fn close(&self) {
        self.msg_controller.close();
    }
}

impl Drop for ExtensionRuntime {
    fn drop(&mut self) {
        // The controller's cleanup closes the socket, but dropping a runtime
        // that never exited must not leave it open.
        let _ = self.parent_socket.borrow_mut().take();
    }
}

fn now_seconds() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs_f64())
        .unwrap_or(0.0)
}

/// `re.search(r"No module named '([^']+)'", msg)`, returning the first capture.
fn missing_module_name(message: &str) -> Option<String> {
    const NEEDLE: &str = "No module named '";
    let start = message.find(NEEDLE)? + NEEDLE.len();
    let rest = &message[start..];
    let end = rest.find('\'')?;
    if end == 0 {
        return None;
    }
    Some(rest[..end].to_string())
}

/// Python level numbers to the `log` crate's levels.
fn log_level(levelno: i32) -> log::Level {
    match levelno {
        // DEBUG (10) and below.
        i32::MIN..=10 => log::Level::Debug,
        // INFO (20).
        11..=20 => log::Level::Info,
        // WARNING (30).
        21..=30 => log::Level::Warn,
        // ERROR (40) and CRITICAL (50).
        _ => log::Level::Error,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_module_is_extracted() {
        let message =
            "Traceback (most recent call last):\nModuleNotFoundError: No module named 'requests'";
        assert_eq!(missing_module_name(message).as_deref(), Some("requests"));
        let nested = "ModuleNotFoundError: No module named 'pkg.sub'";
        assert_eq!(missing_module_name(nested).as_deref(), Some("pkg.sub"));
        assert_eq!(missing_module_name("No module named ''"), None);
        assert_eq!(missing_module_name("nothing here"), None);
    }

    #[test]
    fn level_numbers_map_to_log_levels() {
        assert_eq!(log_level(10), log::Level::Debug);
        assert_eq!(log_level(20), log::Level::Info);
        assert_eq!(log_level(30), log::Level::Warn);
        assert_eq!(log_level(40), log::Level::Error);
        assert_eq!(log_level(50), log::Level::Error);
    }

    #[test]
    fn send_message_encodes_the_envelope() {
        // The envelope is `[event, request_id]`, with a JSON null for notifications.
        let (parent, mut peer) = UnixStream::pair().unwrap();
        let controller = SocketMsgController::new(parent.as_raw_fd(), None);
        let event = crate::json::parse_py(r#"{"type": "event:unload"}"#).unwrap();
        controller.send(&Json::Array(vec![event, Json::Null]));
        use std::io::Read;
        peer.set_read_timeout(Some(std::time::Duration::from_millis(500)))
            .unwrap();
        let mut buffer = [0_u8; 1024];
        let read = peer.read(&mut buffer).unwrap();
        let line = String::from_utf8_lossy(&buffer[..read]);
        assert_eq!(line.trim_end(), r#"[{"type": "event:unload"}, null]"#);
    }
}
