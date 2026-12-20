//! Parity checks for the application shell helpers, mirroring `tests/ui/test_app.py`.
//!
//! These exercise the GTK-free decision helpers used by `UlauncherApp`, so the
//! test binary does not need to initialise GTK.

use std::cell::Cell;
use std::fs::{File, FileTimes};
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use ulauncher_rs::data::Fallible;
use ulauncher_rs::systemd_controller::SystemdUnitStatus;
use ulauncher_rs::ui::app::{
    cleanup_staging_roots, needs_restart_for, plan_restart, window_destroyed_action,
    WindowDestroyedAction, WindowKey,
};

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "ulauncher-rs-app-parity-{name}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn backdate(path: &PathBuf, seconds_old: u64) {
    let time = SystemTime::now() - Duration::from_secs(seconds_old);
    let file = File::open(path).unwrap();
    file.set_times(FileTimes::new().set_modified(time)).unwrap();
}

#[test]
fn cleanup_sweeps_every_staging_root() {
    let root = temp_dir("cleanup");
    let roots: Vec<PathBuf> = ["staging-a", "staging-b"]
        .iter()
        .map(|name| root.join(name))
        .collect();
    for staging in &roots {
        std::fs::create_dir_all(staging.join("old-dir")).unwrap();
        std::fs::write(staging.join("old-file"), "stale").unwrap();
        std::fs::create_dir_all(staging.join("recent-dir")).unwrap();
        backdate(&staging.join("old-dir"), 7200);
        backdate(&staging.join("old-file"), 7200);
    }

    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64();
    cleanup_staging_roots(&roots, now);

    for staging in &roots {
        assert!(!staging.join("old-dir").exists());
        assert!(!staging.join("old-file").exists());
        assert!(staging.join("recent-dir").is_dir());
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn needs_restart_only_for_persistent_processes() {
    let cases = [
        // (persistent, backend_changed, expect_restart)
        (true, true, true),
        (true, false, false),
        (false, true, false),
    ];
    for (persistent, backend_changed, expect_restart) in cases {
        // Use an explicit external backend so preferred_backend is deterministic.
        let startup = if backend_changed {
            None
        } else {
            Some("wayland")
        };
        assert_eq!(
            needs_restart_for(persistent, startup, "system", Some("wayland")),
            expect_restart
        );
    }
}

#[test]
fn prefs_close_quits_normally_when_not_persistent() {
    // Non-persistent processes never request a restart, even if the backend changed.
    let needs_restart = needs_restart_for(false, None, "x11", None);
    assert!(!needs_restart);
    let action = window_destroyed_action(WindowKey::Preferences, false, false, needs_restart);
    assert_eq!(action, WindowDestroyedAction::ScheduleQuit);
    assert_ne!(action, WindowDestroyedAction::Restart);
}

#[test]
fn restart_decides_by_unit_state() {
    // (active, known, restart_accepted, expect_restart, expect_quit, expect_reexec)
    let cases = [
        (true, true, true, true, true, false),
        (true, true, false, true, false, false),
        (false, false, false, true, false, false),
        (false, true, false, false, true, true),
    ];
    for (active, known, restart_accepted, expect_restart, expect_quit, expect_reexec) in cases {
        let status = if known {
            let lines = if active {
                vec!["ActiveState=active".to_string()]
            } else {
                Vec::new()
            };
            Fallible::Ok(SystemdUnitStatus::new(lines))
        } else {
            Fallible::Err("unknown".to_string())
        };

        let called = Cell::new(false);
        let no_block = Cell::new(false);
        let plan = plan_restart(&status, |flag| {
            called.set(true);
            no_block.set(flag);
            if restart_accepted {
                Fallible::Ok(())
            } else {
                Fallible::Err("rejected".to_string())
            }
        });

        assert_eq!(called.get(), expect_restart);
        if expect_restart {
            assert!(no_block.get());
        }
        assert_eq!(plan.quit, expect_quit);
        assert_eq!(plan.reexec, expect_reexec);
    }
}
