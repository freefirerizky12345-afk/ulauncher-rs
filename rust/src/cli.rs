//! The `ulauncher` command line, mirroring `ulauncher/cli/__init__.py`.
//!
//! Commands are verbs implemented as sub-parsers, with flags only below them.
//! Two compatibility behaviors live here rather than in the parser engine:
//! `-v/--verbose` used to be a top-level flag, so it is sorted to the end of the
//! line and a bare `ulauncher -v` becomes `ulauncher show -v`.

use crate::argparse::format;
use crate::argparse::{Action, Failure, Nargs, Parser};
use crate::init_helpers::{self, LogTarget};
use crate::json::Json;
use crate::paths;

pub mod commands;

/// Where a command appears in `ulauncher --help`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandGroup {
    App,
    ExtensionAndTheme,
}

impl CommandGroup {
    fn heading(self) -> &'static str {
        match self {
            CommandGroup::App => "App commands",
            CommandGroup::ExtensionAndTheme => "Extension & theme commands",
        }
    }
}

/// One command's metadata.
#[derive(Debug, Clone)]
pub struct Command {
    pub name: &'static str,
    pub summary: &'static str,
    pub description: &'static str,
    pub group: CommandGroup,
    pub aliases: &'static [&'static str],
    /// Whether the command needs the runtime directories and logging.
    pub has_runtime: bool,
}

const COMMANDS: &[Command] = &[
    Command {
        name: "start",
        summary: "Start the Ulauncher background process",
        description: "Start the Ulauncher background process",
        group: CommandGroup::App,
        aliases: &[],
        has_runtime: true,
    },
    Command {
        name: "show",
        summary: "Show the Ulauncher window (default command)",
        description: "Show the Ulauncher window",
        group: CommandGroup::App,
        aliases: &[],
        has_runtime: false,
    },
    Command {
        name: "toggle",
        summary: "Toggle the Ulauncher window",
        description: "Toggle the Ulauncher window",
        group: CommandGroup::App,
        aliases: &[],
        has_runtime: false,
    },
    Command {
        name: "extensions",
        summary: "List installed extensions",
        description: "List all installed extensions with their status and information",
        group: CommandGroup::ExtensionAndTheme,
        aliases: &["e"],
        has_runtime: true,
    },
    Command {
        name: "themes",
        summary: "List installed themes",
        description: "List themes installed with the install command. Legacy and system themes are not listed",
        group: CommandGroup::ExtensionAndTheme,
        aliases: &["t"],
        has_runtime: true,
    },
    Command {
        name: "install",
        summary: "Install an extension or a theme from URL",
        description: "Install an extension or a theme from a Git URL or local path",
        group: CommandGroup::ExtensionAndTheme,
        aliases: &["i"],
        has_runtime: true,
    },
    Command {
        name: "uninstall",
        summary: "Uninstall an extension or a theme",
        description: "Remove an installed extension or theme by ID or URL",
        group: CommandGroup::ExtensionAndTheme,
        aliases: &["rm"],
        has_runtime: true,
    },
    Command {
        name: "upgrade",
        summary: "Upgrade extensions and themes",
        description: "Upgrade one or all installed extensions and themes to their latest versions",
        group: CommandGroup::ExtensionAndTheme,
        aliases: &["up"],
        has_runtime: true,
    },
    Command {
        name: "preview",
        summary: "Preview extension",
        description: "Starts extension from a local path for development and debugging purposes",
        group: CommandGroup::ExtensionAndTheme,
        aliases: &["pr"],
        has_runtime: true,
    },
];

const DESCRIPTION: &str = "Ulauncher is a GTK application launcher with support for extensions, \
shortcuts (scripts), calculator, file browser and custom themes.";

/// The Ulauncher release this port tracks (`ulauncher/_version.py`).
pub const VERSION: &str = "6.0.0-beta35";

pub fn commands() -> &'static [Command] {
    COMMANDS
}

pub fn command(name: &str) -> &'static Command {
    COMMANDS
        .iter()
        .find(|command| command.name == name)
        .expect("the command was chosen by the parser")
}

/// Parsed command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliArguments {
    pub verbose: bool,
    pub input: String,
    pub path: String,
    pub query: Option<String>,
    pub with_debugger: bool,
    pub command: String,
}

