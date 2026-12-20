//! `ulauncher install`, mirroring `ulauncher/cli/commands/install.py`.

use crate::cli::CliArguments;
use crate::install_errors::InstallError;
use crate::install_source::{categorize, InstallSource};
use crate::json::Json;

/// The kind already installed under `repo_id` when it clashes with the one being
/// installed.
fn conflicting_kind(installing: &str, repo_id: &str) -> Option<&'static str> {
    if installing == "theme" {
        return super::get_ext_record(repo_id).map(|_| "extension");
    }
    let installed = crate::theme_installer::installed_ids();
    installed
        .iter()
        .any(|theme_id| theme_id == repo_id)
        .then_some("theme")
}

pub fn run(args: &CliArguments) -> i32 {
    let url = super::normalize_install_arg(&args.input);
    let source = match InstallSource::new(&url) {
        Ok(source) => source,
        // The error is already logged by `InstallSource::new`.
        Err(_) => return 1,
    };

    let mut staging = crate::fs::StagingDir::new(super::pending_staging(), &source.repo_id);
    if let Err(error) = staging.prepare() {
        log::error!("Could not install {}: {error}", args.input);
        return 1;
    }

    let result = install_staged(&url, &source, &staging.path);
    match result {
        Ok(()) => {
            staging.commit();
            0
        }
        Err(()) => 1,
    }
}

fn install_staged(url: &str, source: &InstallSource, staging: &std::path::Path) -> Result<(), ()> {
    let download = {
        let source = source.clone();
        let staging = staging.to_path_buf();
        super::run_blocking(move |done, fail| {
            crate::install_source::download_in_background(source, staging, None, move |result| {
                match result {
                    Ok((hash, timestamp)) => done((hash, timestamp)),
                    Err(error) => fail(error),
                }
            });
        })
    };

    let (commit_hash, commit_timestamp) = match download {
        Ok(value) => value,
        Err(error) => {
            log_install_error(url, &error);
            return Err(());
        }
    };

    let kind = match categorize(staging) {
        Ok(kind) => kind,
        Err(error) => {
            log::error!("Could not install {url}: {error}");
            return Err(());
        }
    };
    if let Some(conflict) = conflicting_kind(kind, &source.repo_id) {
        let article = if conflict == "extension" { "an" } else { "a" };
        log::error!(
            "Could not install {url}: already installed as {article} {conflict} {}. Uninstall it first",
            source.repo_id
        );
        return Err(());
    }

    if kind == "theme" {
        // The staged tree is swapped into place, so the source URL travels in
        // the state rather than staying behind in the staging dir.
        return match crate::theme_installer::finalize_install(
            staging,
            &source.repo_id,
            &source.url,
            &commit_hash,
            commit_timestamp,
        ) {
            Ok(()) => {
                log::info!("Theme {} installed successfully", source.repo_id);
                Ok(())
            }
            Err(error) => {
                log::error!("Could not install {url}: {error}");
                Err(())
            }
        };
    }

    let install = {
        let source = source.clone();
        let staging = staging.to_path_buf();
        let commit_hash = commit_hash.clone();
        super::run_blocking(move |done, fail| {
            // The registry hands out a borrowed record; the caller only needs the
            // id, so clone it across the callback boundary.
            let on_success = Box::new(move |record: &crate::extension_record::ExtensionRecord| {
                done(record.clone())
            });
            super::ext_registry().install_from_staging(
                &source,
                &staging,
                &commit_hash,
                commit_timestamp,
                on_success,
                fail,
            );
        })
    };
    match install {
        Ok(record) => {
            // One EventBus argument: the list of extension ids to reload.
            crate::dbus::dbus_trigger_event(
                "extensions:reload",
                &[Json::Array(vec![Json::Str(record.id.clone())])],
            );
            Ok(())
        }
        Err(error) => {
            log_install_error(url, &error);
            Err(())
        }
    }
}

fn log_install_error(url: &str, error: &InstallError) {
    match error {
        InstallError::Network(_) => {
            log::error!("Network error: Could not install {url}");
        }
        _ => log::error!("Could not install {url}: {error}"),
    }
}
