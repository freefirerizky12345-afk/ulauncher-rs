//! `ulauncher themes`, mirroring `ulauncher/cli/commands/themes.py`.

use crate::cli::CliArguments;

pub fn run(_args: &CliArguments) -> i32 {
    let repo_ids = crate::theme_installer::installed_ids();
    for repo_id in &repo_ids {
        let state = crate::theme_installer::load_state(repo_id);
        let url = state.get_str_or("url", "");
        let source = if url.is_empty() {
            "unknown source"
        } else {
            &url
        };
        log::info!("- {} ({})", repo_id, source);
    }
    if repo_ids.is_empty() {
        log::info!("No themes installed.");
    }
    0
}
