//! Killing a running Ulauncher v5 instance, mirroring
//! `ulauncher/utils/v5_killer.py`.
//!
//! v5 and v6 share the settings, extension preferences and the extensions
//! directory, so running both corrupts the config and starts every extension
//! twice. v5 refuses to start while v6 runs, so only v6 kills.

use crate::dbus;

pub const V5_SERVICE_NAME: &str = "net.launchpad.ulauncher";

/// Terminate the v5 instance over D-Bus, if one is running.
pub fn kill_ulauncher_v5() {
    let pid = match dbus::get_app_pid(V5_SERVICE_NAME) {
        Ok(Some(pid)) => pid,
        // No session bus to ask, so there is nothing running to kill either.
        Err(_) => return,
        Ok(None) => return,
    };
    log::info!("Ulauncher v5 is running with PID: {pid}. Killing...");
    terminate(pid);
}

/// `kill -TERM pid`, reporting what happened.
fn terminate(pid: i32) {
    match unsafe { libc::kill(pid, libc::SIGTERM) } {
        0 => log::info!("PID: {pid} killed."),
        _ => {
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() == Some(libc::ESRCH) {
                log::info!("Process with PID {pid} not found (already dead?).");
            } else {
                log::info!("Failed to kill process: {error}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn service_name_matches_v5() {
        assert_eq!(V5_SERVICE_NAME, "net.launchpad.ulauncher");
    }

    #[test]
    fn an_already_dead_pid_is_reported_instead_of_failing() {
        // The bus lookup is deliberately not exercised here: asking the session
        // bus would terminate the Ulauncher v5 instance of whoever runs the
        // suite, which is exactly what this module does for real.
        let mut child = std::process::Command::new("/bin/true").spawn().unwrap();
        let pid = child.id() as i32;
        child.wait().unwrap();
        terminate(pid);
    }
}
