//! `ulauncher toggle`, mirroring `ulauncher/cli/commands/toggle.py`.

use crate::cli::CliArguments;

pub fn run(_args: &CliArguments) -> i32 {
    use std::os::unix::process::CommandExt;

    let error = std::process::Command::new("gapplication")
        .args(["action", crate::paths::application_id(), "toggle-window"])
        .exec();
    log::error!("Could not run gapplication: {error}");
    1
}
