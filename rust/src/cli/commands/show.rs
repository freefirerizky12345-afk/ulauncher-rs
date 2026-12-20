//! `ulauncher show`, mirroring `ulauncher/cli/commands/show.py`.
//!
//! The command hands the query to the running app through GApplication's action
//! mechanism. Python's `os.execlp` replaces the process; here the child is
//! `exec`'d the same way, so a failure can only mean the binary is missing.

use crate::cli::CliArguments;

/// Escape a query so it survives as a GVariant text literal.
pub fn escape_query(query: &str) -> String {
    query.replace('\\', "\\\\").replace('\'', "\\'")
}

pub fn run(args: &CliArguments) -> i32 {
    use std::os::unix::process::CommandExt;

    let mut command = std::process::Command::new("gapplication");
    command.args(["action", crate::paths::application_id()]);
    match &args.query {
        Some(query) => {
            command.arg("set-query");
            command.arg(format!("'{}'", escape_query(query)));
        }
        None => {
            command.arg("show-window");
        }
    }
    let error = command.exec();
    log::error!("Could not run gapplication: {error}");
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_the_query_for_a_gvariant_literal() {
        assert_eq!(escape_query("it's a\\path"), "it\\'s a\\\\path");
        assert_eq!(escape_query("plain"), "plain");
    }
}
