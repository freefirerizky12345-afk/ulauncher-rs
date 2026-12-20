//! `ulauncher` entry point, mirroring `ulauncher/__main__.py`.
//!
//! Parsing happens first so `--help` and `--version` never touch the runtime
//! directories, exactly like the Python CLI.

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cli_args = match ulauncher_rs::cli::parse(args) {
        Ok(args) => args,
        Err(failure) => std::process::exit(ulauncher_rs::cli::exit_code_for(&failure)),
    };
    std::process::exit(ulauncher_rs::cli::run_command(&cli_args));
}
