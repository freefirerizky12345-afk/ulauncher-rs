//! Command handlers, mirroring `ulauncher/cli/commands/*.py`.
//!
//! Every entry point returns a process exit code; the ones that hand off to the
//! running app never return, matching Python's `os.execlp`.

use std::path::{Path, PathBuf};
use std::rc::Rc;

use crate::cli::CliArguments;
use crate::install_source::parse_repo_url;
use crate::paths;

pub mod extensions;
pub mod install;
pub mod preview;
pub mod show;
pub mod start;
pub mod themes;
pub mod toggle;
pub mod uninstall;
pub mod upgrade;

/// Dispatch to the selected command.
pub fn run(command: &str, args: &CliArguments) -> i32 {
    match command {
        "start" => start::run(args),
        "show" => show::run(args),
        "toggle" => toggle::run(args),
        "extensions" => extensions::run(args),
        "themes" => themes::run(args),
        "install" => install::run(args),
        "uninstall" => uninstall::run(args),
        "upgrade" => upgrade::run(args),
        "preview" => preview::run(args),
        other => {
            log::error!("Unknown command: {other}");
            2
        }
    }
}

/// `run_blocking`: run a GLib main loop until `start`'s operation reports back.
///
/// `start` may call back synchronously (an extension with no dependencies does),
/// and GLib does not treat a `quit()` before `run()` as pending, so the loop is
/// only entered when the operation has not finished yet.
pub fn run_blocking<T: 'static, F>(start: F) -> Result<T, crate::install_errors::InstallError>
where
    F: FnOnce(Box<dyn FnOnce(T)>, Box<dyn FnOnce(crate::install_errors::InstallError)>),
{
    use std::cell::RefCell;
    use std::rc::Rc;

    let loop_ = glib::MainLoop::new(None, false);
    let result: Rc<RefCell<Option<T>>> = Rc::new(RefCell::new(None));
    let error: Rc<RefCell<Option<crate::install_errors::InstallError>>> =
        Rc::new(RefCell::new(None));
    let completed = Rc::new(RefCell::new(false));

    let success_result = Rc::clone(&result);
    let success_completed = Rc::clone(&completed);
    let success_loop = loop_.clone();
    let on_success = Box::new(move |value: T| {
        let mut done = success_completed.borrow_mut();
        if *done {
            return;
        }
        *done = true;
        *success_result.borrow_mut() = Some(value);
        drop(done);
        success_loop.quit();
    });

    let error_result = Rc::clone(&error);
    let error_completed = Rc::clone(&completed);
    let error_loop = loop_.clone();
    let on_error = Box::new(move |value: crate::install_errors::InstallError| {
        let mut done = error_completed.borrow_mut();
        if *done {
            return;
        }
        *done = true;
        *error_result.borrow_mut() = Some(value);
        drop(done);
        error_loop.quit();
    });

    start(on_success, on_error);
    if !*completed.borrow() {
        loop_.run();
    }
    if let Some(error) = error.borrow_mut().take() {
        return Err(error);
    }
    let value = result.borrow_mut().take().expect("a callback ran");
    Ok(value)
}

/// The shared registry, built once and reused by the commands (Python caches it
/// with `lru_cache`).
pub fn ext_registry() -> Rc<crate::extension_registry::ExtensionRegistry> {
    thread_local! {
        static REGISTRY: std::cell::OnceCell<Rc<crate::extension_registry::ExtensionRegistry>> =
            const { std::cell::OnceCell::new() };
    }
    REGISTRY.with(|cell| {
        Rc::clone(
            cell.get_or_init(|| Rc::new(crate::extension_registry::ExtensionRegistry::new(None))),
        )
    })
}

/// `normalize_install_arg`: keep URLs as-is, resolve paths that exist.
pub fn normalize_install_arg(path: &str) -> String {
    if path.contains("://") {
        return path.to_string();
    }
    match Path::new(path).canonicalize() {
        Ok(resolved) => resolved.to_string_lossy().into_owned(),
        Err(_) => path.to_string(),
    }
}

/// `_install_arg_id`: the argument's repo id, falling back to the argument.
fn install_arg_id(input: &str) -> String {
    let arg = normalize_install_arg(input);
    match parse_repo_url(&arg) {
        Ok(parsed) => parsed.repo_id,
        Err(_) => arg,
    }
}

/// `get_ext_record`: the installed extension matching the argument, if any.
pub fn get_ext_record(input: &str) -> Option<crate::extension_record::ExtensionRecord> {
    ext_registry().get(&install_arg_id(input))
}

/// `get_theme_id`: the installed theme matching the argument, if any.
pub fn get_theme_id(input: &str) -> Option<String> {
    let arg = install_arg_id(input);
    crate::theme_installer::installed_ids()
        .into_iter()
        .find(|repo_id| *repo_id == arg)
}

/// The staging root used while installing, resolved lazily like `paths` does.
pub fn pending_staging() -> PathBuf {
    paths::paths().pending_staging.clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_blocking_returns_a_synchronous_result() {
        let value: Result<u32, _> = run_blocking(|done, _fail| done(7));
        assert_eq!(value.unwrap(), 7);
    }

    #[test]
    fn run_blocking_reports_an_error() {
        let value: Result<u32, _> = run_blocking(|_done, fail| {
            fail(crate::install_errors::InstallError::Install("boom".into()))
        });
        assert_eq!(value.unwrap_err().message(), "boom");
    }

    #[test]
    fn install_args_keep_urls() {
        assert_eq!(
            normalize_install_arg("https://example.com/a/b"),
            "https://example.com/a/b"
        );
    }
}
