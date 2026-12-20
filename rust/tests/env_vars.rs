//! Tests that mutate the process environment.
//!
//! `std::env::set_var` calls `setenv`, which reallocates `environ`. Concurrent
//! `getenv` calls on other threads (any code reading `PATH`, `HOME`,
//! `GDK_BACKEND`, ...) then read freed memory, which aborts the whole test
//! binary with `free(): invalid size` at a random point. Rust's test harness runs
//! each `#[test]` on its own thread, so a unit test in `src/` cannot safely do
//! this: the note on `set_var` says as much.
//!
//! Keeping these tests in one integration-test binary and running them under a
//! single lock means no other test can be running while the environment changes.

use std::ffi::OsString;
use std::path::Path;
use std::sync::{Mutex, MutexGuard, OnceLock};

use ulauncher_rs::init_helpers::use_color;
use ulauncher_rs::subprocess_utils::{run_command, CommandDone, CommandError};

/// Held for the whole of every test here, so only one changes the environment.
fn env_lock() -> MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Set a variable and restore the previous value on drop.
struct EnvGuard {
    key: &'static str,
    previous: Option<OsString>,
}

impl EnvGuard {
    fn set(key: &'static str, value: impl AsRef<std::ffi::OsStr>) -> Self {
        let previous = std::env::var_os(key);
        std::env::set_var(key, value);
        Self { key, previous }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        match &self.previous {
            Some(value) => std::env::set_var(self.key, value),
            None => std::env::remove_var(self.key),
        }
    }
}

/// Drive `run_command` on a private main context until the callback fires.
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
    loop_.run();
    let result = boxed.borrow_mut().take();
    unsafe { glib::ffi::g_main_context_pop_thread_default(context.to_glib_none().0) };
    result.expect("run_command must report a result")
}

#[test]
fn gdk_backend_is_removed_unless_wayland() {
    let _lock = env_lock();

    let _backend = EnvGuard::set("GDK_BACKEND", "x11");
    let result = drive(|done| {
        run_command(
            vec![
                "sh".to_string(),
                "-c".to_string(),
                "printf %s \"${GDK_BACKEND-unset}\"".to_string(),
            ],
            None,
            done,
        )
    });
    assert_eq!(result.unwrap(), "unset");

    let _backend = EnvGuard::set("GDK_BACKEND", "wayland");
    let result = drive(|done| {
        run_command(
            vec![
                "sh".to_string(),
                "-c".to_string(),
                "printf %s \"${GDK_BACKEND-unset}\"".to_string(),
            ],
            None,
            done,
        )
    });
    assert_eq!(result.unwrap(), "wayland");
}

#[test]
fn no_color_wins_over_force_color() {
    let _lock = env_lock();

    let _no_color = EnvGuard::set("NO_COLOR", "1");
    let _force_color = EnvGuard::set("FORCE_COLOR", "1");
    assert!(!use_color(true));

    drop(_no_color);
    assert!(use_color(true));
    let _force_color = EnvGuard::set("FORCE_COLOR", "0");
    assert!(!use_color(false));
    assert!(use_color(true));
}

#[test]
fn ensure_runtime_dirs_reports_missing_assets() {
    let _lock = env_lock();

    let missing = Path::new("/definitely/missing/assets");
    let _assets = EnvGuard::set("ULAUNCHER_SYSTEM_DATA_DIR", missing);
    // `paths()` is cached per process, so the override only takes effect when
    // nothing has resolved it yet. Either way the call must not panic.
    let assets = ulauncher_rs::paths::assets();
    if assets == missing {
        let error = ulauncher_rs::init_helpers::ensure_runtime_dirs().unwrap_err();
        assert!(error.to_string().contains("paths not found"));
    }
}
