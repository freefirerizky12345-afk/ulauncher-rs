//! Theme installation, mirroring `ulauncher/internals/theme_installer.py`.
//!
//! Installation is two-phase: the repo is downloaded into a staging dir, then
//! swapped into place with its state written in the same step. A failed step
//! discards the staging dir so the next attempt starts clean.

use std::path::{Path, PathBuf};

use crate::data::{ConfSpec, JsonConf};
use crate::fs::{swap_dir, StagingDir};
use crate::install_errors::InstallError;
use crate::install_source::{categorize, clear_repo_cache, resolve_source, InstallSource};
use crate::json::Json;
use crate::paths;

/// Install state for one theme. Field order matches Python's class body so the
/// saved JSON keys stay in the same order.
#[derive(Debug, Clone, Copy, Default)]
pub struct ThemeStateSpec;

impl ConfSpec for ThemeStateSpec {
    fn defaults() -> indexmap::IndexMap<String, Json> {
        let mut map = indexmap::IndexMap::new();
        map.insert("url".to_string(), Json::Str(String::new()));
        map.insert("commit_hash".to_string(), Json::Str(String::new()));
        map.insert("commit_time".to_string(), Json::Str(String::new()));
        map.insert("updated_at".to_string(), Json::Str(String::new()));
        map
    }
}

pub type ThemeState = JsonConf<ThemeStateSpec>;

pub fn state_path(repo_id: &str) -> PathBuf {
    paths::paths().themes_state.join(format!("{repo_id}.json"))
}

pub fn load_state(repo_id: &str) -> ThemeState {
    ThemeState::load(state_path(repo_id))
}

pub fn installed_dir(repo_id: &str) -> PathBuf {
    paths::paths().installed_themes.join(repo_id)
}

/// The repo ids of every installed theme.
pub fn installed_ids() -> Vec<String> {
    let root = paths::paths().installed_themes.clone();
    let Ok(entries) = std::fs::read_dir(&root) else {
        return Vec::new();
    };
    let mut ids: Vec<String> = entries
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.path().is_dir())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    // Match the loader, which tolerates unreadable paths rather than crashing.
    ids.sort();
    ids
}

fn isoformat_utc(timestamp: f64) -> Option<String> {
    if !timestamp.is_finite() {
        return None;
    }
    let seconds = timestamp.trunc();
    let nanos = ((timestamp - seconds) * 1e9).round() as i64;
    let utc = glib::DateTime::from_unix_utc(seconds as i64).ok()?;
    let base = utc.format("%Y-%m-%dT%H:%M:%S").ok()?.to_string();
    // Python omits the fraction when it is zero.
    let suffix = if nanos == 0 {
        String::new()
    } else {
        // `microsecond` is what Python keeps; trim trailing zeros like isoformat does.
        let micros = (nanos / 1000).abs();
        if micros == 0 {
            String::new()
        } else {
            let text = format!("{micros:06}");
            format!(".{}", text.trim_end_matches('0'))
        }
    };
    Some(format!("{base}{suffix}+00:00"))
}

/// Swap a staged repo into place as a theme and record its install state.
pub fn finalize_install(
    staging_dir: &Path,
    repo_id: &str,
    url: &str,
    commit_hash: &str,
    commit_timestamp: f64,
) -> Result<(), InstallError> {
    match categorize(staging_dir) {
        Err(error) => return Err(InstallError::Install(error)),
        Ok("theme") => {}
        Ok(_) => {
            return Err(InstallError::Install(format!(
                "{url} is an extension, not a theme"
            )))
        }
    }
    let target = installed_dir(repo_id);
    if !swap_dir(staging_dir, &target) {
        return Err(InstallError::Install(format!(
            "Failed to swap the staged theme into {}",
            target.display()
        )));
    }
    let state = load_state(repo_id);
    let commit_time = isoformat_utc(commit_timestamp).unwrap_or_default();
    let now = glib::DateTime::now_utc()
        .ok()
        .and_then(|value| value.format("%Y-%m-%dT%H:%M:%S%:z").ok())
        .map(|value| value.to_string())
        .unwrap_or_default();
    let updated = state.update_pairs(&[
        ("url", Json::Str(url.to_string())),
        ("commit_hash", Json::Str(commit_hash.to_string())),
        ("commit_time", Json::Str(commit_time)),
        ("updated_at", Json::Str(now)),
    ]);
    if let Err(error) = updated {
        return Err(InstallError::Install(format!(
            "Failed to save the theme state of {repo_id}: {error}"
        )));
    }
    if !state.save() {
        // Better to fail than leave state that upgrades would break on later.
        return Err(InstallError::Install(format!(
            "Failed to save the theme state of {repo_id}"
        )));
    }
    Ok(())
}

