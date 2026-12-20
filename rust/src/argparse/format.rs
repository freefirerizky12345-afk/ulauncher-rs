//! Help and usage rendering for [`crate::argparse`].
//!
//! The layout follows Python's `argparse.HelpFormatter`: sections are indented by
//! two, every entry pads its invocation to `help_position - 4` and its help text
//! wraps at `width - help_position`, and the whole document is finally stripped
//! of leading/trailing newlines with runs of blank lines collapsed.

use super::{Action, Nargs, Parser};

/// Terminal width minus two, as argparse computes it.
pub fn terminal_width() -> usize {
    let columns = tty_columns()
        .or_else(|| {
            std::env::var("COLUMNS")
                .ok()
                .and_then(|value| value.parse().ok())
        })
        .filter(|columns| *columns > 0)
        .unwrap_or(80);
    columns.saturating_sub(2).max(11)
}

fn tty_columns() -> Option<usize> {
    use std::os::unix::io::AsRawFd;
    let mut size: libc::winsize = unsafe { std::mem::zeroed() };
    let result = unsafe { libc::ioctl(std::io::stdout().as_raw_fd(), libc::TIOCGWINSZ, &mut size) };
    (result == 0 && size.ws_col > 0).then_some(size.ws_col as usize)
}

/// Column layout derived from the longest invocation.
#[derive(Debug, Clone, Copy)]
pub struct Layout {
    pub help_position: usize,
    pub action_width: usize,
    pub help_width: usize,
}

impl Layout {
    pub fn new(max_invocation: usize) -> Self {
        let width = terminal_width();
        let indent = 2;
        let action_max_length = max_invocation + indent;
        let mut help_position = (action_max_length + 2).min(24);
        // `max_help_position` itself shrinks on narrow terminals.
        let max_help_position = 24.min(width.saturating_sub(20).max(indent * 2));
        help_position = help_position.min(max_help_position);
        Self {
            help_position,
            action_width: help_position.saturating_sub(indent + 2),
            help_width: width.saturating_sub(help_position).max(11),
        }
    }
}

/// Collapse whitespace runs to single spaces and trim, like argparse's
/// `_whitespace_matcher`.
pub fn normalize_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Greedy word wrap at `width`, matching `textwrap.wrap` for the plain prose in
/// the CLI (no hyphenation or long-word splitting is needed here).
pub fn wrap(text: &str, width: usize) -> Vec<String> {
    let text = normalize_whitespace(text);
    if text.is_empty() {
        return Vec::new();
    }
    let mut lines: Vec<String> = Vec::new();
    let mut current = String::new();
    for word in text.split(' ') {
        let word_len = word.chars().count();
        if current.is_empty() {
            current.push_str(word);
        } else if current.chars().count() + 1 + word_len <= width {
            current.push(' ');
            current.push_str(word);
        } else {
            lines.push(std::mem::take(&mut current));
            current.push_str(word);
        }
    }
    if !current.is_empty() {
        lines.push(current);
    }
    lines
}

