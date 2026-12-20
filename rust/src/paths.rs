//! Ulauncher paths, mirroring `ulauncher/paths.py`.
//!
//! Paths are resolved at runtime so tests and packagers can override them with
//! the same environment variables as the Python implementation.

use std::env;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

#[derive(Debug, Clone)]
pub struct Paths {
    /// Directory on `PYTHONPATH` for Python extensions (the bundled `ulauncher.api`).
    pub extension_python_path: PathBuf,
    pub bin_dir: PathBuf,
    pub system_prefix: PathBuf,
    pub assets: PathBuf,
    pub home: PathBuf,
    pub cache: PathBuf,
    pub xdg_data_dirs: Vec<PathBuf>,
    pub config: PathBuf,
    pub data: PathBuf,
    pub state: PathBuf,
    pub user_extensions: PathBuf,
    pub extensions_staging: PathBuf,
    pub themes_staging: PathBuf,
    pub pending_staging: PathBuf,
    pub repo_cache: PathBuf,
    pub all_extensions_dirs: Vec<PathBuf>,
    pub extensions_config: PathBuf,
    pub extensions_state: PathBuf,
    pub user_themes: PathBuf,
    pub system_themes: PathBuf,
    pub installed_themes: PathBuf,
    pub themes_state: PathBuf,
    pub log_file: PathBuf,
    pub preview_log_file: PathBuf,
}

fn home_dir() -> PathBuf {
    if let Some(home) = env::var_os("HOME") {
        if !home.is_empty() {
            return PathBuf::from(home);
        }
    }
    // Fall back to the passwd database like os.path.expanduser("~").
    unsafe {
        let mut buffer = vec![0 as libc::c_char; 4096];
        let mut passwd: libc::passwd = std::mem::zeroed();
        let mut result: *mut libc::passwd = std::ptr::null_mut();
        if libc::getpwuid_r(
            libc::getuid(),
            &mut passwd,
            buffer.as_mut_ptr(),
            buffer.len(),
            &mut result,
        ) == 0
            && !result.is_null()
            && !passwd.pw_dir.is_null()
        {
            let dir = std::ffi::CStr::from_ptr(passwd.pw_dir)
                .to_string_lossy()
                .into_owned();
            return PathBuf::from(dir);
        }
    }
    PathBuf::from("/")
}

fn absolute(path: impl AsRef<Path>) -> PathBuf {
    let path = path.as_ref();
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("/"))
            .join(path)
    }
}

/// Directory that holds the bundled Python extension API (`ulauncher.api`).
///
/// Installed layouts keep it with the other assets
/// (`<prefix>/share/ulauncher/python`), a source checkout has it in the Cargo
/// project (`rust/python`). Packagers and unusual layouts can point somewhere
/// else with `ULAUNCHER_EXTENSION_PYTHON_PATH`, which also keeps a packaged or
/// moved binary from depending on the directory it was compiled in.
fn extension_python_path(assets: &Path, override_dir: Option<OsString>) -> PathBuf {
    if let Some(directory) = override_dir {
        return absolute(directory);
    }

    let installed = assets.join("python");
    if installed.join("ulauncher").is_dir() {
        return installed;
    }

    let checkout = Path::new(env!("CARGO_MANIFEST_DIR")).join("python");
    if checkout.join("ulauncher").is_dir() {
        return absolute(checkout);
    }

    installed
}

fn current_exe_dir() -> PathBuf {
    if let Ok(exe) = env::current_exe() {
        if let Some(parent) = exe.parent() {
            return parent.to_path_buf();
        }
    }
    env::current_dir().unwrap_or_else(|_| PathBuf::from("/"))
}

