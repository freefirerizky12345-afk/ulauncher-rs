//! Detached process launching, mirroring `ulauncher/utils/launch_detached.py`.
//!
//! The child is moved into its own session so it survives Ulauncher exiting, and
//! it is handed to systemd when the daemon runs as a user unit (otherwise the unit
//! would track the child as part of its cgroup and kill it on restart).

use std::collections::BTreeMap;
use std::ffi::CString;

use crate::data::Fallible;
use crate::systemd_controller::SystemdController;

/// Take session leader status and, when attached to a terminal, point the standard
/// file descriptors at `/dev/null` so Ctrl-C on the terminal doesn't reach the app.
///
/// Runs between fork and exec, so it may only use async-signal-safe calls.
unsafe extern "C" fn detach_child(_data: glib::ffi::gpointer) {
    unsafe {
        libc::setsid();
        if libc::isatty(libc::STDOUT_FILENO) == 1 {
            let null = libc::open(c"/dev/null".as_ptr(), libc::O_RDWR);
            if null >= 0 {
                libc::dup2(null, libc::STDIN_FILENO);
                libc::dup2(null, libc::STDOUT_FILENO);
                libc::dup2(null, libc::STDERR_FILENO);
                if null > libc::STDERR_FILENO {
                    libc::close(null);
                }
            }
        }
    }
}

/// Run `cmd` in a detached child, optionally inside `working_dir`.
///
/// A failure to spawn is logged: there is no caller that could report it, and the
/// app the user asked for just doesn't appear.
pub fn launch_detached(
    cmd: Vec<String>,
    working_dir: Option<&str>,
    startup_notify_id: Option<&str>,
) {
    let controller = SystemdController::new("ulauncher");
    let status = controller.status();
    let use_systemd_run = matches!(&status, Fallible::Ok(value) if value.is_active());
    let cmd = if use_systemd_run {
        let mut wrapped = vec![
            "systemd-run".to_string(),
            "--user".to_string(),
            "--scope".to_string(),
        ];
        wrapped.extend(cmd);
        wrapped
    } else {
        cmd
    };

    // Keep GDK apps from being forced into X11 because Ulauncher itself needed X11.
    let mut env: BTreeMap<String, String> = std::env::vars().collect();
    if env.get("GDK_BACKEND").map(String::as_str) != Some("wayland") {
        env.remove("GDK_BACKEND");
    }
    // Same as GLib sets: X11 apps read the first, Wayland apps the second.
    if let Some(startup_notify_id) = startup_notify_id {
        env.insert(
            "DESKTOP_STARTUP_ID".to_string(),
            startup_notify_id.to_string(),
        );
        env.insert(
            "XDG_ACTIVATION_TOKEN".to_string(),
            startup_notify_id.to_string(),
        );
    }

    let envp: Vec<String> = env
        .iter()
        .map(|(key, value)| format!("{key}={value}"))
        .collect();
    let argv: Vec<CString> = cmd
        .iter()
        .filter_map(|arg| CString::new(arg.as_str()).ok())
        .collect();
    let envp_c: Vec<CString> = envp
        .iter()
        .filter_map(|entry| CString::new(entry.as_str()).ok())
        .collect();
    let argv_ptrs: Vec<*mut libc::c_char> = argv
        .iter()
        .map(|arg| arg.as_ptr() as *mut libc::c_char)
        .chain(std::iter::once(std::ptr::null_mut()))
        .collect();
    let envp_ptrs: Vec<*mut libc::c_char> = envp_c
        .iter()
        .map(|entry| entry.as_ptr() as *mut libc::c_char)
        .chain(std::iter::once(std::ptr::null_mut()))
        .collect();
    let working_dir_c = working_dir.and_then(|dir| CString::new(dir).ok());

    let flags = glib::SpawnFlags::SEARCH_PATH_FROM_ENVP | glib::SpawnFlags::SEARCH_PATH;
    let detach = !use_systemd_run;
    let mut child_pid: libc::pid_t = 0;
    let mut error: *mut glib::ffi::GError = std::ptr::null_mut();
    let ok = unsafe {
        glib::ffi::g_spawn_async(
            working_dir_c
                .as_ref()
                .map(|dir| dir.as_ptr())
                .unwrap_or(std::ptr::null()),
            argv_ptrs.as_ptr() as *mut *mut libc::c_char,
            envp_ptrs.as_ptr() as *mut *mut libc::c_char,
            flags.bits(),
            if detach { Some(detach_child) } else { None },
            std::ptr::null_mut(),
            &mut child_pid,
            &mut error,
        )
    };
    if ok == glib::ffi::GFALSE {
        let message = if error.is_null() {
            "unknown error".to_string()
        } else {
            // `g_spawn_async` hands the caller a fresh GError, so taking full
            // ownership lets its Drop free it exactly once.
            let error: glib::Error = unsafe { glib::translate::from_glib_full(error) };
            error.to_string()
        };
        log::error!("Could not launch \"{}\": {message}", cmd.join(" "));
    }
}

/// Open a path or URL with the desktop's default handler.
pub fn open_detached(path_or_url: &str) {
    launch_detached(
        vec!["xdg-open".to_string(), path_or_url.to_string()],
        None,
        None,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launching_a_missing_binary_does_not_panic() {
        // `g_spawn_async` reports the failure through the GError out-parameter.
        launch_detached(
            vec!["definitely-not-a-real-binary-xyz".to_string()],
            None,
            None,
        );
    }

    #[test]
    fn launching_true_succeeds() {
        launch_detached(vec!["true".to_string()], Some("/"), None);
    }

    #[test]
    fn capture_round_trip() {
        // Validate the argv/envp marshalling itself: spawn `sh -c` writing a file.
        let dir = std::env::temp_dir().join(format!("ulauncher-rs-launch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let marker = dir.join("marker");
        launch_detached(
            vec![
                "sh".to_string(),
                "-c".to_string(),
                format!("printf launched > {}", marker.display()),
            ],
            Some(&dir.to_string_lossy()),
            None,
        );
        // The child is detached, so poll briefly for the marker.
        let start = std::time::Instant::now();
        while start.elapsed() < std::time::Duration::from_secs(5) && !marker.exists() {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(marker.exists(), "detached child never ran");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
