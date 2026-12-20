//! `ulauncher uninstall`, mirroring `ulauncher/cli/commands/uninstall.py`.

use crate::cli::CliArguments;
use crate::json::Json;

pub fn run(args: &CliArguments) -> i32 {
    if let Some(record) = super::get_ext_record(&args.input) {
        if !record.is_manageable() {
            log::error!(
                "Extension {} is externally managed and can not be uninstalled ({})",
                record.id,
                record.path.display()
            );
            return 1;
        }
        let registry = super::ext_registry();
        let uninstall = {
            let registry = std::rc::Rc::clone(&registry);
            let record = record.clone();
            super::run_blocking(move |done, fail| {
                registry.uninstall(&record, Box::new(move || done(())), fail);
            })
        };
        if uninstall.is_err() {
            log::error!("Could not uninstall {}", record.id);
            return 1;
        }
        // One EventBus argument: the list of extension ids to reload.
        crate::dbus::dbus_trigger_event(
            "extensions:reload",
            &[Json::Array(vec![Json::Str(record.id)])],
        );
        return 0;
    }

    if let Some(theme_id) = super::get_theme_id(&args.input) {
        if crate::theme_installer::uninstall(&theme_id).is_err() {
            log::error!("Could not uninstall {theme_id}");
            return 1;
        }
        log::info!("Theme {theme_id} uninstalled");
        return 0;
    }

    log::error!(
        "Error: Argument '{}' does not match any installed extension or theme",
        args.input
    );
    1
}
