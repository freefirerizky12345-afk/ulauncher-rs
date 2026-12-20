//! The subset of Python's `argparse` the Ulauncher CLI relies on.
//!
//! The CLI is a set of verbs with flags only at the sub-parser level, and its
//! help text is part of its interface, so this mirrors argparse's parsing loop
//! and formatter rather than using a Rust CLI crate. Behaviors that matter for
//! compatibility and are easy to get wrong:
//!
//! - a sub-parser action swallows every remaining token, so `ulauncher show -h`
//!   is the sub-parser's help while `ulauncher --bogus show` errors at the top
//!   level;
//! - `--` switches the rest of the line to positional arguments;
//! - long options abbreviate to a unique prefix, and ambiguous ones report every
//!   candidate in declaration order;
//! - a failure prints the usage of the parser that raised it, not the top
//!   level's;
//! - `-vtrue` is read as `-v` plus a stray `-true`: argparse retries each
//!   character of a concatenated short flag cluster and keeps what it can't
//!   place as an unrecognized argument.

pub mod format;

use std::collections::{HashMap, HashSet};

use indexmap::IndexMap;

use crate::json::Json;

/// How many values an action consumes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Nargs {
    /// Exactly one value.
    One,
    /// Zero or one value (`nargs="?"`).
    Optional,
    /// No values: a flag.
    Zero,
    /// One sub-command name plus the rest of the line (`add_subparsers`).
    Parser,
}

/// What taking an action does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActionKind {
    Store,
    StoreTrue,
    Help,
    Version,
    SubParsers,
}

#[derive(Debug, Clone)]
pub struct Action {
    pub option_strings: Vec<&'static str>,
    pub dest: &'static str,
    pub nargs: Nargs,
    pub default: Json,
    /// Valid values, checked while values are assigned.
    pub choices: Vec<&'static str>,
    pub help: Option<&'static str>,
    /// `help=argparse.SUPPRESS`: left out of the usage line and the help.
    pub hidden: bool,
    pub metavar: Option<&'static str>,
    pub kind: ActionKind,
    /// Printed by a `Version` action.
    pub version: Option<String>,
    /// Whether the command line must contain the action (`nargs=None` positionals).
    pub required: bool,
}

impl Action {
    fn new(option_strings: Vec<&'static str>, dest: &'static str, kind: ActionKind) -> Self {
        Self {
            option_strings,
            dest,
            nargs: Nargs::Zero,
            default: Json::Null,
            choices: Vec::new(),
            help: None,
            hidden: false,
            metavar: None,
            kind,
            version: None,
            required: false,
        }
    }

    /// `-h, --help`.
    pub fn help_option(help: &'static str) -> Self {
        Self {
            help: Some(help),
            ..Self::new(vec!["-h", "--help"], "help", ActionKind::Help)
        }
    }

    /// `--version`.
    pub fn version_option(version: String, help: &'static str) -> Self {
        Self {
            help: Some(help),
            version: Some(version),
            ..Self::new(vec!["--version"], "version", ActionKind::Version)
        }
    }

    /// `-v, --verbose`; hidden when the command takes no logging flags.
    pub fn verbose_option(help: Option<&'static str>) -> Self {
        Self {
            help,
            hidden: help.is_none(),
            default: Json::Bool(false),
            ..Self::new(vec!["-v", "--verbose"], "verbose", ActionKind::StoreTrue)
        }
    }

    /// A `store_true` flag.
    pub fn store_true(option: &'static str, dest: &'static str, help: &'static str) -> Self {
        Self {
            help: Some(help),
            default: Json::Bool(false),
            ..Self::new(vec![option], dest, ActionKind::StoreTrue)
        }
    }

    /// A positional taking exactly one value.
    pub fn required_positional(dest: &'static str, help: &'static str) -> Self {
        Self {
            required: true,
            ..Self::positional(dest, Nargs::One, Json::Null, help)
        }
    }

    /// A positional falling back to `default` when the line has no value for it.
    pub fn positional(dest: &'static str, nargs: Nargs, default: Json, help: &'static str) -> Self {
        Self {
            help: Some(help),
            nargs,
            default,
            ..Self::new(Vec::new(), dest, ActionKind::Store)
        }
    }

