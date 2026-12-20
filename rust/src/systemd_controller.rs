//! systemd user unit control, mirroring `ulauncher/utils/systemd_controller.py`.
//!
//! `systemctl_run` is injectable so tests can drive the reload/retry flow without
//! spawning processes, the way the Python tests patch it.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use crate::data::Fallible;

/// Result of one `systemctl --user` invocation. The error string is the detail
/// Python puts in `Err`, already logged at the call site.
pub type SystemctlRun = Arc<dyn Fn(&[String]) -> Fallible<String, String> + Send + Sync>;

fn default_runner() -> SystemctlRun {
    Arc::new(|args: &[String]| {
        let mut cmd = vec!["systemctl".to_string(), "--user".to_string()];
        cmd.extend(args.iter().cloned());
        let output = std::process::Command::new(&cmd[0]).args(&cmd[1..]).output();
        match output {
            Ok(output) => {
                let stdout = String::from_utf8_lossy(&output.stdout);
                let stderr = String::from_utf8_lossy(&output.stderr);
                if output.status.success() {
                    Fallible::Ok(stdout.trim_end().to_string())
                } else {
                    let detail = {
                        let trimmed = stderr.trim();
                        if trimmed.is_empty() {
                            stdout.trim().to_string()
                        } else {
                            trimmed.to_string()
                        }
                    };
                    let detail = if detail.is_empty() {
                        format!("exit code {}", output.status.code().unwrap_or(-1))
                    } else {
                        detail
                    };
                    log::warn!(
                        "systemctl --user {} failed ({}): {}",
                        args.join(" "),
                        output.status.code().unwrap_or(-1),
                        detail
                    );
                    Fallible::Err(detail)
                }
            }
            Err(error) => {
                log::warn!("systemctl --user {} failed: {}", args.join(" "), error);
                Fallible::Err(error.to_string())
            }
        }
    })
}

/// Point-in-time snapshot of a unit's `systemctl show` properties.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SystemdUnitStatus {
    lines: Vec<String>,
}

impl SystemdUnitStatus {
    pub fn new(lines: Vec<String>) -> Self {
        Self { lines }
    }

    fn has(&self, needle: &str) -> bool {
        self.lines.iter().any(|line| line == needle)
    }

    pub fn can_start(&self) -> bool {
        self.has("CanStart=yes")
    }

    pub fn is_active(&self) -> bool {
        self.has("ActiveState=active")
    }

    pub fn is_enabled(&self) -> bool {
        self.has("UnitFileState=enabled")
    }
}

pub struct SystemdController {
    unit: String,
    supported: bool,
    runner: SystemctlRun,
}

impl SystemdController {
    pub fn new(unit: impl Into<String>) -> Self {
        Self {
            unit: unit.into(),
            supported: crate::library::which("systemctl").is_some(),
            runner: default_runner(),
        }
    }

    /// Inject a runner (tests, or a caller that already has a command queue).
    pub fn with_runner(unit: impl Into<String>, supported: bool, runner: SystemctlRun) -> Self {
        Self {
            unit: unit.into(),
            supported,
            runner,
        }
    }

    pub fn unit(&self) -> &str {
        &self.unit
    }

    /// Snapshot of unit state from a single `systemctl show`, reloading the
    /// daemon first when systemd asks for it.
    pub fn status(&self) -> Fallible<SystemdUnitStatus, String> {
        if !self.supported {
            return Fallible::Ok(SystemdUnitStatus::default());
        }
        let run = |args: &[&str]| {
            let owned: Vec<String> = args.iter().map(|arg| (*arg).to_string()).collect();
            (self.runner)(&owned)
        };
        let result = run(&["show", &self.unit]);
        let output = match result {
            Fallible::Ok(output) => output,
            Fallible::Err(error) => return Fallible::Err(error),
        };
        if output.lines().any(|line| line == "NeedDaemonReload=yes") {
            log::info!("Reloading systemd daemon");
            match run(&["daemon-reload"]) {
                Fallible::Ok(_) => {}
                Fallible::Err(error) => return Fallible::Err(error),
            }
            match run(&["show", &self.unit]) {
                Fallible::Ok(output) => {
                    return Fallible::Ok(SystemdUnitStatus::new(
                        output.lines().map(str::to_string).collect(),
                    ));
                }
                Fallible::Err(error) => return Fallible::Err(error),
            }
        }
        Fallible::Ok(SystemdUnitStatus::new(
            output.lines().map(str::to_string).collect(),
        ))
    }

