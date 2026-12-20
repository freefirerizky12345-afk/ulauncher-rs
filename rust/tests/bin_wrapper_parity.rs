//! Parity tests for `bin/ulauncher`, mirroring `tests/test_bin_ulauncher.py`.
//!
//! The wrapper is copied into a throwaway project layout (a checkout with a
//! `Cargo.toml` and a stub binary, or an install with neither) and run with stub
//! `gapplication`/`gdbus` executables on PATH.
//!
//! The tests are serialised: a `fork` from one test inherits the write fd of an
//! executable another test is still writing, and `execve` on that file then
//! fails with `ETXTBSY`.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard};

const WRAPPER: &str = include_str!("../bin/ulauncher");

const GDBUS_ERROR_PREFIX: &str =
    "error sending ActivateAction message to application: GDBus.Error:";

const SERVICE_UNKNOWN_ERRORS: [&str; 2] = [
    concat!(
        "error sending ActivateAction message to application: GDBus.Error:",
        "org.freedesktop.DBus.Error.ServiceUnknown: ",
        "The name io.ulauncher.Ulauncher was not provided by any .service files"
    ),
    concat!(
        "error sending ActivateAction message to application: GDBus.Error:",
        "org.freedesktop.DBus.Error.ServiceUnknown: The name is not activatable"
    ),
];

static COUNTER: AtomicUsize = AtomicUsize::new(0);

/// Keeps the write-then-exec window of one test away from the forks of another.
static SERIAL: Mutex<()> = Mutex::new(());

fn serial() -> MutexGuard<'static, ()> {
    SERIAL
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// How the stub `gapplication`/`gdbus` behave.
struct Stubs {
    gapplication_exit: i32,
    gapplication_stderr: String,
    /// What `gdbus ... NameHasOwner` reports.
    name_has_owner: bool,
}

impl Stubs {
    /// A running instance and a working `gapplication`.
    fn running() -> Self {
        Self {
            gapplication_exit: 0,
            gapplication_stderr: String::new(),
            name_has_owner: true,
        }
    }

    fn failing(exit_code: i32, stderr: &str, name_has_owner: bool) -> Self {
        Self {
            gapplication_exit: exit_code,
            gapplication_stderr: stderr.to_string(),
            name_has_owner,
        }
    }
}

struct Layout {
    wrapper: PathBuf,
    bin_log: PathBuf,
    gapplication_log: PathBuf,
    gdbus_log: PathBuf,
    path: String,
}

impl Layout {
    fn run(&self, args: &[&str]) -> Output {
        Command::new(&self.wrapper)
            .args(args)
            .env("PATH", &self.path)
            .output()
            .expect("the wrapper runs")
    }
}