    /// The `command` positional that dispatches to a sub-parser.
    pub fn sub_commands(choices: Vec<&'static str>) -> Self {
        Self {
            nargs: Nargs::Parser,
            choices,
            hidden: true,
            ..Self::new(Vec::new(), "command", ActionKind::SubParsers)
        }
    }

    /// `-h/--help` for options, else the positional's name.
    pub fn name(&self) -> String {
        if !self.option_strings.is_empty() {
            return self.option_strings.join("/");
        }
        if let Some(metavar) = self.metavar {
            return metavar.to_string();
        }
        self.dest.to_string()
    }
}

/// One parser: the top level or one command.
#[derive(Debug, Clone, Default)]
pub struct Parser {
    pub prog: String,
    pub description: Option<String>,
    /// An explicit usage string, without the `usage: ` prefix.
    pub usage: Option<String>,
    pub actions: Vec<Action>,
    /// Command name or alias to its parser, in declaration order.
    pub subparsers: IndexMap<&'static str, Parser>,
    /// Replaces the generated help, for the top level whose listing comes from
    /// the command table rather than from parser actions.
    pub help_renderer: Option<fn() -> String>,
    /// Every sub-command key (name and aliases) to the name it dispatches as.
    pub aliases: HashMap<&'static str, &'static str>,
}

impl Parser {
    pub fn new(prog: impl Into<String>) -> Self {
        Self {
            prog: prog.into(),
            ..Self::default()
        }
    }

    pub fn add(&mut self, action: Action) -> usize {
        self.actions.push(action);
        self.actions.len() - 1
    }

    fn positional_actions(&self) -> Vec<usize> {
        (0..self.actions.len())
            .filter(|&index| self.actions[index].option_strings.is_empty())
            .collect()
    }

    fn find_option(&self, option: &str) -> Option<usize> {
        self.actions
            .iter()
            .position(|action| action.option_strings.contains(&option))
    }

    pub fn parse_args(&self, args: &[String]) -> Result<Namespace, Failure> {
        let (namespace, extras) = self.parse_known_args(args, None)?;
        if !extras.is_empty() {
            return Err(self.error(format!("unrecognized arguments: {}", extras.join(" "))));
        }
        Ok(namespace)
    }

    /// The parser's usage plus the error line, as `ArgumentParser.error` writes it.
    pub fn error(&self, message: String) -> Failure {
        Failure::Error {
            prog: self.prog.clone(),
            usage: format::usage_line(self),
            message,
        }
    }