    /// Ask systemd to restart the unit. `no_block` is required whenever the
    /// caller itself runs inside the unit.
    pub fn restart(&self, no_block: bool) -> Fallible<(), String> {
        if !self.supported {
            return Fallible::Err("systemctl not found".to_string());
        }
        let mut args: Vec<String> = Vec::new();
        if no_block {
            args.push("--no-block".to_string());
        }
        args.push("restart".to_string());
        args.push(self.unit.clone());
        match (self.runner)(&args) {
            Fallible::Ok(_) => Fallible::Ok(()),
            Fallible::Err(error) => Fallible::Err(error),
        }
    }

    pub fn stop(&self) {
        if self.supported {
            (self.runner)(&["stop".to_string(), self.unit.clone()]);
        }
    }

    /// Enable or disable the unit. Enabling checks that autostart is allowed.
    pub fn toggle(&self, status: bool) -> Result<(), String> {
        if status {
            match self.status() {
                Fallible::Err(error) => {
                    return Err(format!("Could not query autostart status: {error}"));
                }
                Fallible::Ok(value) if !value.can_start() => {
                    return Err("Autostart is not allowed".to_string());
                }
                Fallible::Ok(_) => {}
            }
        }
        let verb = if status { "reenable" } else { "disable" };
        Ok(
            match (self.runner)(&[verb.to_string(), self.unit.clone()]) {
                Fallible::Ok(_) => (),
                Fallible::Err(error) => {
                    log::warn!("Could not {verb} {}: {}", self.unit, error);
                }
            },
        )
    }
}

/// Cache the "is the ulauncher unit active" answer for the life of the process.
///
/// `launch_detached` asks on every launch, and the answer only changes when the
/// daemon itself restarts, which also drops this cache.
pub struct ActiveUnitCache {
    checked: AtomicBool,
    active: AtomicBool,
    lock: Mutex<()>,
}

impl Default for ActiveUnitCache {
    fn default() -> Self {
        Self {
            checked: AtomicBool::new(false),
            active: AtomicBool::new(false),
            lock: Mutex::new(()),
        }
    }
}

