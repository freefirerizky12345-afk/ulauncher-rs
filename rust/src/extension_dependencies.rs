//! Extension Python dependencies, mirroring
//! `ulauncher/modes/extensions/extension_dependencies.py`.

use std::path::{Path, PathBuf};

use crate::extension_manifest::ExtError;

pub const DEPS_OUT_SUBDIR: &str = ".dependencies";

/// `ExtensionDependencies`.
pub struct ExtensionDependencies {
    pub ext_id: String,
    pub path: PathBuf,
}

impl ExtensionDependencies {
    pub fn new(ext_id: &str, path: impl AsRef<Path>) -> Self {
        Self {
            ext_id: ext_id.to_string(),
            path: path.as_ref().to_path_buf(),
        }
    }

    fn requirements_file(&self) -> PathBuf {
        self.path.join("requirements.txt")
    }

    fn deps_path(&self) -> PathBuf {
        self.path.join(DEPS_OUT_SUBDIR)
    }

    /// `get_dependencies_path`: the deps dir, only when there is a requirements
    /// file and the directory exists.
    pub fn get_dependencies_path(&self) -> Option<PathBuf> {
        if !self.requirements_file().is_file() || !self.deps_path().is_dir() {
            return None;
        }
        Some(self.deps_path())
    }

    /// `_read_requirements`: the stripped file, or `None` when it does not exist.
    pub fn read_requirements(&self) -> Result<Option<String>, ExtError> {
        let path = self.requirements_file();
        let text = match std::fs::read(&path) {
            Ok(bytes) => match String::from_utf8(bytes) {
                Ok(text) => text,
                Err(error) => {
                    return Err(ExtError::Dependency(format!(
                        "Could not read {}: {error}",
                        path.display()
                    )))
                }
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(ExtError::Dependency(format!(
                    "Could not read {}: {error}",
                    path.display()
                )))
            }
        };
        Ok(Some(text.trim().to_string()))
    }

    /// The command `install` runs, exposed so tests can assert it without pip.
    pub fn install_command(&self) -> Vec<String> {
        vec![
            crate::paths::python_executable(),
            "-m".to_string(),
            "pip".to_string(),
            "install".to_string(),
            "-r".to_string(),
            self.requirements_file().to_string_lossy().into_owned(),
            "--target".to_string(),
            self.deps_path().to_string_lossy().into_owned(),
        ]
    }

    /// `install(on_success, on_error)`: run pip without blocking.
    ///
    /// An extension without requirements succeeds synchronously, which matters
    /// for callers that drive their own main loop.
    pub fn install(&self, on_success: Box<dyn FnOnce(&str)>, on_error: Box<dyn FnOnce(ExtError)>) {
        let requirements = match self.read_requirements() {
            Ok(requirements) => requirements,
            Err(error) => {
                on_error(error);
                return;
            }
        };
        let Some(requirements) = requirements else {
            on_success("");
            return;
        };
        if requirements.is_empty() {
            on_success("");
            return;
        }

        let command = self.install_command();
        let command_str = command.join(" ");
        log::info!(
            "Installing dependencies for {}. Running: {command_str}",
            self.ext_id
        );
        let failure_command = command_str.clone();
        crate::subprocess_utils::run_command(
            command,
            None,
            Box::new(move |result| match result {
                Ok(stdout) => {
                    log::info!("Installation successful. Output: {stdout}");
                    on_success(&stdout);
                }
                Err(error) => {
                    // `run_command` reports a non-zero pip exit as a
                    // CalledProcessError whose stderr holds the diagnostics.
                    let output =
                        match &error {
                            crate::subprocess_utils::CommandError::CalledProcess {
                                stderr, ..
                            } if !stderr.is_empty() => stderr.clone(),
                            crate::subprocess_utils::CommandError::CalledProcess {
                                stdout, ..
                            } if !stdout.is_empty() => stdout.clone(),
                            other => other.to_string(),
                        };
                    log::error!("Error during installation. Output: {output}");
                    on_error(ExtError::Dependency(format!(
                        "$ {failure_command}\n{output}"
                    )));
                }
            }),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("ulauncher-rs-deps-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn dependencies_path_needs_both_files_and_directory() {
        let dir = temp_dir("path");
        let deps = ExtensionDependencies::new("ext", &dir);
        assert_eq!(deps.get_dependencies_path(), None);

        std::fs::write(dir.join("requirements.txt"), "six\n").unwrap();
        assert_eq!(deps.get_dependencies_path(), None);

        std::fs::create_dir(dir.join(DEPS_OUT_SUBDIR)).unwrap();
        assert_eq!(
            deps.get_dependencies_path(),
            Some(dir.join(DEPS_OUT_SUBDIR))
        );
        // A requirements file alone is not enough for install to fail: it runs pip.
        assert_eq!(deps.read_requirements().unwrap().as_deref(), Some("six"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_or_empty_requirements_succeed_without_pip() {
        let dir = temp_dir("empty");
        let deps = ExtensionDependencies::new("ext", &dir);
        assert_eq!(deps.read_requirements().unwrap(), None);

        let called = std::rc::Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
        let captured = std::rc::Rc::clone(&called);
        let failed = std::rc::Rc::clone(&called);
        deps.install(
            Box::new(move |stdout| captured.borrow_mut().push(format!("ok:{stdout}"))),
            Box::new(move |error| failed.borrow_mut().push(format!("err:{error}"))),
        );
        assert_eq!(*called.borrow(), vec!["ok:".to_string()]);

        // Whitespace-only requirements count as empty too.
        std::fs::write(dir.join("requirements.txt"), "  \n\t\n").unwrap();
        deps.install(
            Box::new(|_| {}),
            Box::new(|error| panic!("unexpected error: {error}")),
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn install_command_matches_python() {
        let deps = ExtensionDependencies::new("com.example.ext", "/tmp/ext");
        let command = deps.install_command();
        assert_eq!(command[0], crate::paths::python_executable());
        assert_eq!(
            &command[1..],
            &[
                "-m",
                "pip",
                "install",
                "-r",
                "/tmp/ext/requirements.txt",
                "--target",
                "/tmp/ext/.dependencies"
            ]
        );
    }
}