fn compute_paths() -> Paths {
    let home = home_dir();
    let data_dirs_raw = env::var("XDG_DATA_DIRS")
        .ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "/usr/local/share/:/usr/share/".to_string());
    let xdg_data_dirs: Vec<PathBuf> = data_dirs_raw
        .split(':')
        .filter(|part| !part.is_empty())
        .map(PathBuf::from)
        .collect();

    let bin_dir = env::args_os()
        .next()
        .map(PathBuf::from)
        .and_then(|argv0| {
            let argv0 = absolute(argv0);
            argv0.parent().map(Path::to_path_buf)
        })
        .unwrap_or_else(current_exe_dir);

    let system_prefix = env::var_os("ULAUNCHER_SYSTEM_PREFIX")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| bin_dir.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("/usr"));

    let assets = env::var_os("ULAUNCHER_SYSTEM_DATA_DIR")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| system_prefix.join("share").join("ulauncher"));
    let assets = absolute(assets);

    let cache_root = env::var_os("XDG_CACHE_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".cache"));
    let config_root = env::var_os("XDG_CONFIG_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".config"));
    let data_root = env::var_os("XDG_DATA_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".local").join("share"));
    let state_root = env::var_os("XDG_STATE_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".local").join("state"));

    let cache = cache_root.join("ulauncher");
    let config = config_root.join("ulauncher");
    let data = data_root.join("ulauncher");
    let state = state_root.join("ulauncher");
    let user_extensions = data.join("extensions");
    let extensions_staging = data.join(".staging").join("extensions");
    let themes_staging = data.join(".staging").join("themes");
    let pending_staging = data.join(".staging").join("pending");
    let repo_cache = data.join(".repo-cache");

    let mut all_extensions_dirs = vec![user_extensions.clone()];
    for dir in &xdg_data_dirs {
        all_extensions_dirs.push(dir.join("ulauncher").join("extensions"));
    }

    let extensions_config = config.join("ext_preferences");
    let extensions_state = state.join("ext_state");
    let user_themes = config.join("user-themes");
    let system_themes = assets.join("themes");
    let installed_themes = data.join("themes");
    let themes_state = state.join("theme_state");
    let log_file = state.join("last.log");
    let preview_log_file = state.join("preview.log");

    Paths {
        extension_python_path: extension_python_path(
            &assets,
            env::var_os("ULAUNCHER_EXTENSION_PYTHON_PATH")
                .filter(|value| !value.is_empty()),
        ),
        bin_dir,
        system_prefix,
        assets,
        home,
        cache,
        xdg_data_dirs,
        config,
        data,
        state,
        user_extensions,
        extensions_staging,
        themes_staging,
        pending_staging,
        repo_cache,
        all_extensions_dirs,
        extensions_config,
        extensions_state,
        user_themes,
        system_themes,
        installed_themes,
        themes_state,
        log_file,
        preview_log_file,
    }
}

pub fn paths() -> &'static Paths {
    static PATHS: OnceLock<Paths> = OnceLock::new();
    PATHS.get_or_init(compute_paths)
}

pub fn assets() -> PathBuf {
    paths().assets.clone()
}

pub fn config() -> PathBuf {
    paths().config.clone()
}

pub fn state() -> PathBuf {
    paths().state.clone()
}

pub fn data() -> PathBuf {
    paths().data.clone()
}

pub fn cache() -> PathBuf {
    paths().cache.clone()
}

pub fn home() -> PathBuf {
    paths().home.clone()
}

/// Snapshot of `not os.path.exists(paths.CONFIG)` at startup.
///
/// The directories are created by `ensure_runtime_dirs` before the app runs, so
/// checking lazily would always report false. `cli::run_command` forces the
/// snapshot before creating any directory.
pub fn is_first_run() -> bool {
    static FIRST_RUN: OnceLock<bool> = OnceLock::new();
    *FIRST_RUN.get_or_init(|| !paths().config.exists())
}

/// Snapshot of `not os.path.exists(paths.STATE)` at startup.
pub fn is_first_v6_run() -> bool {
    static FIRST_V6_RUN: OnceLock<bool> = OnceLock::new();
    *FIRST_V6_RUN.get_or_init(|| !paths().state.exists())
}

pub fn application_id() -> &'static str {
    "io.ulauncher.Ulauncher"
}

pub fn dbus_path() -> &'static str {
    "/io/ulauncher/Ulauncher"
}

pub fn api_version() -> &'static str {
    "3.0"
}

/// The interpreter the Python `bin/ulauncher` wrapper would use (`sys.executable`).
///
/// Overridable so tests and packaged installs can point at a specific venv.
pub fn python_executable() -> String {
    static PYTHON: OnceLock<String> = OnceLock::new();
    PYTHON
        .get_or_init(|| {
            std::env::var("ULAUNCHER_PYTHON")
                .ok()
                .filter(|value| !value.is_empty())
                .unwrap_or_else(|| "python3".to_string())
        })
        .clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = env::temp_dir().join(format!(
            "ulauncher-rs-paths-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch directory");
        dir
    }

    #[test]
    fn an_installed_python_api_wins_over_the_checkout() {
        let assets = scratch("installed");
        std::fs::create_dir_all(assets.join("python").join("ulauncher")).unwrap();
        assert_eq!(
            extension_python_path(&assets, None),
            assets.join("python"),
            "an installed prefix must not fall back to the build directory"
        );
    }

    #[test]
    fn a_source_checkout_falls_back_to_the_cargo_project() {
        let assets = scratch("checkout");
        assert_eq!(
            extension_python_path(&assets, None),
            absolute(Path::new(env!("CARGO_MANIFEST_DIR")).join("python")),
            "a checkout without installed assets reads the API from rust/python"
        );
    }

    #[test]
    fn the_override_wins_over_every_layout() {
        let assets = scratch("override");
        std::fs::create_dir_all(assets.join("python").join("ulauncher")).unwrap();
        assert_eq!(
            extension_python_path(&assets, Some(OsString::from("/opt/ulauncher/python"))),
            PathBuf::from("/opt/ulauncher/python")
        );
    }
}
