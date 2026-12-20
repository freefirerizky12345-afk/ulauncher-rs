//! Parity checks for the first-run flags, mirroring `tests/test_bootstrap_flags.py`.
//!
//! Paths resolve once per process, so the fake XDG tree is set up before the
//! first `paths::paths()` lookup in this test binary.

use std::path::PathBuf;

use ulauncher_rs::paths;

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "ulauncher-rs-bootstrap-{name}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn first_run_flags_are_snapshotted_at_startup() {
    let root = temp_dir("flags");
    let config_home = root.join("config");
    let state_home = root.join("state");
    let data_home = root.join("data");
    std::fs::create_dir_all(&config_home).unwrap();
    std::fs::create_dir_all(&state_home).unwrap();
    std::fs::create_dir_all(&data_home).unwrap();

    // Config exists, state does not: first_run false, first_v6_run true.
    std::fs::create_dir_all(config_home.join("ulauncher")).unwrap();
    std::env::set_var("XDG_CONFIG_HOME", &config_home);
    std::env::set_var("XDG_STATE_HOME", &state_home);
    std::env::set_var("XDG_DATA_HOME", &data_home);
    std::env::set_var("XDG_CACHE_HOME", root.join("cache"));

    assert!(!paths::is_first_run());
    assert!(paths::is_first_v6_run());

    // Creating the state directory later must not change the snapshot.
    std::fs::create_dir_all(state_home.join("ulauncher")).unwrap();
    assert!(!paths::is_first_run());
    assert!(paths::is_first_v6_run());

    let _ = std::fs::remove_dir_all(&root);
}