    fn parse_known_args(
        &self,
        args: &[String],
        namespace: Option<Namespace>,
    ) -> Result<(Namespace, Vec<String>), Failure> {
        let mut namespace = namespace.unwrap_or_default();
        for action in &self.actions {
            if !action.hidden || action.kind == ActionKind::SubParsers {
                namespace
                    .entry(action.dest)
                    .or_insert_with(|| action.default.clone());
            }
        }

        // 'O' for an option, 'A' for a value, '-' for a literal `--`. Everything
        // after `--` is a value.
        let mut pattern: Vec<char> = Vec::with_capacity(args.len());
        let mut option_indices: HashMap<usize, Vec<OptionTuple>> = HashMap::new();
        let mut index = 0;
        while index < args.len() {
            if args[index] == "--" {
                pattern.push('-');
                index += 1;
                while index < args.len() {
                    pattern.push('A');
                    index += 1;
                }
                break;
            }
            match self.parse_optional(&args[index]) {
                Some(tuples) => {
                    option_indices.insert(index, tuples);
                    pattern.push('O');
                }
                None => pattern.push('A'),
            }
            index += 1;
        }

        let mut positionals = self.positional_actions();
        let mut seen: HashSet<usize> = HashSet::new();
        let mut extras: Vec<String> = Vec::new();
        let mut start = 0;

        if let Some(max_option_index) = option_indices.keys().copied().max() {
            while start <= max_option_index {
                let mut next_option = start;
                while next_option <= max_option_index && !option_indices.contains_key(&next_option)
                {
                    next_option += 1;
                }
                if start != next_option {
                    let resumed = self.consume_positionals(
                        &mut namespace,
                        &mut seen,
                        args,
                        &pattern,
                        &mut positionals,
                        &mut extras,
                        start,
                    )?;
                    if resumed > start {
                        start = resumed;
                        continue;
                    }
                    start = resumed;
                }
                if !option_indices.contains_key(&start) {
                    extras.extend_from_slice(&args[start..next_option]);
                    start = next_option;
                }
                start = self.consume_optional(
                    &mut namespace,
                    &mut seen,
                    args,
                    &pattern,
                    &mut extras,
                    start,
                    &option_indices,
                )?;
            }
        }

        // Whatever the positionals leave over is reported by `parse_args`.
        let stop = self.consume_positionals(
            &mut namespace,
            &mut seen,
            args,
            &pattern,
            &mut positionals,
            &mut extras,
            start,
        )?;
        extras.extend_from_slice(&args[stop.min(args.len())..]);

        let missing: Vec<String> = self
            .actions
            .iter()
            .enumerate()
            .filter(|(index, action)| action.required && !seen.contains(index))
            .map(|(_, action)| action.name())
            .collect();
        if !missing.is_empty() {
            return Err(self.error(format!(
                "the following arguments are required: {}",
                missing.join(", ")
            )));
        }

        Ok((namespace, extras))
    }

    fn consume_positionals(
        &self,
        namespace: &mut Namespace,
        seen: &mut HashSet<usize>,
        args: &[String],
        pattern: &[char],
        positionals: &mut Vec<usize>,
        extras: &mut Vec<String>,
        start: usize,
    ) -> Result<usize, Failure> {
        let selected = &pattern[start.min(pattern.len())..];
        let counts = self.match_arguments_partial(positionals, selected);
        let mut index = start;
        for (position, &taken) in counts.iter().enumerate() {
            let action_index = positionals[position];
            let action = &self.actions[action_index];
            let mut values: Vec<String> = args[index..index + taken].to_vec();
            // argparse strips the `--` before handing values to the action, but
            // for a sub-parser only when the sub-command itself follows one, so
            // the sub-parser can still see a `--` that follows it.
            if action.nargs == Nargs::Parser {
                if pattern.get(index) == Some(&'-') && !values.is_empty() {
                    values.remove(0);
                }
            } else if pattern[index..index + taken].contains(&'-') {
                if let Some(position) = values.iter().position(|value| value == "--") {
                    values.remove(position);
                }
            }
            index += taken;
            seen.insert(action_index);
            self.take_action(namespace, action, &values, extras)?;
        }
        positionals.drain(..counts.len());
        Ok(index)
    }

