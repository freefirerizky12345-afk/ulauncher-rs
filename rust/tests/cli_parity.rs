//! Compare the Rust CLI with the recorded Python behavior.
//!
//! The fixture holds the Python CLI's parse outcomes, help and usage texts, all
//! recorded at 80 columns (see `fixtures/generate_cli_oracle.py`). Parsing is
//! checked here; running commands is not, because they touch the network, the
//! filesystem, or a main loop.

use ulauncher_rs::argparse::Failure;
use ulauncher_rs::cli;
use ulauncher_rs::json::{self, Json};

fn fixture() -> Json {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("cli_oracle.json");
    let text = std::fs::read_to_string(path).expect("the fixture exists");
    json::parse_py(&text).expect("the fixture is JSON")
}

#[test]
fn version_matches_the_python_release() {
    let fixture = fixture();
    assert_eq!(
        fixture.get("version").and_then(Json::as_str),
        Some(cli::version())
    );
}

#[test]
fn help_text_matches_the_python_output() {
    let fixture = fixture();
    let expected = fixture
        .get("help")
        .and_then(|help| help.get(""))
        .and_then(Json::as_str)
        .expect("the top-level help was recorded");
    assert_eq!(cli::help_text(), expected);
}

#[test]
fn subcommand_help_matches() {
    let fixture = fixture();
    let recorded = fixture.get("help").expect("help was recorded");
    let parser = cli::parser();
    for name in [
        "start",
        "show",
        "toggle",
        "extensions",
        "themes",
        "install",
        "uninstall",
        "upgrade",
        "preview",
    ] {
        let expected = recorded
            .get(name)
            .and_then(Json::as_str)
            .unwrap_or_else(|| panic!("{name} help was recorded"));
        let sub = parser.subparsers.get(name).expect("the command exists");
        assert_eq!(
            ulauncher_rs::argparse::format::help(sub),
            expected,
            "help for {name}"
        );
    }
}

#[test]
fn usage_lines_match() {
    let fixture = fixture();
    let recorded = fixture.get("usage").expect("usage was recorded");
    let parser = cli::parser();
    let expected = recorded.get("").and_then(Json::as_str).unwrap();
    assert_eq!(
        ulauncher_rs::argparse::format::usage_line(&parser),
        expected
    );
    for name in ["show", "preview", "install"] {
        let expected = recorded.get(name).and_then(Json::as_str).unwrap();
        let sub = parser.subparsers.get(name).expect("the command exists");
        assert_eq!(
            ulauncher_rs::argparse::format::usage_line(sub),
            expected,
            "usage for {name}"
        );
    }
}

#[test]
fn parse_outcomes_match() {
    let fixture = fixture();
    let cases = fixture
        .get("cases")
        .and_then(Json::as_array)
        .expect("cases were recorded");
    let mut failures = Vec::new();
    for case in cases {
        let args: Vec<String> = case
            .get("args")
            .and_then(Json::as_array)
            .expect("args are recorded")
            .iter()
            .filter_map(|value| value.as_str().map(str::to_string))
            .collect();
        let outcome = cli::parse(args.clone());
        match case.get("parsed") {
            Some(expected) => {
                let parsed = match outcome {
                    Ok(parsed) => parsed,
                    Err(failure) => {
                        failures.push(format!("{args:?}: unexpectedly failed with {failure:?}"));
                        continue;
                    }
                };
                let string = |key: &str| {
                    expected
                        .get(key)
                        .and_then(Json::as_str)
                        .unwrap_or_default()
                        .to_string()
                };
                let expected_args = cli::CliArguments {
                    verbose: expected
                        .get("verbose")
                        .and_then(Json::as_bool)
                        .unwrap_or(false),
                    input: string("input"),
                    path: string("path"),
                    query: expected
                        .get("query")
                        .and_then(Json::as_str)
                        .map(str::to_string),
                    with_debugger: expected
                        .get("with_debugger")
                        .and_then(Json::as_bool)
                        .unwrap_or(false),
                    command: string("command"),
                };
                if parsed != expected_args {
                    failures.push(format!("{args:?}: got {parsed:?}, want {expected_args:?}"));
                }
            }
            None => {
                let expected_exit = case.get("exit").and_then(Json::as_i64).unwrap_or(0);
                let expected_stdout = case
                    .get("stdout")
                    .and_then(Json::as_str)
                    .unwrap_or_default();
                let expected_stderr = case
                    .get("stderr")
                    .and_then(Json::as_str)
                    .unwrap_or_default();
                match outcome {
                    Ok(parsed) => failures.push(format!(
                        "{args:?}: parsed as {parsed:?}, want exit {expected_exit}"
                    )),
                    Err(Failure::Print(text)) => {
                        if expected_exit != 0 || text != expected_stdout {
                            failures.push(format!(
                                "{args:?}: printed {text:?}, want {expected_stdout:?} (exit {expected_exit})"
                            ));
                        }
                    }
                    Err(Failure::Error {
                        prog,
                        usage,
                        message,
                    }) => {
                        let text =
                            ulauncher_rs::argparse::format::error_output(&prog, &usage, &message);
                        if expected_exit != 2 || text != expected_stderr {
                            failures.push(format!(
                                "{args:?}: errored with {text:?}, want {expected_stderr:?} (exit {expected_exit})"
                            ));
                        }
                    }
                }
            }
        }
    }
    assert!(
        failures.is_empty(),
        "{} mismatches:\n{}",
        failures.len(),
        failures.join("\n")
    );
}