fn temp_dir(name: &str) -> PathBuf {
    let index = COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "ulauncher-rs-bin-{}-{name}-{index}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn sh_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// Create an executable that logs its argv to `<name>.log`, then prints and exits as told.
fn write_stub(path: &Path, stdout: &str, stderr: &str, exit_code: i32) -> PathBuf {
    let log_path = path.with_extension("log");
    let mut script = format!(
        "#!/bin/sh\nprintf '%s\\n' \"$@\" > {}\n",
        sh_quote(&log_path.to_string_lossy())
    );
    if !stdout.is_empty() {
        script.push_str(&format!("printf '%s\\n' {}\n", sh_quote(stdout)));
    }
    if !stderr.is_empty() {
        script.push_str(&format!("printf '%s\\n' {} >&2\n", sh_quote(stderr)));
    }
    script.push_str(&format!("exit {exit_code}\n"));
    fs::write(path, script).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    log_path
}

fn setup(name: &str, checkout: bool, stubs: &Stubs) -> Layout {
    let root = temp_dir(name);
    let project = root.join(if checkout { "checkout" } else { "install" });
    let bin_dir = project.join("bin");
    fs::create_dir_all(&bin_dir).unwrap();

    let wrapper = bin_dir.join("ulauncher");
    fs::write(&wrapper, WRAPPER).unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();

    let bin_log = if checkout {
        fs::write(
            project.join("Cargo.toml"),
            "[package]\nname = \"ulauncher-rs\"\n",
        )
        .unwrap();
        let target = project.join("target").join("release");
        fs::create_dir_all(&target).unwrap();
        write_stub(&target.join("ulauncher-rs"), "", "", 0)
    } else {
        write_stub(&bin_dir.join("ulauncher-rs"), "", "", 0)
    };

    let stubs_dir = root.join("stubs");
    fs::create_dir_all(&stubs_dir).unwrap();
    let gdbus_log = write_stub(
        &stubs_dir.join("gdbus"),
        &format!("({},)", stubs.name_has_owner),
        "",
        0,
    );
    let gapplication_log = write_stub(
        &stubs_dir.join("gapplication"),
        "",
        &stubs.gapplication_stderr,
        stubs.gapplication_exit,
    );

    let path = format!(
        "{}:{}",
        stubs_dir.display(),
        std::env::var("PATH").unwrap_or_default()
    );

    Layout {
        wrapper,
        bin_log,
        gapplication_log,
        gdbus_log,
        path,
    }
}

/// The argv a stub recorded, or `None` when it never ran.
fn log_lines(path: &Path) -> Option<Vec<String>> {
    if !path.exists() {
        return None;
    }
    Some(
        fs::read_to_string(path)
            .unwrap()
            .lines()
            .map(str::to_string)
            .collect(),
    )
}

fn stderr_of(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn legacy_terminal_flags_exit_without_the_binary() {
    let _guard = serial();
    let cases = [
        ("--hide-window", "use start"),
        ("--autostart-method-xdg", ""),
        ("--no-extensions", "see --help for available commands"),
        ("--no-window-shadow", "the Window shadow size setting"),
    ];
    let layout = setup("legacy-terminal", true, &Stubs::running());
    for (flag, hint) in cases {
        let output = layout.run(&[flag]);
        assert_eq!(output.status.code(), Some(2), "{flag}");
        let stderr = stderr_of(&output);
        assert!(stderr.contains(flag), "{flag}: {stderr}");
        assert!(stderr.contains(hint), "{flag}: {stderr}");
        assert!(output.stdout.is_empty(), "{flag}");
        assert!(
            log_lines(&layout.bin_log).is_none(),
            "{flag} must not reach the binary"
        );
    }
}

#[test]
fn legacy_rewrite_flags_substitute_and_warn() {
    let _guard = serial();
    let cases = [
        ("--dev", "--verbose"),
        ("--daemon", "start"),
        ("--no-window", "start"),
    ];
    for (legacy, replacement) in cases {
        let layout = setup("legacy-rewrite", true, &Stubs::running());
        let output = layout.run(&[legacy]);
        let stderr = stderr_of(&output);
        assert!(stderr.contains(legacy), "{legacy}: {stderr}");

        let forwarded = log_lines(&layout.bin_log).expect("the binary ran");
        assert_eq!(forwarded, vec![replacement.to_string()], "{legacy}");
        assert!(
            !forwarded.iter().any(|arg| arg == legacy),
            "{legacy} must not be forwarded"
        );
    }
}

#[test]
fn fast_path_execs_gapplication() {
    let _guard = serial();
    let cases: [(&[&str], &[&str]); 6] = [
        (&[], &["action", "io.ulauncher.Ulauncher", "show-window"]),
        (
            &["show"],
            &["action", "io.ulauncher.Ulauncher", "show-window"],
        ),
        (
            &["show", "foo bar"],
            &["action", "io.ulauncher.Ulauncher", "set-query", "'foo bar'"],
        ),
        (
            &["show", "Tony's app"],
            &[
                "action",
                "io.ulauncher.Ulauncher",
                "set-query",
                "'Tony\\'s app'",
            ],
        ),
        (
            &["show", "back\\slash"],
            &[
                "action",
                "io.ulauncher.Ulauncher",
                "set-query",
                "'back\\\\slash'",
            ],
        ),
        (
            &["toggle"],
            &["action", "io.ulauncher.Ulauncher", "toggle-window"],
        ),
    ];

    for (argv, expected) in cases {
        let layout = setup("fast-path", true, &Stubs::running());
        let output = layout.run(argv);
        assert!(output.status.success(), "{argv:?}: {}", stderr_of(&output));
        assert_eq!(
            log_lines(&layout.gapplication_log).expect("gapplication ran"),
            expected,
            "{argv:?}"
        );
    }
}

#[test]
fn service_unknown_reports_that_ulauncher_is_not_running() {
    let _guard = serial();
    for error in SERVICE_UNKNOWN_ERRORS {
        for argv in [
            Vec::new(),
            vec!["show"],
            vec!["show", "foo"],
            vec!["toggle"],
        ] {
            let layout = setup("service-unknown", true, &Stubs::failing(1, error, true));
            let output = layout.run(&argv);
            assert_eq!(output.status.code(), Some(1), "{argv:?}");
            let stderr = stderr_of(&output);
            assert!(stderr.contains("Ulauncher is not running"), "{argv:?}");
            assert!(stderr.contains("ulauncher start"), "{argv:?}");
            assert!(
                stderr.contains("systemctl --user enable --now ulauncher"),
                "{argv:?}"
            );
            assert!(!stderr.contains("GDBus.Error"), "{argv:?}: {stderr}");
        }
    }
}

#[test]
fn other_gapplication_errors_pass_through_unchanged() {
    let _guard = serial();
    let layout = setup(
        "other-error",
        true,
        &Stubs::failing(3, "some other failure", true),
    );
    let output = layout.run(&[]);
    assert_eq!(output.status.code(), Some(3));
    let stderr = stderr_of(&output);
    assert!(stderr.contains("some other failure"), "{stderr}");
    assert!(!stderr.contains("Ulauncher is not running"), "{stderr}");
}

#[test]
fn bare_invocation_from_a_checkout_starts_it_rather_than_the_installed_ulauncher() {
    let _guard = serial();
    let layout = setup("checkout-start", true, &Stubs::failing(0, "", false));
    let output = layout.run(&[]);
    let stderr = stderr_of(&output);
    assert!(stderr.contains("starting this checkout"), "{stderr}");
    assert!(
        log_lines(&layout.gapplication_log).is_none(),
        "D-Bus activation would have started the installed Ulauncher"
    );
    assert_eq!(
        log_lines(&layout.bin_log).expect("the binary ran"),
        vec!["start".to_string()]
    );
}

#[test]
fn explicit_show_and_toggle_never_start_ulauncher() {
    let _guard = serial();
    for argv in [vec!["show"], vec!["show", "foo"], vec!["toggle"]] {
        let layout = setup(
            "never-start",
            true,
            &Stubs::failing(1, SERVICE_UNKNOWN_ERRORS[0], false),
        );
        let output = layout.run(&argv);
        assert_eq!(output.status.code(), Some(1), "{argv:?}");
        assert!(
            stderr_of(&output).contains("Ulauncher is not running"),
            "{argv:?}"
        );
        assert!(log_lines(&layout.bin_log).is_none(), "{argv:?}");
    }
}

#[test]
fn installed_ulauncher_activates_without_asking_dbus_for_the_name_owner() {
    let _guard = serial();
    // An install has no Cargo.toml next to bin/, so the checkout branch is
    // skipped and the fast path stays a single gapplication call.
    let layout = setup("installed", false, &Stubs::failing(0, "", false));
    let output = layout.run(&[]);
    assert!(output.status.success(), "{}", stderr_of(&output));
    assert_eq!(
        log_lines(&layout.gapplication_log).expect("gapplication ran"),
        vec![
            "action".to_string(),
            "io.ulauncher.Ulauncher".to_string(),
            "show-window".to_string(),
        ]
    );
    assert!(log_lines(&layout.gdbus_log).is_none());
}

#[test]
fn fast_path_defers_to_the_binary() {
    let _guard = serial();
    let cases: [&[&str]; 8] = [
        &["--version"],
        &["--help"],
        &["-h"],
        &["show", "--help"],
        &["show", "--verbose"],
        &["start"],
        &["extensions"],
        // An extra positional disqualifies the fast path.
        &["show", "foo", "bar"],
    ];

    for argv in cases {
        let layout = setup("defers", true, &Stubs::running());
        let _ = layout.run(argv);
        assert!(
            log_lines(&layout.gapplication_log).is_none(),
            "fast path should not have run gapplication for {argv:?}"
        );
        assert_eq!(
            log_lines(&layout.bin_log).expect("the binary ran"),
            argv.iter().map(|arg| arg.to_string()).collect::<Vec<_>>(),
            "{argv:?}"
        );
    }
}

#[test]
fn gdbus_error_prefix_is_shared_by_both_service_unknown_variants() {
    for error in SERVICE_UNKNOWN_ERRORS {
        assert!(error.starts_with(GDBUS_ERROR_PREFIX), "{error}");
    }
}