/// Remove an installed theme repo and its state. Returns whether the directory existed.
pub fn uninstall(repo_id: &str) -> Result<bool, InstallError> {
    let target = installed_dir(repo_id);
    let existed = target.is_dir();
    if existed {
        // Not ignore-errors: a failed removal must surface.
        std::fs::remove_dir_all(&target)?;
    }
    match std::fs::remove_file(state_path(repo_id)) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    // Drop the cached state so the old data can't resurface.
    load_state(repo_id).clear();
    // The bare-clone cache is disposable, so drop it to reclaim disk.
    clear_repo_cache(repo_id);
    Ok(existed)
}

/// Download a theme repo into staging and install it, reporting its repo id.
///
/// Runs the download on a worker thread and delivers the result on the caller's
/// main context, matching the callback contract of the Python version.
pub fn download<F>(url: &str, commit_hash: Option<String>, on_done: F)
where
    F: FnOnce(Result<String, InstallError>) + Send + 'static,
{
    log::info!("Installing theme: {url}");
    let source = match resolve_source(url) {
        Ok(source) => source,
        Err(error) => {
            on_done(Err(error));
            return;
        }
    };
    let context = glib::MainContext::ref_thread_default();
    let url = url.to_string();
    std::thread::spawn(move || {
        let result = download_blocking(&source, &url, commit_hash.as_deref());
        context.invoke(move || on_done(result));
    });
}

/// Blocking form of [`download`] for the CLI, which has no main loop of its own.
pub fn download_once(url: &str, commit_hash: Option<String>) -> Result<String, InstallError> {
    let source = resolve_source(url)?;
    download_blocking(&source, url, commit_hash.as_deref())
}

/// Blocking form of [`check_update`], for the CLI.
pub fn check_update_once(repo_id: &str) -> Result<(bool, String), InstallError> {
    let state = load_state(repo_id);
    let url = state.get_str_or("url", "");
    let installed_hash = state.get_str_or("commit_hash", "");
    let source = resolve_source(&url)?;
    let latest = source.get_compatible_hash()?;
    Ok((installed_hash != latest, latest))
}

fn download_blocking(
    source: &InstallSource,
    url: &str,
    commit_hash: Option<&str>,
) -> Result<String, InstallError> {
    let mut staging = StagingDir::new(&paths::paths().themes_staging, &source.repo_id);
    let staging_dir = match staging.prepare() {
        Ok(path) => path,
        Err(error) => return Err(error.into()),
    };
    let result = source
        .download(&staging_dir, commit_hash)
        .and_then(|(hash, timestamp)| {
            finalize_install(&staging_dir, &source.repo_id, url, &hash, timestamp)
        });
    match result {
        Ok(()) => {
            // The swap consumed the staged tree, so there is nothing left to delete.
            staging.commit();
            staging.discard();
            log::info!("Theme {} installed successfully", source.repo_id);
            Ok(source.repo_id.clone())
        }
        Err(error) => {
            staging.discard();
            Err(error)
        }
    }
}

/// Whether the installed theme's remote has a newer HEAD, and that commit hash.
pub fn check_update<F>(repo_id: &str, on_done: F)
where
    F: FnOnce(Result<(bool, String), InstallError>) + Send + 'static,
{
    let state = load_state(repo_id);
    let url = state.get_str_or("url", "");
    let installed_hash = state.get_str_or("commit_hash", "");
    let source = match resolve_source(&url) {
        Ok(source) => source,
        Err(error) => {
            on_done(Err(error));
            return;
        }
    };
    let context = glib::MainContext::ref_thread_default();
    std::thread::spawn(move || {
        let result = source
            .get_compatible_hash()
            .map(|latest| (installed_hash != latest, latest));
        context.invoke(move || on_done(result));
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn temp_dir(name: &str) -> PathBuf {
        let id = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "ulauncher-rs-theme-{}-{id}-{name}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn isoformat_matches_python() {
        assert_eq!(
            isoformat_utc(1_700_000_000.0).as_deref(),
            Some("2023-11-14T22:13:20+00:00")
        );
        assert_eq!(
            isoformat_utc(1_700_000_000.5).as_deref(),
            Some("2023-11-14T22:13:20.5+00:00")
        );
        assert_eq!(isoformat_utc(f64::NAN), None);
    }

    #[test]
    fn finalize_rejects_non_themes() {
        let staging = temp_dir("finalize-unrecognized");
        std::fs::write(staging.join("readme.txt"), "hello").unwrap();
        let error = finalize_install(&staging, "test_finalize_unrecognized", "url", "abc", 1.7e9)
            .unwrap_err();
        assert!(error.message().contains("not a recognized"));

        std::fs::write(
            staging.join("manifest.json"),
            r#"{"name": "x", "api_version": "3"}"#,
        )
        .unwrap();
        let error =
            finalize_install(&staging, "test_finalize_extension", "url", "abc", 1.7e9).unwrap_err();
        assert_eq!(error.message(), "url is an extension, not a theme");
        let _ = std::fs::remove_dir_all(&staging);
    }

    #[test]
    fn uninstall_reports_whether_the_dir_existed() {
        // The theme dir does not exist in a fresh environment, so the first call is false.
        assert!(!uninstall("ulauncher-rs-test-missing-theme").unwrap());
    }
}
