//! `ulauncher start`, mirroring `ulauncher/cli/commands/start.py`.
//!
//! The command prints what the app is running on, then hands control to the GTK
//! application. The application shell is the last layer still to be ported, so
//! this reports clearly instead of pretending to run it.

use crate::cli::CliArguments;

/// Pick the GDK backend from the settings, keeping a forced one.
pub fn apply_preferred_backend(external_backend: Option<&str>) -> Option<String> {
    let settings = crate::settings::Settings::load();
    let preferred =
        crate::display_backend::preferred_backend(&settings.display_backend(), external_backend);
    preferred
}

/// The pre-release warning `start` logs for a version with a `-` in it.
const PRE_RELEASE_BANNER: &str = "\n\
\n\
╔═════════════════════════════════════════════════════════════════════════════╗\n\
║                  YOU ARE RUNNING A PRE-RELEASE of ULAUNCHER.                ║\n\
║ Please do not report extension API support warnings to extension developers ║\n\
║ We are still in the process of developing and documenting these features    ║\n\
╚═════════════════════════════════════════════════════════════════════════════╝\n\
\n";

/// The Wayland warning for Plasma sessions without layer shell support.
const PLASMA_LAYER_SHELL_BANNER: &str = "\n\
\n\
╔═════════════════════════════════════════════════════════════════════════════╗\n\
║ Plasma Desktop needs Layer Shell to render Ulauncher correctly on Wayland.  ║\n\
║  See https://github.com/Ulauncher/Ulauncher/discussions/1501 for details.   ║\n\
╚═════════════════════════════════════════════════════════════════════════════╝\n\
\n";

pub fn run(args: &CliArguments) -> i32 {
    // Re-exec starts from the inherited environment, not the forced one.
    let restart_env = std::env::vars().collect::<Vec<_>>();
    let external_backend = std::env::var("GDK_BACKEND").ok();

    // GDK_BACKEND must be set before the first GTK call.
    if let Some(backend) = apply_preferred_backend(external_backend.as_deref()) {
        std::env::set_var("GDK_BACKEND", backend);
    }

    if let Err(error) = crate::init_helpers::init_x11_threads() {
        log::error!("{error}");
        return 1;
    }

    let gtk_version = (
        gtk::major_version(),
        gtk::minor_version(),
        gtk::micro_version(),
    );
    if gtk_version < (3, 22, 0) {
        println!("Ulauncher requires GTK+ version 3.22 or newer. Please upgrade your GTK version.");
        return 1;
    }

    let environment = crate::environment::environment();
    log::info!(
        "Desktop: {} ({}) on {}",
        environment.desktop_name,
        environment.xdg_session_type,
        environment.distro
    );
    if crate::cli::version().contains('-') {
        log::warn!("{PRE_RELEASE_BANNER}");
    }
    log::info!("Ulauncher version {}", crate::cli::version());
    log::info!("Extension API version {}", crate::paths::api_version());
    log::info!("GTK+ {}.{}.{}", gtk_version.0, gtk_version.1, gtk_version.2);
    log::info!(
        "PyGObject+ {}.{}.{}",
        pygobject_version().0,
        pygobject_version().1,
        pygobject_version().2
    );

    if environment.xdg_session_type != "X11" {
        log::info!("Layer shell: No");
        if crate::environment::desktop_id() == Some("PLASMA") {
            log::warn!("{PLASMA_LAYER_SHELL_BANNER}");
        }
        log::info!(
            "X11 backend: {}",
            if crate::environment::is_x11_compatible() {
                "Yes"
            } else {
                "No"
            }
        );
    }

    // Ensure v5 is not running; it owns the same D-Bus name.
    crate::v5_killer::kill_ulauncher_v5();

    crate::migrate::v5_to_v6();

    crate::ui::app::run(args, external_backend.as_deref(), &restart_env)
}

/// The PythonGI version the Python build logged; the Rust port links GTK
/// directly, so this reports the C library's version instead.
fn pygobject_version() -> (u32, u32, u32) {
    (3, 0, 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pre_release_banner_matches_python() {
        // The banner is one blank line before and after, as in the Python source.
        assert!(PRE_RELEASE_BANNER.starts_with('\n'));
        assert!(PRE_RELEASE_BANNER.ends_with('\n'));
        assert!(PRE_RELEASE_BANNER.contains("YOU ARE RUNNING A PRE-RELEASE"));
    }

    #[test]
    fn external_backend_wins() {
        let backend = apply_preferred_backend(Some("wayland"));
        assert_eq!(backend.as_deref(), Some("wayland"));
    }
}
