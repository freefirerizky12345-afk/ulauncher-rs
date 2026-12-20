//! Smoke test for the preferences window: every page builds and renders.
//!
//! GTK binds to the thread that initializes it, so this binary holds one test.
//! The run is hermetic - config, data, state and cache point at a temp dir - so
//! it never touches the user's own Ulauncher installation.

use std::rc::Rc;
use std::time::{Duration, Instant};

use glib::translate::ToGlibPtr;
use gtk::prelude::*;
use ulauncher_rs::ui::preferences::{PreferencesHost, PreferencesWindow};

struct StubHost;

impl PreferencesHost for StubHost {
    fn needs_restart(&self) -> bool {
        true
    }

    fn external_backend(&self) -> Option<String> {
        None
    }
}

fn pump(context: &glib::MainContext, duration: Duration) {
    let deadline = Instant::now() + duration;
    while Instant::now() < deadline {
        while context.pending() {
            context.iteration(false);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn every_preferences_page_builds_and_renders() {
    let root = std::env::temp_dir().join(format!("ulauncher-rs-prefs-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    for (variable, directory) in [
        ("XDG_CONFIG_HOME", "config"),
        ("XDG_DATA_HOME", "data"),
        ("XDG_STATE_HOME", "state"),
        ("XDG_CACHE_HOME", "cache"),
    ] {
        let path = root.join(directory);
        std::fs::create_dir_all(&path).unwrap();
        std::env::set_var(variable, &path);
    }
    std::env::set_var(
        "ULAUNCHER_SYSTEM_DATA_DIR",
        concat!(env!("CARGO_MANIFEST_DIR"), "/../data"),
    );

    if let Err(error) = gtk::init() {
        eprintln!("no display, skipping: {error}");
        return;
    }

    // The views schedule their timers on the thread-default context.
    let context = glib::MainContext::default();
    unsafe { glib::ffi::g_main_context_push_thread_default(context.to_glib_none().0) };

    let application = gtk::Application::new(
        Some("io.ulauncher.Ulauncher.PreferencesSmoke"),
        gio::ApplicationFlags::empty(),
    );
    // GtkApplication only accepts windows after startup, which `run` would emit
    // around its own main loop. Registering and emitting it by hand keeps the
    // test from blocking on a loop it does not need.
    if application.register(gio::Cancellable::NONE).is_ok() {
        let _: () = application.emit_by_name("startup", &[]);
    }

    let host: Rc<dyn PreferencesHost> = Rc::new(StubHost);
    let window = PreferencesWindow::new(&application, host);

    for page in [
        "preferences",
        "shortcuts",
        "extensions",
        "help",
        "about",
        // An unknown page leaves the visible one alone.
        "no-such-page",
    ] {
        window.show(Some(page));
        pump(&context, Duration::from_millis(250));
        assert!(
            window.widget().is_visible(),
            "{page} did not show the window"
        );
    }

    window.widget().realize();
    pump(&context, Duration::from_millis(250));
    assert!(
        window.widget().window().is_some(),
        "the window was never realized"
    );

    // The restart banner follows the host, and the destroy handler has to tear
    // the theme watcher and the CSS provider down without panicking.
    window.update_restart_banner();
    pump(&context, Duration::from_millis(50));

    unsafe { window.widget().destroy() };
    pump(&context, Duration::from_millis(50));

    unsafe { glib::ffi::g_main_context_pop_thread_default(context.to_glib_none().0) };
    let _ = std::fs::remove_dir_all(&root);
}