    fn consume_optional(
        &self,
        namespace: &mut Namespace,
        seen: &mut HashSet<usize>,
        args: &[String],
        pattern: &[char],
        extras: &mut Vec<String>,
        start: usize,
        option_indices: &HashMap<usize, Vec<OptionTuple>>,
    ) -> Result<usize, Failure> {
        let tuples = option_indices.get(&start).expect("option index is known");
        if tuples.len() > 1 {
            let matches: Vec<&str> = tuples
                .iter()
                .map(|tuple| tuple.option_string.as_str())
                .collect();
            return Err(self.error(format!(
                "ambiguous option: {} could match {}",
                args[start],
                matches.join(", ")
            )));
        }
        let tuple = &tuples[0];
        let mut action = tuple.action;
        let mut option_string = tuple.option_string.clone();
        let mut sep = tuple.sep;
        let mut explicit_arg = tuple.explicit_arg.clone();
        let mut taken: Vec<(Option<usize>, Vec<String>, String)> = Vec::new();
        let stop;

        loop {
            let Some(action_index) = action else {
                extras.push(args[start].clone());
                return Ok(start + 1);
            };
            let current = &self.actions[action_index];
            if let Some(explicit) = explicit_arg.clone() {
                let arg_count = self.match_argument(current, &['A'])?;
                // A single-dash option taking no value may be one of several
                // concatenated flags (`-hv`).
                if arg_count == 0 && !option_string.starts_with("--") && !explicit.is_empty() {
                    if sep.is_some_and(|sep| !sep.is_empty()) || explicit.starts_with('-') {
                        return Err(self.error(format!(
                            "argument {}: ignored explicit argument {}",
                            current.name(),
                            py_repr(&explicit)
                        )));
                    }
                    taken.push((Some(action_index), Vec::new(), option_string.clone()));
                    let char = &option_string[..1];
                    let candidate = format!("{char}{}", &explicit[..1]);
                    match self.find_option(&candidate) {
                        Some(next) => {
                            action = Some(next);
                            option_string = self.actions[next].option_strings[0].to_string();
                            let rest = &explicit[1..];
                            if rest.is_empty() {
                                sep = None;
                                explicit_arg = None;
                            } else if let Some(rest) = rest.strip_prefix('=') {
                                sep = Some("=");
                                explicit_arg = Some(rest.to_string());
                            } else {
                                sep = Some("");
                                explicit_arg = Some(rest.to_string());
                            }
                            continue;
                        }
                        None => {
                            // argparse keeps the flag it already recognized and
                            // reports the rest as unrecognized.
                            extras.push(candidate + &explicit[1..]);
                            stop = start + 1;
                            break;
                        }
                    }
                } else if arg_count == 1 {
                    taken.push((Some(action_index), vec![explicit], option_string.clone()));
                    stop = start + 1;
                    break;
                } else {
                    return Err(self.error(format!(
                        "argument {}: ignored explicit argument {}",
                        current.name(),
                        py_repr(&explicit)
                    )));
                }
            } else {
                let count = self.match_argument(current, &pattern[start + 1..])?;
                taken.push((
                    Some(action_index),
                    args[start + 1..start + 1 + count].to_vec(),
                    option_string.clone(),
                ));
                stop = start + 1 + count;
                break;
            }
        }

        for (action_index, values, _option_string) in taken {
            let Some(action_index) = action_index else {
                continue;
            };
            seen.insert(action_index);
            let action = self.actions[action_index].clone();
            self.take_action(namespace, &action, &values, extras)?;
        }
        Ok(stop)
    }

    fn take_action(
        &self,
        namespace: &mut Namespace,
        action: &Action,
        values: &[String],
        extras: &mut Vec<String>,
    ) -> Result<(), Failure> {
        match action.kind {
            ActionKind::Help => {
                let text = match self.help_renderer {
                    Some(renderer) => renderer(),
                    None => format::help(self),
                };
                return Err(Failure::Print(text));
            }
            ActionKind::Version => {
                return Err(Failure::Print(format!(
                    "{}\n",
                    action.version.as_deref().unwrap_or_default()
                )))
            }
            ActionKind::StoreTrue => {
                namespace.insert(action.dest, Json::Bool(true));
            }
            ActionKind::Store => {
                let value = match values.first() {
                    Some(first) => {
                        check_choice(self, action, first)?;
                        Json::Str(first.clone())
                    }
                    None => action.default.clone(),
                };
                namespace.insert(action.dest, value);
            }
            ActionKind::SubParsers => {
                let Some(name) = values.first() else {
                    return Ok(());
                };
                check_choice(self, action, name)?;
                let canonical = self.canonical_command(name);
                namespace.insert(action.dest, Json::Str(canonical.to_string()));
                let parser = self
                    .subparsers
                    .get(canonical)
                    .expect("the command table has a parser per name");
                // The sub-parser's leftovers belong to the top level: argparse
                // reports them against `ulauncher`, not against the command.
                let (sub_namespace, sub_extras) = parser.parse_known_args(&values[1..], None)?;
                for (key, value) in sub_namespace {
                    namespace.insert(key, value);
                }
                extras.extend(sub_extras);
            }
        }
        Ok(())
    }