impl Default for CliArguments {
    fn default() -> Self {
        Self {
            verbose: false,
            input: String::new(),
            path: String::new(),
            query: None,
            with_debugger: false,
            command: "show".to_string(),
        }
    }
}

impl CliArguments {
    fn from_namespace(namespace: crate::argparse::Namespace) -> Self {
        let string = |key: &str| match namespace.get(key) {
            Some(Json::Str(value)) => value.clone(),
            _ => String::new(),
        };
        let query = match namespace.get("query") {
            Some(Json::Str(value)) => Some(value.clone()),
            _ => None,
        };
        Self {
            verbose: namespace
                .get("verbose")
                .and_then(Json::as_bool)
                .unwrap_or(false),
            input: string("input"),
            path: string("path"),
            query,
            with_debugger: namespace
                .get("with_debugger")
                .and_then(Json::as_bool)
                .unwrap_or(false),
            command: match namespace.get("command") {
                Some(Json::Str(value)) => value.clone(),
                _ => "show".to_string(),
            },
        }
    }
}

/// Every command name and alias, in declaration order.
fn subcommands() -> Vec<Parser> {
    COMMANDS
        .iter()
        .map(|command| {
            let mut parser = Parser::new(format!("ulauncher {}", command.name));
            parser.description = Some(command.description.to_string());
            parser.add(Action::help_option("show this help message and exit"));
            match command.name {
                "show" => {
                    parser.add(Action::positional(
                        "query",
                        Nargs::Optional,
                        Json::Null,
                        "Optional query to populate",
                    ));
                }
                "install" => {
                    parser.add(Action::required_positional(
                        "input",
                        "Git URL or path of the extension or theme to install",
                    ));
                }
                "uninstall" => {
                    parser.add(Action::required_positional(
                        "input",
                        "Extension or theme ID or URL to uninstall",
                    ));
                }
                "upgrade" => {
                    parser.add(Action::positional(
                        "input",
                        Nargs::Optional,
                        Json::Str(String::new()),
                        "Optional extension or theme ID or URL to upgrade (upgrades all if not specified)",
                    ));
                }
                "preview" => {
                    parser.add(Action::store_true(
                        "--with-debugger",
                        "with_debugger",
                        "Start the extension with remote Python debugger enabled",
                    ));
                    parser.add(Action::required_positional(
                        "path",
                        "Path to the extension source directory",
                    ));
                }
                _ => {}
            }
            // Every command accepts `-v`, so users do not have to remember which
            // ones log; it is hidden where it does nothing.
            let verbose_help = command.has_runtime.then_some("Use verbose logging");
            parser.add(Action::verbose_option(verbose_help));
            parser
        })
        .collect()
}

/// The parser the CLI parses against.
pub fn parser() -> Parser {
    let mut parser = Parser::new("ulauncher");
    parser.usage = Some("%(prog)s [COMMAND] [OPTIONS]".to_string());
    parser.description = Some(DESCRIPTION.to_string());

    let mut choices: Vec<&'static str> = Vec::new();
    for command in COMMANDS {
        choices.push(command.name);
        choices.extend_from_slice(command.aliases);
    }
    parser.add(Action::sub_commands(choices));
    parser.help_renderer = Some(help_text);
    parser.add(Action::version_option(
        format!("Ulauncher {VERSION}"),
        "Show version",
    ));
    parser.add(Action::help_option("Show help"));

    let parsers = subcommands();
    for (command, subparser) in COMMANDS.iter().zip(parsers) {
        parser.subparsers.insert(command.name, subparser.clone());
        parser.aliases.insert(command.name, command.name);
        for alias in command.aliases {
            parser.subparsers.insert(alias, subparser.clone());
            parser.aliases.insert(alias, command.name);
        }
    }
    parser
}

/// The Ulauncher release the port tracks.
pub fn version() -> &'static str {
    VERSION
}

