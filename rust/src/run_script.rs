//! Script execution for shortcuts, mirroring:
//! - `ulauncher/modes/shortcuts/run_script.py`
//! - `ulauncher/modes/shortcuts/run_shortcut.py`

use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::internals::{close_window, open_effect, Effect};
use crate::shlex_py;
use crate::subprocess_utils::{run_command, CommandError};

const TEMP_PREFIX: &str = "ulauncher_run_script_";

/// `tempfile.NamedTemporaryFile(mode="w", prefix="ulauncher_run_script_", delete=False)`
/// plus `os.fchmod(fd, 0o700)`.
///
/// The mode is set after creation because `open(2)` applies the umask, and
/// Python's `fchmod` deliberately does not.
fn write_temp_script(script: &str) -> std::io::Result<PathBuf> {
    static COUNTER: AtomicU64 = AtomicU64::new(0);

    let dir = std::env::temp_dir();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let mut last_error = None;
    for _ in 0..32 {
        let sequence = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!(
            "{TEMP_PREFIX}{}-{nanos}-{sequence}",
            std::process::id()
        ));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
        {
            Ok(mut file) => {
                file.set_permissions(std::fs::Permissions::from_mode(0o700))?;
                file.write_all(script.as_bytes())?;
                return Ok(path);
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                last_error = Some(error);
            }
            Err(error) => return Err(error),
        }
    }
    Err(last_error.unwrap_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "could not create a temporary file",
        )
    }))
}

/// Run `script` through `/bin/sh`, deleting the temporary file once it exits.
///
/// Runs via `Gio.Subprocess` (not a blocking call) because the script may launch
/// long-running or blocking processes like pkexec (issue 1299).
pub fn run_script(script: &str, arg: &str) {
    let file_path = match write_temp_script(script) {
        Ok(path) => path,
        Err(error) => {
            log::error!("Failed to create a temporary file for the script: {error}");
            return;
        }
    };
    log::debug!("Running a script from {}", file_path.display());

    let path_str = file_path.to_string_lossy().into_owned();
    // `sh -c` invokes the temp file directly. If the kernel returns ENOEXEC
    // (shebang-less script or unrecognised format), the shell falls back to
    // interpreting it as a shell script.
    let mut command = shlex_py::quote(&path_str);
    if !arg.is_empty() {
        // Only append when set, so a script invoked without an argument sees no
        // positional parameters ($# == 0) rather than a single empty one.
        command.push(' ');
        command.push_str(&shlex_py::quote(arg));
    }

    let cleanup_path = file_path.clone();
    run_command(
        vec!["/bin/sh".to_string(), "-c".to_string(), command],
        None,
        Box::new(move |result| {
            match result {
                Ok(output) => log::debug!("Script output:\n{output}"),
                Err(CommandError::CalledProcess {
                    status,
                    stdout,
                    stderr,
                    ..
                }) => {
                    // stderr/output are already text; prefer stderr.
                    let output = if stderr.is_empty() { stdout } else { stderr };
                    log::warn!(
                        "Script {} exited with non-zero return code {}:\n{}",
                        cleanup_path.display(),
                        status,
                        output.trim()
                    );
                }
                Err(error) => {
                    log::warn!("Failed to run script {}: {error}", cleanup_path.display())
                }
            }
            log::debug!("Deleting a temporary file {}", cleanup_path.display());
            if let Err(error) = std::fs::remove_file(&cleanup_path) {
                log::warn!(
                    "Could not delete the temporary file {}: {error}",
                    cleanup_path.display()
                );
            }
        }),
    );
}

/// `re.match(r"^http(s)?://", command)`: a prefix match, not a full match.
fn is_http_url(command: &str) -> bool {
    command.starts_with("http://") || command.starts_with("https://")
}

/// Run a shortcut command, returning the effect that follows it.
pub fn run_shortcut(command: &str, arg: Option<&str>) -> Effect {
    let mut command = command.trim().to_string();
    if let Some(arg) = arg.filter(|arg| !arg.is_empty()) {
        command = command.replace("%s", arg);
    }
    if is_http_url(&command) {
        return match open_effect(command) {
            Ok(effect) => effect,
            Err(error) => {
                log::error!("{error}");
                Effect::DoNothing
            }
        };
    }
    run_script(&command, arg.unwrap_or(""));
    close_window()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn http_shortcuts_open_instead_of_running() {
        let effect = run_shortcut("  https://google.com/search?q=%s  ", Some("rust"));
        match effect {
            Effect::Open(path) => assert_eq!(path, "https://google.com/search?q=rust"),
            other => panic!("expected an open effect, got {other:?}"),
        }
    }

    #[test]
    fn temp_script_is_private_and_removed_by_the_caller() {
        let path = write_temp_script("#!/bin/sh\necho hi\n").unwrap();
        let metadata = std::fs::metadata(&path).unwrap();
        assert_eq!(metadata.permissions().mode() & 0o777, 0o700);
        assert!(path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with(TEMP_PREFIX));
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "#!/bin/sh\necho hi\n"
        );
        std::fs::remove_file(&path).unwrap();
    }
}