    /// The command a name or alias refers to.
    fn canonical_command(&self, name: &str) -> &'static str {
        self.aliases
            .get(name)
            .copied()
            .unwrap_or_else(|| name_leak(name))
    }

    /// `_parse_optional`: read one token as an option, or `None` when it is a value.
    fn parse_optional(&self, arg: &str) -> Option<Vec<OptionTuple>> {
        if arg.is_empty() || !arg.starts_with('-') {
            return None;
        }
        if let Some(index) = self.find_option(arg) {
            return Some(vec![OptionTuple::new(index, arg)]);
        }
        if arg.chars().count() == 1 {
            return None;
        }
        if let Some((option, explicit)) = arg.split_once('=') {
            if let Some(index) = self.find_option(option) {
                let mut tuple = OptionTuple::new(index, option);
                tuple.sep = Some("=");
                tuple.explicit_arg = Some(explicit.to_string());
                return Some(vec![tuple]);
            }
        }
        let tuples = self.option_tuples(arg);
        if !tuples.is_empty() {
            return Some(tuples);
        }
        if is_negative_number(arg) && !self.has_negative_number_option() {
            return None;
        }
        if arg.contains(' ') {
            return None;
        }
        Some(vec![OptionTuple::unrecognized(arg)])
    }

    /// `_get_option_tuples`: every option a (possibly abbreviated) token could mean.
    fn option_tuples(&self, arg: &str) -> Vec<OptionTuple> {
        let chars: Vec<char> = arg.chars().collect();
        let (prefix, sep, explicit) = match arg.split_once('=') {
            Some((prefix, explicit)) => (prefix, Some("="), Some(explicit.to_string())),
            None => (arg, None, None),
        };
        let mut result = Vec::new();
        if chars.len() >= 2 && chars[1] == '-' {
            // Long options are only split at `=`, so `--verb=x` can abbreviate.
            for action in &self.actions {
                for option in &action.option_strings {
                    if option.starts_with(prefix) {
                        let mut tuple = OptionTuple::new(self.option_index(option), option);
                        tuple.explicit_arg = explicit.clone();
                        result.push(tuple);
                    }
                }
            }
        } else if !chars.is_empty() {
            // Short options may carry their value glued on (`-vtrue`).
            let short_prefix: String = chars[..2.min(chars.len())].iter().collect();
            let short_explicit: String = chars[2.min(chars.len())..].iter().collect();
            for action in &self.actions {
                for option in &action.option_strings {
                    if *option == short_prefix {
                        let mut tuple = OptionTuple::new(self.option_index(option), option);
                        tuple.sep = Some("");
                        tuple.explicit_arg = Some(short_explicit.clone());
                        result.push(tuple);
                    } else if option.starts_with(prefix) {
                        let mut tuple = OptionTuple::new(self.option_index(option), option);
                        tuple.sep = sep;
                        tuple.explicit_arg = explicit.clone();
                        result.push(tuple);
                    }
                }
            }
        }
        result
    }

    fn option_index(&self, option: &str) -> usize {
        self.find_option(option)
            .expect("option comes from an action")
    }

    fn has_negative_number_option(&self) -> bool {
        self.actions.iter().any(|action| {
            action
                .option_strings
                .iter()
                .any(|option| option.len() > 1 && option[1..].chars().all(|ch| ch.is_ascii_digit()))
        })
    }

    /// `_match_argument`: how many of `pattern` the action consumes.
    fn match_argument(&self, action: &Action, pattern: &[char]) -> Result<usize, Failure> {
        match_nargs(action, pattern)
            .ok_or_else(|| self.error(format!("argument {}: expected one argument", action.name())))
    }

    /// `_match_arguments_partial`: shorten the positional list until it matches.
    fn match_arguments_partial(&self, positionals: &[usize], pattern: &[char]) -> Vec<usize> {
        for take in (1..=positionals.len()).rev() {
            let mut counts = Vec::with_capacity(take);
            let mut index = 0;
            let mut matched = true;
            for &action_index in &positionals[..take] {
                match match_nargs(&self.actions[action_index], &pattern[index..]) {
                    Some(count) => {
                        counts.push(count);
                        index += count;
                    }
                    None => {
                        matched = false;
                        break;
                    }
                }
            }
            if matched {
                return counts;
            }
        }
        Vec::new()
    }
}