/// `parser.format_help()` for the top level, rendered from the command metadata.
pub fn help_text() -> String {
    let width = format::terminal_width();
    let mut out = format!("Usage: {}\n\n", format::usage_body(&parser()));
    out.push_str(&format::fill_text(DESCRIPTION, width, ""));
    out.push_str("\n\n");

    // The longest label is `uninstall (rm)`, so the layout is fixed by the
    // command table rather than recomputed per group.
    let max_invocation = COMMANDS
        .iter()
        .map(|command| {
            if command.aliases.is_empty() {
                command.name.chars().count()
            } else {
                command.name.chars().count() + 3 + command.aliases.join(", ").chars().count()
            }
        })
        .max()
        .unwrap_or(0)
        .max(10);
    let layout = format::Layout::new(max_invocation);

    for group in [CommandGroup::App, CommandGroup::ExtensionAndTheme] {
        let mut blocks: Vec<String> = Vec::new();
        for command in COMMANDS.iter().filter(|command| command.group == group) {
            let label = if command.aliases.is_empty() {
                command.name.to_string()
            } else {
                format!("{} ({})", command.name, command.aliases.join(", "))
            };
            blocks.push(format::action_block_raw(
                &label,
                Some(command.summary),
                layout,
            ));
        }
        if group == CommandGroup::App {
            blocks.push(format::action_block_raw(
                "--version",
                Some("Show version"),
                layout,
            ));
            blocks.push(format::action_block_raw(
                "-h, --help",
                Some("Show help"),
                layout,
            ));
        }
        out.push_str(&format::section(group.heading(), &blocks));
    }

    format::normalize_document(&out)
}

/// Parse the command line, matching `cli.parse` including its `-v` sorting.
pub fn parse(input_args: Vec<String>) -> Result<CliArguments, Failure> {
    let mut args = input_args;
    // `-v/--verbose` used to be top-level; sorting it last keeps
    // `ulauncher -v extensions` working.
    args.sort_by_key(|arg| arg == "-v" || arg == "--verbose");
    if args.iter().all(|arg| arg == "-v" || arg == "--verbose") {
        args.insert(0, "show".to_string());
    }
    let mut namespace = parser().parse_args(&args)?;
    // `command` defaults to `show` when no verb is given.
    namespace
        .entry("command")
        .or_insert_with(|| Json::Str("show".to_string()));
    Ok(CliArguments::from_namespace(namespace))
}

/// Run the selected command, returning the process exit code.
pub fn run_command(args: &CliArguments) -> i32 {
    // Snapshot the bootstrap flags before any command can create the runtime
    // directories (which would make both checks false).
    let _ = (paths::is_first_run(), paths::is_first_v6_run());
    let command = command(&args.command);
    if command.has_runtime {
        if let Err(error) = init_helpers::ensure_runtime_dirs() {
            log::error!("{error}");
            return 1;
        }
        let target = match command.group {
            CommandGroup::App => LogTarget::App,
            CommandGroup::ExtensionAndTheme => LogTarget::Cli {
                verbose: args.verbose,
            },
        };
        init_helpers::configure_logging(target);
    } else if args.verbose {
        emit_warning(&format!(
            "--verbose has no effect on the {} command",
            args.command
        ));
    }
    init_helpers::set_verbose(args.verbose);
    commands::run(&args.command, args)
}

/// Write a warning to stderr, colored yellow when stderr is a terminal.
pub fn emit_warning(message: &str) {
    let color = init_helpers::use_color(init_helpers::stderr_is_tty());
    if color {
        eprintln!("\u{1b}[33m{message}\u{1b}[0m");
    } else {
        eprintln!("{message}");
    }
}

/// Print a parse outcome and map it to the process exit code.
pub fn exit_code_for(failure: &Failure) -> i32 {
    match failure {
        Failure::Print(text) => {
            print!("{text}");
            let _ = std::io::Write::flush(&mut std::io::stdout());
            0
        }
        Failure::Error {
            prog,
            usage,
            message,
        } => {
            eprint!("{}", format::error_output(prog, usage, message));
            2
        }
    }
}

/// `use_color` for a stream argument the caller already inspected.
pub fn paths_ready() -> bool {
    paths::assets().exists()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_comes_from_the_package() {
        assert_eq!(version(), "6.0.0-beta35");
    }

    #[test]
    fn sorted_verbose_is_moved_to_the_end() {
        let args = parse(vec!["-v".to_string(), "start".to_string()]).unwrap();
        assert_eq!(args.command, "start");
        assert!(args.verbose);
    }

    #[test]
    fn only_verbose_flags_default_to_show() {
        let args = parse(vec!["-v".to_string()]).unwrap();
        assert_eq!(args.command, "show");
        assert!(args.verbose);
    }
}