impl ActiveUnitCache {
    pub fn get(&self, controller: &SystemdController) -> bool {
        if self.checked.load(Ordering::Acquire) {
            return self.active.load(Ordering::Acquire);
        }
        let _guard = self.lock.lock().unwrap();
        if self.checked.load(Ordering::Acquire) {
            return self.active.load(Ordering::Acquire);
        }
        let active = match controller.status() {
            Fallible::Ok(status) => status.is_active(),
            Fallible::Err(_) => false,
        };
        self.active.store(active, Ordering::Release);
        self.checked.store(true, Ordering::Release);
        active
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex as StdMutex;

    fn recorder(
        replies: Vec<Fallible<String, String>>,
    ) -> (SystemctlRun, Arc<StdMutex<Vec<Vec<String>>>>) {
        let calls = Arc::new(StdMutex::new(Vec::new()));
        let calls_clone = Arc::clone(&calls);
        let replies = Arc::new(StdMutex::new(replies.into_iter().collect::<Vec<_>>()));
        let runner: SystemctlRun = Arc::new(move |args: &[String]| {
            calls_clone.lock().unwrap().push(args.to_vec());
            let mut replies = replies.lock().unwrap();
            if replies.is_empty() {
                Fallible::Ok(String::new())
            } else {
                replies.remove(0)
            }
        });
        (runner, calls)
    }

    fn make_controller(
        replies: Vec<Fallible<String, String>>,
    ) -> (SystemdController, Arc<StdMutex<Vec<Vec<String>>>>) {
        let (runner, calls) = recorder(replies);
        (
            SystemdController::with_runner("ulauncher", true, runner),
            calls,
        )
    }

    #[test]
    fn status_reads_properties() {
        let status = SystemdUnitStatus::new(vec![
            "ActiveState=active".to_string(),
            "CanStart=yes".to_string(),
            "UnitFileState=enabled".to_string(),
        ]);
        assert!(status.is_active());
        assert!(status.can_start());
        assert!(status.is_enabled());
        assert!(!SystemdUnitStatus::default().is_active());
    }

    #[test]
    fn status_parses_show_output() {
        let (controller, _) = make_controller(vec![Fallible::Ok(
            "ActiveState=active\nCanStart=yes".to_string(),
        )]);
        let status = controller.status().ok().unwrap();
        assert!(status.is_active());
        assert!(status.can_start());
    }

    #[test]
    fn status_returns_err_when_show_fails() {
        let (controller, _) = make_controller(vec![Fallible::Err("dbus down".to_string())]);
        assert_eq!(controller.status(), Fallible::Err("dbus down".to_string()));
    }

    #[test]
    fn status_reloads_daemon_before_retrying() {
        let (controller, calls) = make_controller(vec![
            Fallible::Ok("NeedDaemonReload=yes".to_string()),
            Fallible::Ok(String::new()),
            Fallible::Ok("ActiveState=active".to_string()),
        ]);
        let status = controller.status().ok().unwrap();
        assert!(status.is_active());
        assert_eq!(
            *calls.lock().unwrap(),
            vec![
                vec!["show".to_string(), "ulauncher".to_string()],
                vec!["daemon-reload".to_string()],
                vec!["show".to_string(), "ulauncher".to_string()],
            ]
        );
    }

    #[test]
    fn status_returns_err_when_retry_fails() {
        let (controller, _) = make_controller(vec![
            Fallible::Ok("NeedDaemonReload=yes".to_string()),
            Fallible::Ok(String::new()),
            Fallible::Err("boom".to_string()),
        ]);
        assert_eq!(controller.status(), Fallible::Err("boom".to_string()));
    }

    #[test]
    fn status_returns_err_when_reload_fails() {
        let (controller, calls) = make_controller(vec![
            Fallible::Ok("NeedDaemonReload=yes".to_string()),
            Fallible::Err("reload failed".to_string()),
        ]);
        assert_eq!(
            controller.status(),
            Fallible::Err("reload failed".to_string())
        );
        assert_eq!(calls.lock().unwrap().len(), 2);
    }

    #[test]
    fn status_without_systemctl_is_ok() {
        let (runner, _) = recorder(vec![]);
        let controller = SystemdController::with_runner("ulauncher", false, runner);
        let status = controller.status().ok().unwrap();
        assert!(!status.is_active());
    }

    #[test]
    fn restart_returns_the_systemctl_result() {
        let (controller, calls) = make_controller(vec![Fallible::Ok(String::new())]);
        assert_eq!(controller.restart(false), Fallible::Ok(()));
        assert_eq!(
            *calls.lock().unwrap(),
            vec![vec!["restart".to_string(), "ulauncher".to_string()]]
        );

        let (controller, _) = make_controller(vec![Fallible::Err("boom".to_string())]);
        assert_eq!(controller.restart(false), Fallible::Err("boom".to_string()));
    }

    #[test]
    fn restart_passes_no_block() {
        let (controller, calls) = make_controller(vec![Fallible::Ok(String::new())]);
        controller.restart(true);
        assert_eq!(
            *calls.lock().unwrap(),
            vec![vec![
                "--no-block".to_string(),
                "restart".to_string(),
                "ulauncher".to_string()
            ]]
        );
    }

    #[test]
    fn restart_without_systemctl_is_err() {
        let (runner, _) = recorder(vec![]);
        let controller = SystemdController::with_runner("ulauncher", false, runner);
        assert!(controller.restart(false).is_err());
    }

    #[test]
    fn toggle_enables() {
        let (controller, calls) = make_controller(vec![Fallible::Ok("CanStart=yes".to_string())]);
        controller.toggle(true).unwrap();
        assert_eq!(
            *calls.lock().unwrap(),
            vec![
                vec!["show".to_string(), "ulauncher".to_string()],
                vec!["reenable".to_string(), "ulauncher".to_string()],
            ]
        );
    }

    #[test]
    fn toggle_raises_when_status_query_fails() {
        let (controller, _) = make_controller(vec![Fallible::Err("dbus down".to_string())]);
        let error = controller.toggle(true).unwrap_err();
        assert!(error.contains("dbus down"));
    }

    #[test]
    fn toggle_raises_when_unit_cannot_start() {
        let (controller, _) = make_controller(vec![Fallible::Ok("CanStart=no".to_string())]);
        let error = controller.toggle(true).unwrap_err();
        assert_eq!(error, "Autostart is not allowed");
    }

    #[test]
    fn toggle_disables_without_querying() {
        let (controller, calls) = make_controller(vec![]);
        controller.toggle(false).unwrap();
        assert_eq!(
            *calls.lock().unwrap(),
            vec![vec!["disable".to_string(), "ulauncher".to_string()]]
        );
    }

    #[test]
    fn active_unit_cache_queries_once() {
        let (controller, calls) = make_controller(vec![
            Fallible::Ok("ActiveState=active".to_string()),
            Fallible::Ok("ActiveState=inactive".to_string()),
        ]);
        let cache = ActiveUnitCache::default();
        assert!(cache.get(&controller));
        assert!(cache.get(&controller));
        assert_eq!(calls.lock().unwrap().len(), 1);
    }
}