/// One interpretation of an option token.
#[derive(Debug, Clone)]
pub struct OptionTuple {
    /// `None` for a token that only looks like an option.
    pub action: Option<usize>,
    pub option_string: String,
    pub sep: Option<&'static str>,
    pub explicit_arg: Option<String>,
}

impl OptionTuple {
    fn new(action: usize, option: &str) -> Self {
        Self {
            action: Some(action),
            option_string: option.to_string(),
            sep: None,
            explicit_arg: None,
        }
    }

    fn unrecognized(arg: &str) -> Self {
        Self {
            action: None,
            option_string: arg.to_string(),
            sep: None,
            explicit_arg: None,
        }
    }
}

pub type Namespace = IndexMap<&'static str, Json>;

/// A parse outcome that ends the process.
#[derive(Debug)]
pub enum Failure {
    /// Print to stdout and exit 0 (help and version).
    Print(String),
    /// Print the usage and `prog: error: message` to stderr, exit 2.
    Error {
        prog: String,
        usage: String,
        message: String,
    },
}

fn check_choice(parser: &Parser, action: &Action, value: &str) -> Result<(), Failure> {
    if action.choices.is_empty() || action.choices.iter().any(|choice| *choice == value) {
        return Ok(());
    }
    let choices: Vec<String> = action
        .choices
        .iter()
        .map(|choice| py_repr(choice))
        .collect();
    Err(parser.error(format!(
        "argument {}: invalid choice: {} (choose from {})",
        action.name(),
        py_repr(value),
        choices.join(", ")
    )))
}

/// `repr()` for a string, which argparse uses in its error messages.
pub fn py_repr(value: &str) -> String {
    if value.contains('\'') && !value.contains('"') {
        format!("\"{value}\"")
    } else {
        format!("'{value}'")
    }
}

fn is_negative_number(value: &str) -> bool {
    let Some(rest) = value.strip_prefix('-') else {
        return false;
    };
    let mut seen_dot = false;
    for (index, ch) in rest.chars().enumerate() {
        if ch == '.' && !seen_dot && index > 0 {
            seen_dot = true;
        } else if !ch.is_ascii_digit() {
            return false;
        }
    }
    rest.chars().next().is_some_and(|ch| ch.is_ascii_digit())
}

/// Match one action's nargs pattern, returning how many pattern characters it
/// consumed (not how many values).
fn match_nargs(action: &Action, pattern: &[char]) -> Option<usize> {
    let option = !action.option_strings.is_empty();
    match action.nargs {
        Nargs::One => {
            if option {
                (pattern.first() == Some(&'A')).then_some(1)
            } else {
                let mut index = skip_dashes(pattern, 0);
                if pattern.get(index) != Some(&'A') {
                    return None;
                }
                index += 1;
                Some(skip_dashes(pattern, index))
            }
        }
        Nargs::Optional => {
            if option {
                Some(usize::from(pattern.first() == Some(&'A')))
            } else {
                let mut index = skip_dashes(pattern, 0);
                if pattern.get(index) == Some(&'A') {
                    index += 1;
                }
                Some(skip_dashes(pattern, index))
            }
        }
        Nargs::Zero => Some(if option { 0 } else { skip_dashes(pattern, 0) }),
        Nargs::Parser => {
            if option {
                (pattern.first() == Some(&'A')).then_some(pattern.len())
            } else {
                let mut index = skip_dashes(pattern, 0);
                if pattern.get(index) != Some(&'A') {
                    return None;
                }
                index += 1;
                while matches!(pattern.get(index), Some('-') | Some('A') | Some('O')) {
                    index += 1;
                }
                Some(index)
            }
        }
    }
}

/// Keep an unknown name alive for the error path (`&'static str` is the key type).
fn name_leak(name: &str) -> &'static str {
    Box::leak(name.to_string().into_boxed_str())
}

fn skip_dashes(pattern: &[char], mut index: usize) -> usize {
    while pattern.get(index) == Some(&'-') {
        index += 1;
    }
    index
}