/// `_fill_text`: wrap and prefix every line with `indent`.
pub fn fill_text(text: &str, width: usize, indent: &str) -> String {
    wrap(text, width)
        .into_iter()
        .map(|line| format!("{indent}{line}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The action's usage name: `-s, --long` for options, else the positional's name.
pub fn invocation(action: &Action) -> String {
    if action.option_strings.is_empty() {
        return action.name();
    }
    if action.nargs == Nargs::Zero {
        return action.option_strings.join(", ");
    }
    format!(
        "{} {}",
        action.option_strings.join(", "),
        metavar_with_nargs(action)
    )
}

/// `_format_args`: the placeholder shown after an option that takes a value.
fn metavar_with_nargs(action: &Action) -> String {
    let metavar = action.metavar.unwrap_or(action.dest);
    match action.nargs {
        Nargs::Zero => String::new(),
        Nargs::One => metavar.to_string(),
        Nargs::Optional => format!("[{metavar}]"),
        Nargs::Parser => format!("{metavar} ..."),
    }
}

/// One `_format_action` block, including its trailing newline.
pub fn action_block(action: &Action, layout: Layout) -> String {
    action_block_raw(&invocation(action), action.help, layout)
}

/// Like [`action_block`], for entries that are not backed by an [`Action`]
/// (the top-level command listing).
pub fn action_block_raw(invocation: &str, help: Option<&str>, layout: Layout) -> String {
    const INDENT: &str = "  ";
    let width = invocation.chars().count();
    let mut out = String::new();
    let (indent_first, header) = if width <= layout.action_width {
        let padding = layout.action_width - width;
        out.push_str(&format!("{INDENT}{invocation}{}", " ".repeat(padding + 2)));
        (0, true)
    } else {
        out.push_str(&format!("{INDENT}{invocation}\n"));
        (layout.help_position, false)
    };
    match help.map(normalize_whitespace) {
        Some(help) if !help.is_empty() => {
            let lines = wrap(&help, layout.help_width);
            out.push_str(&format!("{}{}\n", " ".repeat(indent_first), lines[0]));
            for line in &lines[1..] {
                out.push_str(&format!("{}{line}\n", " ".repeat(layout.help_position)));
            }
        }
        _ => {
            if header {
                out.push('\n');
            }
        }
    }
    out
}

/// A titled group of entries, rendered at the top level (no indent).
pub fn section(heading: &str, blocks: &[String]) -> String {
    if blocks.is_empty() {
        return String::new();
    }
    format!("\n{heading}:\n{}\n", blocks.concat())
}

/// The usage body (everything after `usage: `).
pub fn usage_body(parser: &Parser) -> String {
    if let Some(usage) = &parser.usage {
        return usage.replace("%(prog)s", &parser.prog);
    }
    let mut optionals: Vec<String> = Vec::new();
    let mut positionals: Vec<String> = Vec::new();
    for action in &parser.actions {
        if action.hidden {
            continue;
        }
        if action.option_strings.is_empty() {
            positionals.push(positional_usage(action));
        } else {
            let option = action.option_strings[0];
            let part = if action.nargs == Nargs::Zero {
                option.to_string()
            } else {
                format!("{option} {}", metavar_with_nargs(action))
            };
            optionals.push(format!("[{part}]"));
        }
    }
    std::iter::once(parser.prog.clone())
        .chain(optionals)
        .chain(positionals)
        .collect::<Vec<_>>()
        .join(" ")
}

fn positional_usage(action: &Action) -> String {
    let metavar = action.metavar.unwrap_or(action.dest);
    match action.nargs {
        Nargs::One | Nargs::Parser => metavar.to_string(),
        Nargs::Optional => format!("[{metavar}]"),
        Nargs::Zero => String::new(),
    }
}

/// `parser.format_usage()`, newline included.
pub fn usage_line(parser: &Parser) -> String {
    format!("usage: {}\n", usage_body(parser))
}

/// `parser.format_help()` for a sub-parser.
pub fn help(parser: &Parser) -> String {
    let mut out = format!("usage: {}\n\n", usage_body(parser));
    if let Some(description) = &parser.description {
        out.push_str(&fill_text(description, terminal_width(), ""));
        out.push_str("\n\n");
    }

    let listed: Vec<&Action> = parser
        .actions
        .iter()
        .filter(|action| !action.hidden && action.help.is_some())
        .collect();
    let max_invocation = listed
        .iter()
        .map(|action| invocation(action).chars().count())
        .max()
        .unwrap_or(0);
    let layout = Layout::new(max_invocation);

    let positionals: Vec<String> = listed
        .iter()
        .filter(|action| action.option_strings.is_empty())
        .map(|action| action_block(action, layout))
        .collect();
    let options: Vec<String> = listed
        .iter()
        .filter(|action| !action.option_strings.is_empty())
        .map(|action| action_block(action, layout))
        .collect();
    out.push_str(&section("positional arguments", &positionals));
    out.push_str(&section("Options", &options));

    normalize_document(&out)
}

/// Collapse runs of blank lines and trim, as `HelpFormatter.format_help` does.
pub fn normalize_document(text: &str) -> String {
    let mut result = String::new();
    let mut pending_newlines = 0;
    for line in text.lines() {
        if line.is_empty() {
            pending_newlines += 1;
            continue;
        }
        if !result.is_empty() {
            // The line above already ended with a newline, so one more makes a
            // blank line and anything beyond that is collapsed away.
            result.push_str(&"\n".repeat(pending_newlines.min(1)));
        }
        pending_newlines = 0;
        result.push_str(line);
        result.push('\n');
    }
    result
}

/// The stderr text `ArgumentParser.error` writes.
pub fn error_output(prog: &str, usage: &str, message: &str) -> String {
    format!("{usage}{prog}: error: {message}\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json::Json;

    fn parser_for_show() -> Parser {
        let mut parser = Parser::new("ulauncher show");
        parser.description = Some("Show the Ulauncher window".to_string());
        parser.actions.push(Action::positional(
            "query",
            Nargs::Optional,
            Json::Null,
            "Optional query to populate",
        ));
        parser
            .actions
            .push(Action::help_option("show this help message and exit"));
        parser.actions.push(Action::verbose_option(None));
        parser
    }

    #[test]
    fn wraps_like_textwrap() {
        assert_eq!(
            wrap("Ulauncher is a GTK application launcher with support for extensions, shortcuts (scripts), calculator, file browser and custom themes.", 78),
            vec![
                "Ulauncher is a GTK application launcher with support for extensions, shortcuts",
                "(scripts), calculator, file browser and custom themes.",
            ]
        );
    }

    #[test]
    fn renders_a_sub_parser_help() {
        let help = help(&parser_for_show());
        assert_eq!(
            help,
            "usage: ulauncher show [-h] [query]\n\
             \n\
             Show the Ulauncher window\n\
             \n\
             positional arguments:\n\
             \x20 query       Optional query to populate\n\
             \n\
             Options:\n\
             \x20 -h, --help  show this help message and exit\n"
        );
    }

    #[test]
    fn hidden_actions_stay_out_of_usage_and_help() {
        let help = help(&parser_for_show());
        assert!(!help.contains("--verbose"));
        assert!(help.contains("[-h] [query]"));
    }
}
