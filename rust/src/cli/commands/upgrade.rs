//! `ulauncher upgrade`, mirroring `ulauncher/cli/commands/upgrade.py`.

use crate::cli::CliArguments;
use crate::install_errors::InstallError;
use crate::json::Json;

/// What happened to one extension or theme.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Updated,
    Current,
    Failed,
}

/// Log a source problem, at `error` for the one-off case and `warning` for the
/// batch: a single failed extension must not stop the others.
fn log_url_error(ext_id: &str, url: &str, fatal: bool) {
    let local = url.starts_with('/') || url.starts_with("file://");
    let message = if local {
        format!(
            "Could not upgrade {ext_id}: local path '{url}' no longer exists. Reinstall with: ulauncher install <new-path>"
        )
    } else {
        format!("Could not upgrade {ext_id}: invalid URL '{url}'")
    };
    if fatal {
        log::error!("{message}");
    } else {
        log::warn!("{message}");
    }
}

fn log_at(fatal: bool, message: &str) {
    if fatal {
        log::error!("{message}");
    } else {
        log::warn!("{message}");
    }
}

/// Upgrade one extension, logging instead of returning the error.
pub fn upgrade_extension(
    record: &crate::extension_record::ExtensionRecord,
    fatal: bool,
) -> Outcome {
    let update = {
        let registry = super::ext_registry();
        let record = record.clone();
        super::run_blocking(move |done, fail| registry.update(&record, done, fail))
    };
    match update {
        Ok(updated) => {
            if updated {
                Outcome::Updated
            } else {
                Outcome::Current
            }
        }
        Err(InstallError::Url(_)) => {
            log_url_error(&record.id, &record.update_url(), fatal);
            Outcome::Failed
        }
        Err(InstallError::Network(_)) => {
            log_at(
                fatal,
                &format!("Network error: Could not upgrade {}", record.id),
            );
            Outcome::Failed
        }
        Err(InstallError::Install(_)) => {
            // `update()` already logged the details, so keep the batch going.
            log_at(fatal, &format!("Could not upgrade {}", record.id));
            Outcome::Failed
        }
    }
}

pub fn upgrade_one(record: &crate::extension_record::ExtensionRecord) -> bool {
    if !record.is_manageable() {
        log::error!(
            "Extension {} is externally managed and can not be upgraded ({})",
            record.id,
            record.path.display()
        );
        return false;
    }
    let outcome = upgrade_extension(record, true);
    if outcome == Outcome::Updated {
        // One EventBus argument: the list of extension ids to reload.
        crate::dbus::dbus_trigger_event(
            "extensions:reload",
            &[Json::Array(vec![Json::Str(record.id.clone())])],
        );
    }
    outcome != Outcome::Failed
}

pub fn upgrade_one_theme(repo_id: &str) -> bool {
    upgrade_theme(repo_id, true) != Outcome::Failed
}

/// Upgrade one installed theme, logging instead of returning the error.
pub fn upgrade_theme(repo_id: &str, fatal: bool) -> Outcome {
    let state = crate::theme_installer::load_state(repo_id);
    let url = state.get_str_or("url", "");
    if url.is_empty() {
        log_at(
            fatal,
            &format!("Could not upgrade theme {repo_id}: no source URL recorded"),
        );
        return Outcome::Failed;
    }
    let installed_hash = state.get_str_or("commit_hash", "");

    let (has_update, commit_hash) = match crate::theme_installer::check_update_once(repo_id) {
        Ok(value) => value,
        Err(InstallError::Url(_)) => {
            log_url_error(repo_id, &url, fatal);
            return Outcome::Failed;
        }
        Err(InstallError::Network(_)) => {
            log_at(
                fatal,
                &format!("Network error: Could not upgrade theme {repo_id}"),
            );
            return Outcome::Failed;
        }
        Err(error) => {
            // Nothing else logs the theme details.
            log_at(
                fatal,
                &format!("Could not upgrade theme {repo_id}: {error}"),
            );
            return Outcome::Failed;
        }
    };
    if !has_update {
        log::info!("Theme \"{repo_id}\" is already on the latest version");
        return Outcome::Current;
    }
    log::info!(
        "Updating theme \"{repo_id}\" from commit {} to {}",
        truncate_hash(&installed_hash),
        truncate_hash(&commit_hash)
    );

    let downloaded = crate::theme_installer::download_once(&url, Some(commit_hash.clone()));
    match downloaded {
        Ok(_) => Outcome::Updated,
        Err(InstallError::Url(_)) => {
            log_url_error(repo_id, &url, fatal);
            Outcome::Failed
        }
        Err(InstallError::Network(_)) => {
            log_at(
                fatal,
                &format!("Network error: Could not upgrade theme {repo_id}"),
            );
            Outcome::Failed
        }
        Err(error) => {
            log_at(
                fatal,
                &format!("Could not upgrade theme {repo_id}: {error}"),
            );
            Outcome::Failed
        }
    }
}

fn truncate_hash(hash: &str) -> String {
    hash.chars().take(8).collect()
}

pub fn run(args: &CliArguments) -> i32 {
    if !args.input.is_empty() {
        if let Some(record) = super::get_ext_record(&args.input) {
            return if upgrade_one(&record) { 0 } else { 1 };
        }
        if let Some(theme_id) = super::get_theme_id(&args.input) {
            return if upgrade_one_theme(&theme_id) { 0 } else { 1 };
        }
        log::error!(
            "Error: Argument '{}' does not match any installed extension or theme",
            args.input
        );
        return 1;
    }

    let records: Vec<crate::extension_record::ExtensionRecord> = super::ext_registry()
        .iterate(false)
        .into_iter()
        .filter(|record| record.is_manageable() && !record.update_url().is_empty())
        .collect();
    let mut updated_extensions: Vec<String> = Vec::new();
    let mut failed = false;
    for record in &records {
        match upgrade_extension(record, false) {
            Outcome::Updated => updated_extensions.push(record.id.clone()),
            Outcome::Failed => failed = true,
            Outcome::Current => {}
        }
    }
    if !updated_extensions.is_empty() {
        let args: Vec<Json> = updated_extensions
            .iter()
            .map(|id| Json::Str(id.clone()))
            .collect();
        crate::dbus::dbus_trigger_event("extensions:reload", &[Json::Array(args)]);
    }

    // Themes without a recorded source are not upgradeable, like extensions.
    let theme_ids: Vec<String> = crate::theme_installer::installed_ids()
        .into_iter()
        .filter(|repo_id| {
            !crate::theme_installer::load_state(repo_id)
                .get_str_or("url", "")
                .is_empty()
        })
        .collect();
    let mut updated_themes = 0;
    for repo_id in &theme_ids {
        match upgrade_theme(repo_id, false) {
            Outcome::Updated => updated_themes += 1,
            Outcome::Failed => failed = true,
            Outcome::Current => {}
        }
    }

    log::info!(
        "\n{} extensions and {} themes updated",
        updated_extensions.len(),
        updated_themes
    );
    if failed {
        1
    } else {
        0
    }
}
