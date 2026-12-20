//! Callback-based subprocess helpers, mirroring `ulauncher/utils/subprocess_utils.py`.
//!
//! `run_command` stays async like the Python version: the result is delivered on
//! the thread-default main context, and a spawn failure is reported synchronously,
//! so a caller driving a private main loop is never left waiting.

use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq)]
pub enum CommandError {
    /// The process could not be started (`GLib.Error` in the Python version).
    Spawn(String),
    /// The process exited with a non-zero status or was killed by a signal.
    CalledProcess {
        status: i32,
        cmd: Vec<String>,
        stdout: String,
        stderr: String,
    },
    /// Reading the process output failed.
    Communicate(String),
}

impl CommandError {
    pub fn status(&self) -> Option<i32> {
        match self {
            CommandError::CalledProcess { status, .. } => Some(*status),
            _ => None,
        }
    }
}

impl std::fmt::Display for CommandError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CommandError::Spawn(message) => f.write_str(message),
            CommandError::CalledProcess { status, cmd, .. } => write!(
                f,
                "Command {:?} returned non-zero exit status {}.",
                cmd, status
            ),
            CommandError::Communicate(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for CommandError {}

pub type CommandDone = Box<dyn FnOnce(Result<String, CommandError>) + 'static>;

fn gdk_backend_should_be_removed() -> bool {
    std::env::var("GDK_BACKEND").ok().as_deref() != Some("wayland")
}

/// Run a one-shot command and deliver its stdout, mirroring `run_command`.
pub fn run_command(cmd: Vec<String>, cwd: Option<PathBuf>, on_done: CommandDone) {
    let launcher = gio::SubprocessLauncher::new(
        gio::SubprocessFlags::STDOUT_PIPE | gio::SubprocessFlags::STDERR_PIPE,
    );
    if gdk_backend_should_be_removed() {
        launcher.unsetenv("GDK_BACKEND");
    }
    if let Some(cwd) = cwd.as_deref() {
        launcher.set_cwd(cwd);
    }
    let argv: Vec<&std::ffi::OsStr> = cmd
        .iter()
        .map(|arg| std::ffi::OsStr::new(arg.as_str()))
        .collect();
    let process = match launcher.spawn(&argv) {
        Ok(process) => process,
        Err(error) => {
            // Python reports this synchronously; keep that so private loops see it.
            on_done(Err(CommandError::Spawn(error.to_string())));
            return;
        }
    };

    let process_for_callback = process.clone();
    process.communicate_utf8_async(None, gio::Cancellable::NONE, move |result| {
        match result {
            Err(error) => on_done(Err(CommandError::Communicate(error.to_string()))),
            Ok((stdout, stderr)) => {
                let stdout = stdout.map(|value| value.to_string()).unwrap_or_default();
                let stderr = stderr.map(|value| value.to_string()).unwrap_or_default();
                if !process_for_callback.is_successful() {
                    // A killed process reports its signal as a negative status, like subprocess does.
                    let status = if process_for_callback.has_exited() {
                        process_for_callback.exit_status()
                    } else {
                        -process_for_callback.term_sig()
                    };
                    on_done(Err(CommandError::CalledProcess {
                        status,
                        cmd,
                        stdout,
                        stderr,
                    }));
                    return;
                }
                on_done(Ok(stdout));
            }
        }
    });
}

/// Synchronous convenience wrapper used by the installer and the CLI, where the
/// caller is already inside a callback chain and cannot pump a loop.
///
/// Python keeps everything async because it runs on the GTK thread. Blocking here
/// is safe because git and downloads are short-lived, and the CLI has no loop of
/// its own at those call sites.
pub fn run_command_blocking(cmd: &[String], cwd: Option<&Path>) -> Result<String, CommandError> {
    let mut command = std::process::Command::new(&cmd[0]);
    command.args(&cmd[1..]);
    if let Some(cwd) = cwd {
        command.current_dir(cwd);
    }
    if gdk_backend_should_be_removed() {
        command.env_remove("GDK_BACKEND");
    }
    let output = command
        .output()
        .map_err(|error| CommandError::Spawn(error.to_string()))?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    if !output.status.success() {
        return Err(CommandError::CalledProcess {
            status: output.status.code().unwrap_or(-1),
            cmd: cmd.to_vec(),
            stdout,
            stderr,
        });
    }
    Ok(stdout)
}

pub type DownloadDone = Box<dyn FnOnce(Result<PathBuf, DownloadError>) + Send + 'static>;

#[derive(Debug, Clone)]
pub enum DownloadError {
    UnsupportedUrl(String),
    Network(String),
    Io(String),
}

impl std::fmt::Display for DownloadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DownloadError::UnsupportedUrl(url) => write!(f, "unsupported URL: {url}"),
            DownloadError::Network(message) | DownloadError::Io(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for DownloadError {}

/// Download `url` to `dest_path` without blocking the caller, mirroring `download_file`.
///
/// Python spawns `urllib.request` in a subprocess to avoid a libsoup/gvfs
/// dependency. The Rust port already links TLS through `ureq`, so it downloads on
/// a worker thread and hops back to the caller's main context.
pub fn download_file(url: String, dest_path: PathBuf, on_done: DownloadDone) {
    let context = glib::MainContext::ref_thread_default();
    if let Some(path) = url.strip_prefix("file://") {
        let source = PathBuf::from(percent_decode(path));
        let dest = dest_path.clone();
        std::thread::spawn(move || {
            let result = std::fs::copy(&source, &dest)
                .map(|_| dest)
                .map_err(|error| DownloadError::Io(error.to_string()));
            context.invoke(move || on_done(result));
        });
        return;
    }
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        on_done(Err(DownloadError::UnsupportedUrl(url)));
        return;
    }
    std::thread::spawn(move || {
        let result = download_http(&url, &dest_path).map(|_| dest_path);
        context.invoke(move || on_done(result));
    });
}

fn download_http(url: &str, dest_path: &Path) -> Result<(), DownloadError> {
    let response = ureq::get(url)
        .timeout(std::time::Duration::from_secs(30))
        .call()
        .map_err(|error| DownloadError::Network(error.to_string()))?;
    let mut reader = response.into_reader();
    let mut file =
        std::fs::File::create(dest_path).map_err(|error| DownloadError::Io(error.to_string()))?;
    std::io::copy(&mut reader, &mut file).map_err(|error| DownloadError::Io(error.to_string()))?;
    Ok(())
}

/// Synchronous download used by the installer worker thread.
///
/// Python always runs this off the main loop through `download_file`; the worker
/// keeps that property while letting the install steps stay sequential.
pub fn download_file_blocking(url: &str, dest_path: &Path) -> Result<(), DownloadError> {
    if let Some(path) = url.strip_prefix("file://") {
        let source = PathBuf::from(percent_decode(path));
        std::fs::copy(&source, dest_path)
            .map(|_| ())
            .map_err(|error| DownloadError::Io(error.to_string()))?;
        return Ok(());
    }
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err(DownloadError::UnsupportedUrl(url.to_string()));
    }
    download_http(url, dest_path)
}

fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[index + 1..index + 3]).ok();
            if let Some(hex) = hex {
                if let Ok(byte) = u8::from_str_radix(hex, 16) {
                    output.push(byte);
                    index += 3;
                    continue;
                }
            }
        }
        output.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&output).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Drive a callback-based helper under a private main loop, like the Python tests do.
    fn drive<F>(start: F) -> Result<String, CommandError>
    where
        F: FnOnce(CommandDone),
    {
        use glib::translate::ToGlibPtr;

        let context = glib::MainContext::new();
        // `with_thread_default` also acquires the context, which would deadlock the
        // loop below; push it manually instead.
        unsafe { glib::ffi::g_main_context_push_thread_default(context.to_glib_none().0) };
        let loop_ = glib::MainLoop::new(Some(&context), false);
        let loop_clone = loop_.clone();
        let boxed: std::rc::Rc<std::cell::RefCell<Option<Result<String, CommandError>>>> =
            std::rc::Rc::new(std::cell::RefCell::new(None));
        let boxed_clone = std::rc::Rc::clone(&boxed);
        start(Box::new(move |result| {
            *boxed_clone.borrow_mut() = Some(result);
            loop_clone.quit();
        }));
        if boxed.borrow().is_none() {
            loop_.run();
        }
        unsafe { glib::ffi::g_main_context_pop_thread_default(context.to_glib_none().0) };
        let result = boxed.borrow_mut().take();
        result.expect("callback did not fire")
    }

    #[test]
    fn success_returns_stdout() {
        let result = drive(|done| {
            run_command(
                vec![
                    "sh".to_string(),
                    "-c".to_string(),
                    "printf hello".to_string(),
                ],
                None,
                done,
            )
        });
        assert_eq!(result.unwrap(), "hello");
    }

    #[test]
    fn non_zero_exit_is_an_error() {
        let result = drive(|done| {
            run_command(
                vec!["sh".to_string(), "-c".to_string(), "exit 3".to_string()],
                None,
                done,
            )
        });
        let error = result.unwrap_err();
        assert_eq!(error.status(), Some(3));
        assert!(matches!(error, CommandError::CalledProcess { .. }));
    }

    #[test]
    fn spawn_failure_is_reported_synchronously() {
        let result = drive(|done| {
            run_command(
                vec!["definitely-not-a-real-binary-xyz".to_string()],
                None,
                done,
            )
        });
        assert!(matches!(result, Err(CommandError::Spawn(_))));
    }

    #[test]
    fn cwd_is_respected() {
        let result = drive(|done| {
            run_command(
                vec!["sh".to_string(), "-c".to_string(), "pwd".to_string()],
                Some(PathBuf::from("/")),
                done,
            )
        });
        assert_eq!(result.unwrap().trim(), "/");
    }

    #[test]
    fn blocking_runner_matches_async_one() {
        let output = run_command_blocking(
            &["sh".to_string(), "-c".to_string(), "printf hi".to_string()],
            None,
        )
        .unwrap();
        assert_eq!(output, "hi");
        let error = run_command_blocking(
            &["sh".to_string(), "-c".to_string(), "exit 4".to_string()],
            None,
        )
        .unwrap_err();
        assert_eq!(error.status(), Some(4));
    }
}
