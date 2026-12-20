//! `ulauncher extensions`, mirroring `ulauncher/cli/commands/extensions.py`.

use crate::cli::CliArguments;

pub fn run(_args: &CliArguments) -> i32 {
    let extensions = super::ext_registry().iterate(true);
    for ext in &extensions {
        let disabled_label = if ext.is_enabled() { "" } else { " [DISABLED]" };
        log::info!(
            "- {} ({}){}",
            ext.display_manifest().name(),
            ext.id,
            disabled_label
        );
    }
    if extensions.is_empty() {
        log::info!("No extensions installed.");
    }
    0
}
