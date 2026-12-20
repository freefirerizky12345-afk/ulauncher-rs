//! Extension registry, mirroring
//! `ulauncher/modes/extensions/extension_registry.py`.
//!
//! Install operations stay callback-based like the Python original. The network
//! and disk work runs on a worker thread while the callbacks stay on the
//! caller's thread-default main context, so a UI main loop never blocks.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use crate::extension_manifest::ExtensionManifest;
use crate::extension_record::ExtensionRecord;
use crate::install_errors::InstallError;
use crate::install_source::{categorize, InstallSource};
use crate::paths;

/// The running-process hook disk operations need before touching an
/// extension's directory. The plain registry no-ops; the service implements it.
///
/// Restarting is not part of the protocol: the service reconciles the process
/// after the job wrapping the operation completes.
/// The receiver is `Rc<Self>` because stopping is asynchronous: the completion
/// callback needs the shared handle to reconcile the process afterwards.
pub trait ExtensionLifecycle {
    fn stop_extension(
        self: Rc<Self>,
        record: &ExtensionRecord,
        on_stopped: Option<Box<dyn FnOnce()>>,
    );
}

/// `_NoLifecycle`: everything stops immediately.
pub struct NoLifecycle;

impl ExtensionLifecycle for NoLifecycle {
    fn stop_extension(
        self: Rc<Self>,
        _record: &ExtensionRecord,
        on_stopped: Option<Box<dyn FnOnce()>>,
    ) {
        if let Some(on_stopped) = on_stopped {
            on_stopped();
        }
    }
}

pub type InstallSuccess = Box<dyn FnOnce(&ExtensionRecord)>;
pub type UpdateSuccess = Box<dyn FnOnce(bool)>;
pub type CheckUpdateSuccess = Box<dyn FnOnce(bool, &str)>;
pub type Done = Box<dyn FnOnce()>;
pub type OnError = Box<dyn FnOnce(InstallError)>;

/// Shares one error callback between the branches of an operation, so only the
/// first failure is reported (`take()` makes a second call a no-op).
struct ErrorSlot(RefCell<Option<OnError>>);

impl ErrorSlot {
    fn new(on_error: OnError) -> Rc<Self> {
        Rc::new(Self(RefCell::new(Some(on_error))))
    }

    fn take(self: &Rc<Self>) -> Box<dyn FnOnce(InstallError)> {
        let slot = Rc::clone(self);
        Box::new(move |error| {
            if let Some(callback) = slot.0.borrow_mut().take() {
                callback(error);
            }
        })
    }
}

/// `ExtensionRegistry`.
///
/// Instantiated once per runtime. The CLI creates a plain instance; the app uses
/// `ExtensionService`, which also owns the running extension processes.
pub struct ExtensionRegistry {
    lifecycle: Rc<dyn ExtensionLifecycle>,
    /// Previews only exist in the app process; `ExtensionService` sets this.
    /// Behind a `RefCell` because the service shares one `Rc` registry and
    /// cannot get a mutable reference through it.
    preview: RefCell<Option<ExtensionRecord>>,
    /// `paths.USER_EXTENSIONS`, injectable so tests stay inside their temp dir.
    user_extensions: PathBuf,
    /// `paths.EXTENSIONS_STAGING`, injectable for the same reason.
    extensions_staging: PathBuf,
    /// `paths.ALL_EXTENSIONS_DIRS`, injectable for the same reason.
    all_extensions_dirs: Vec<PathBuf>,
    /// Directories the records resolve against, injectable for the same reason.
    dirs: crate::extension_record::RecordDirs,
}

impl ExtensionRegistry {
    pub fn new(lifecycle: Option<Rc<dyn ExtensionLifecycle>>) -> Self {
        let all = paths::paths();
        Self {
            lifecycle: lifecycle.unwrap_or_else(|| Rc::new(NoLifecycle)),
            preview: RefCell::new(None),
            user_extensions: all.user_extensions.clone(),
            extensions_staging: all.extensions_staging.clone(),
            all_extensions_dirs: all.all_extensions_dirs.clone(),
            dirs: crate::extension_record::RecordDirs::default(),
        }
    }

    /// A registry that only looks inside `root`, used by tests.
    pub fn in_dir(root: impl AsRef<Path>) -> Self {
        Self::in_dir_with(root, None)
    }

    /// `in_dir`, with the lifecycle the service needs to stop processes.
    pub fn in_dir_with(
        root: impl AsRef<Path>,
        lifecycle: Option<Rc<dyn ExtensionLifecycle>>,
    ) -> Self {
        let root = root.as_ref();
        let mut registry = Self::new(lifecycle);
        registry.user_extensions = root.join("extensions");
        registry.extensions_staging = root.join("staging");
        registry.all_extensions_dirs = vec![root.join("extensions"), root.join("system")];
        registry.dirs = crate::extension_record::RecordDirs::rooted_at(root);
        // `ensure_runtime_dirs` creates this at startup, and the swap renames
        // into it, so a missing parent would fail the install.
        let _ = std::fs::create_dir_all(&registry.user_extensions);
        registry
    }

    /// `ExtensionRecord(ext_id, path)` against this registry's directories.
    fn record(&self, ext_id: &str, path: impl AsRef<Path>) -> ExtensionRecord {
        ExtensionRecord::with_dirs(ext_id, path, self.dirs.clone(), false, false)
    }

    /// `PreviewExtensionRecord(ext_id, path, with_debugger)` against the same dirs.
    pub fn preview_record(
        &self,
        ext_id: &str,
        path: impl AsRef<Path>,
        with_debugger: bool,
    ) -> ExtensionRecord {
        ExtensionRecord::preview_with_dirs(ext_id, path, self.dirs.clone(), with_debugger)
    }

    pub fn user_extensions(&self) -> &Path {
        &self.user_extensions
    }

    /// The active preview overlay, if any.
    pub fn preview(&self) -> Option<ExtensionRecord> {
        self.preview.borrow().clone()
    }

    /// Replace the preview overlay.
    pub fn set_preview(&self, preview: Option<ExtensionRecord>) {
        *self.preview.borrow_mut() = preview;
    }

    /// `get(ext_id)`: the preview overlay wins when it has the same id.
    pub fn get(&self, ext_id: &str) -> Option<ExtensionRecord> {
        if let Some(preview) = self.preview() {
            if preview.id == ext_id {
                return Some(preview);
            }
        }
        self.get_installed(ext_id)
    }

    /// `get_installed(ext_id)`: the on-disk record, ignoring any active preview.
    ///
    /// Operations that touch the installed files (update, uninstall) must use
    /// this: the preview's path points at a dev checkout, not the directory
    /// those operations are allowed to touch.
    pub fn get_installed(&self, ext_id: &str) -> Option<ExtensionRecord> {
        let path = crate::extension_finder::locate_iter_in(ext_id, &self.all_extensions_dirs)
            .into_iter()
            .next()?;
        Some(self.record(ext_id, path))
    }

    /// `iterate(sort)`: installed records, optionally ordered preview, enabled,
    /// errored, disabled. Ties keep the finder's order, like Python's stable
    /// `sorted`.
    pub fn iterate(&self, sort: bool) -> Vec<ExtensionRecord> {
        let mut records: Vec<ExtensionRecord> =
            crate::extension_finder::iterate(&self.all_extensions_dirs, false)
                .into_iter()
                .map(|(ext_id, path)| self.record(&ext_id, path))
                .collect();

        // The preview replaces the installed record with the same id, keeping
        // its position.
        if let Some(preview) = self.preview() {
            match records.iter_mut().find(|record| record.id == preview.id) {
                Some(existing) => *existing = preview.clone(),
                None => records.push(preview),
            }
        }

        if sort {
            // A stable sort on the rank keeps the finder order within a rank.
            records.sort_by_key(RecordRank::of);
        }
        records
    }

    /// `install(url, ...)`, without blocking.
    pub fn install(
        self: &Rc<Self>,
        url: &str,
        on_success: InstallSuccess,
        on_error: OnError,
        commit_hash: Option<&str>,
    ) {
        log::info!("Installing extension: {url}");
        let source = match crate::install_source::resolve_source(url) {
            Ok(source) => source,
            Err(error) => {
                on_error(error);
                return;
            }
        };
        let target_dir = self.user_extensions.join(&source.repo_id);
        if target_dir.exists() {
            log::info!(
                "Extension with URL \"{}\" is already installed. Updating",
                source.url
            );
        }
        // `done` logs and reports through the record, so the caller gets the
        // same id/path the install finalized.
        self.install_from_source(
            self.record(&source.repo_id, target_dir),
            source,
            commit_hash.map(str::to_string),
            Box::new(move |record| {
                log::info!("Extension {} installed successfully", record.id);
                on_success(record);
            }),
            on_error,
        );
    }

    /// `uninstall(record, ...)`.
    pub fn uninstall(self: &Rc<Self>, record: &ExtensionRecord, on_done: Done, on_error: OnError) {
        let registry = Rc::clone(self);
        let manageable = record.is_manageable();
        let record = record.clone();
        let record_for_stop = record.clone();
        let remove_files: Box<dyn FnOnce()> = Box::new(move || {
            let removed = record.remove();
            if removed {
                // A still-locatable extension after removal is a non-manageable
                // copy (e.g. distro-packaged). Disable it rather than let it
                // silently take over the removed extension's id.
                if let Some(fallback) = registry.get_installed(&record.id) {
                    let _ = fallback
                        .state()
                        .set("is_enabled", crate::json::Json::Bool(false));
                    fallback.state().save();
                    log::info!(
                        "Non-manageable extension with the same id exists in '{}'. It was kept disabled.",
                        fallback.path.display()
                    );
                }
            } else if manageable {
                // Manageable but not removed means the filesystem refused.
                on_error(InstallError::Install(format!(
                    "Could not remove extension {}",
                    record.id
                )));
                return;
            }
            on_done();
        });

        if manageable {
            Rc::clone(&self.lifecycle).stop_extension(&record_for_stop, Some(remove_files));
        } else {
            remove_files();
        }
    }

    /// `update(record, ...)`: check for a newer compatible commit, then install
    /// it. Reports `true` only when something was actually updated.
    pub fn update(
        self: &Rc<Self>,
        record: &ExtensionRecord,
        on_success: UpdateSuccess,
        on_error: OnError,
    ) {
        log::debug!("Checking for updates to {}", record.id);
        let registry = Rc::clone(self);
        let record = record.clone();
        let errors = ErrorSlot::new(on_error);
        let check_errors = Rc::clone(&errors);
        let update_errors = Rc::clone(&errors);
        // `on_success` is shared by both terminal branches, so only the first
        // call wins.
        let on_success = Rc::new(RefCell::new(Some(on_success)));

        let record_for_check = record.clone();
        self.check_update(
            &record_for_check,
            Box::new(move |has_update, commit_hash| {
                let commit_hash = commit_hash.to_string();
                if !has_update {
                    log::info!(
                        "Extension \"{}\" is already on the latest version",
                        record.id
                    );
                    if let Some(callback) = on_success.borrow_mut().take() {
                        callback(false);
                    }
                    return;
                }
                log::info!(
                    "Updating extension \"{}\" from commit {} to {}",
                    record.id,
                    truncate_hash(&record.state().get_str_or("commit_hash", "")),
                    truncate_hash(&commit_hash)
                );

                let update_url = record.update_url();
                if update_url != record.state().get_str_or("url", "") {
                    log::info!(
                        "Extension {} is updated from {update_url}, which its manifest declares",
                        record.id
                    );
                }
                let source = match crate::install_source::resolve_source(&update_url) {
                    Ok(source) => source,
                    Err(error) => {
                        check_errors.take()(error);
                        return;
                    }
                };
                let success_errors = Rc::clone(&update_errors);
                let id = record.id.clone();
                let fail_id = record.id.clone();
                registry.install_from_source(
                    record,
                    source,
                    Some(commit_hash),
                    Box::new(move |_| {
                        log::info!("Successfully updated extension: {id}");
                        if let Some(callback) = on_success.borrow_mut().take() {
                            callback(true);
                        }
                    }),
                    Box::new(move |error| {
                        log::error!("Could not update extension '{fail_id}': {error}");
                        success_errors.take()(error);
                    }),
                );
            }),
            errors.take(),
        );
    }

    /// `check_update(record, ...)`: whether a newer compatible commit exists.
    pub fn check_update(
        &self,
        record: &ExtensionRecord,
        on_success: CheckUpdateSuccess,
        on_error: OnError,
    ) {
        let source = match crate::install_source::resolve_source(&record.update_url()) {
            Ok(source) => source,
            Err(error) => {
                on_error(error);
                return;
            }
        };
        let current = record.state().get_str_or("commit_hash", "");
        crate::scheduling::run_on_worker(
            move || source.get_compatible_hash(),
            move |result| match result {
                Ok(commit_hash) => on_success(current != commit_hash, &commit_hash),
                Err(error) => on_error(error),
            },
        );
    }

    /// `install_from_staging`: finish an install whose repo is already staged.
    ///
    /// The CLI downloads once so it can categorize before routing; this runs the
    /// extension half (deps, stop, swap, state) without downloading again.
    pub fn install_from_staging(
        self: &Rc<Self>,
        source: &InstallSource,
        staging_dir: &Path,
        commit_hash: &str,
        commit_timestamp: f64,
        on_success: InstallSuccess,
        on_error: OnError,
    ) {
        let target_dir = self.user_extensions.join(&source.repo_id);
        if target_dir.exists() {
            log::info!(
                "Extension with URL \"{}\" is already installed. Updating",
                source.url
            );
        }
        let record = self.record(&source.repo_id, target_dir);
        self.finalize_staged(
            record,
            source,
            staging_dir,
            commit_hash,
            commit_timestamp,
            Box::new(move |record| {
                log::info!("Extension {} installed successfully", record.id);
                on_success(record);
            }),
            on_error,
        );
    }

    /// `_finalize_staged`: deps, stop, swap and state for the staged tree.
    ///
    /// Rejects themes and incompatible trees before anything is swapped in.
    pub fn finalize_staged(
        self: &Rc<Self>,
        record: ExtensionRecord,
        source: &InstallSource,
        staging_dir: &Path,
        commit_hash: &str,
        commit_timestamp: f64,
        on_done: InstallSuccess,
        on_error: OnError,
    ) {
        let kind = match categorize(staging_dir) {
            Ok(kind) => kind,
            Err(error) => {
                on_error(InstallError::Install(error));
                return;
            }
        };
        if kind == "theme" {
            on_error(InstallError::Install(format!(
                "{} is a theme, not an extension",
                source.url
            )));
            return;
        }

        // The staging path is reused, so force a fresh manifest load.
        let manifest = match ExtensionManifest::load(&staging_dir, true) {
            Ok(manifest) => manifest,
            Err(error) => {
                on_error(InstallError::Install(error.to_string()));
                return;
            }
        };
        if let Err(error) = manifest.check_compatibility(true) {
            on_error(InstallError::Install(error.to_string()));
            return;
        }

        let registry = Rc::clone(self);
        let errors = ErrorSlot::new(on_error);
        let dependency_errors = Rc::clone(&errors);
        let swap_record = record.clone();
        let record_for_stop = record.clone();
        let staging_for_swap = staging_dir.to_path_buf();
        let commit_hash = commit_hash.to_string();
        let source_url = source.url.clone();
        let browser_url = source.browser_url.clone().unwrap_or_default();

        // `on_success("")` fires synchronously when there is nothing to install,
        // so the callback chain must not assume a later main-loop iteration.
        crate::extension_dependencies::ExtensionDependencies::new(&record.id, staging_dir).install(
            Box::new(move |_stdout| {
                let swap_and_finish = move || {
                    if !crate::fs::swap_dir(&staging_for_swap, &swap_record.path) {
                        errors.take()(InstallError::Install(format!(
                            "Failed to swap the staged extension into {}",
                            swap_record.path.display()
                        )));
                        return;
                    }
                    // Saved together to avoid half-updated state on source change.
                    swap_record.save_installed_state(
                        &commit_hash,
                        commit_timestamp,
                        &[
                            ("url", crate::json::Json::Str(source_url)),
                            ("browser_url", crate::json::Json::Str(browser_url)),
                        ],
                    );
                    on_done(&swap_record);
                };
                Rc::clone(&registry.lifecycle)
                    .stop_extension(&record_for_stop, Some(Box::new(swap_and_finish)));
            }),
            Box::new(move |error| {
                dependency_errors.take()(InstallError::Install(error.to_string()));
            }),
        );
    }

    /// `_install_from_source`: install atomically (download, stop, swap).
    ///
    /// Restarting is the caller's concern: in the app, the service reconciles
    /// once the job wrapping this operation releases.
    fn install_from_source(
        self: &Rc<Self>,
        record: ExtensionRecord,
        source: InstallSource,
        commit_hash: Option<String>,
        on_done: InstallSuccess,
        on_error: OnError,
    ) {
        // Fixed path per extension so failed installs don't accumulate.
        let mut staging = crate::fs::StagingDir::new(&self.extensions_staging, &record.id);
        let staging_dir = match staging.prepare() {
            Ok(path) => path,
            Err(error) => {
                on_error(InstallError::Install(error.to_string()));
                return;
            }
        };

        let registry = Rc::clone(self);
        let errors = ErrorSlot::new(on_error);
        let download_errors = Rc::clone(&errors);
        // Staging is per-install state the registry no longer holds; keep its
        // path to clean up on every terminal branch.
        let staging_for_download = staging_dir.clone();
        let record_for_finalize = record.clone();
        let source_for_finalize = source.clone();
        crate::install_source::download_in_background(
            source,
            staging_dir,
            commit_hash,
            move |result| match result {
                Ok((downloaded_hash, commit_timestamp)) => {
                    let finalize_errors = Rc::clone(&errors);
                    let staging_for_finalize = staging_for_download.clone();
                    let cleanup_done = staging_for_finalize.clone();
                    let cleanup_error = staging_for_finalize.clone();
                    registry.finalize_staged(
                        record_for_finalize,
                        &source_for_finalize,
                        &staging_for_finalize,
                        &downloaded_hash,
                        commit_timestamp,
                        Box::new(move |record| {
                            crate::fs::rmtree_ignore_errors(&cleanup_done);
                            on_done(record);
                        }),
                        Box::new(move |error| {
                            crate::fs::rmtree_ignore_errors(&cleanup_error);
                            finalize_errors.take()(error);
                        }),
                    );
                }
                Err(error) => {
                    crate::fs::rmtree_ignore_errors(&staging_for_download);
                    download_errors.take()(error);
                }
            },
        );
    }
}

/// The rank `iterate(sort=True)` groups records by.
struct RecordRank;

impl RecordRank {
    fn of(record: &ExtensionRecord) -> u8 {
        if record.is_preview() {
            0
        } else if record.has_error() {
            2
        } else if !record.is_enabled() {
            3
        } else {
            1
        }
    }
}

fn truncate_hash(hash: &str) -> String {
    hash.chars().take(8).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "ulauncher-rs-registry-{}-{name}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_extension(root: &Path, ext_id: &str) -> PathBuf {
        let path = root.join(ext_id);
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(
            path.join("manifest.json"),
            format!(
                r#"{{"api_version": "3", "authors": "T", "name": "{ext_id}", "icon": "i", "triggers": {{"t": {{"name": "T", "default_keyword": "k"}}}}}}"#
            ),
        )
        .unwrap();
        std::fs::write(path.join("main.py"), "").unwrap();
        path
    }

    #[test]
    fn iterate_ranks_preview_enabled_errored_disabled() {
        let root = temp_dir("iterate");
        let system = root.join("system");
        std::fs::create_dir_all(&system).unwrap();
        // System extensions are not manageable, so `remove` never touches them.
        for ext_id in ["enabled", "errored", "disabled"] {
            write_extension(&system, ext_id);
        }

        let preview_path = root.join("dev-checkout");
        write_extension(&root, "preview");
        std::fs::rename(root.join("preview"), &preview_path).unwrap();

        let registry = ExtensionRegistry::in_dir(&root);
        registry.set_preview(Some(registry.preview_record(
            "preview",
            &preview_path,
            false,
        )));
        // The error is stored in the record's state file, which lives in the
        // user's state dir; set it on the record instance instead so the test
        // does not touch the real one.
        set_state_error(&registry, "errored");

        let order: Vec<String> = registry
            .iterate(true)
            .into_iter()
            .map(|record| record.id)
            .collect();
        assert_eq!(order, vec!["preview", "enabled", "errored", "disabled"]);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Marks `ext_id` as errored/disabled through the cached state instance.
    ///
    /// The state file is global (`paths.EXTENSIONS_STATE`), so the test mutates
    /// the cached record instead of writing files the user owns.
    fn set_state_error(registry: &ExtensionRegistry, ext_id: &str) {
        let record = registry.get_installed(ext_id).unwrap();
        let _ = record.state().set(
            "error",
            crate::json::Json::Object(
                [
                    (
                        "type".to_string(),
                        crate::json::Json::Str("Exited".to_string()),
                    ),
                    ("message".to_string(), crate::json::Json::Null),
                ]
                .into_iter()
                .collect(),
            ),
        );
        let disabled = registry.get_installed("disabled").unwrap();
        let _ = disabled
            .state()
            .set("is_enabled", crate::json::Json::Bool(false));
    }

    #[test]
    fn rejects_a_theme_tree_without_swapping() {
        let root = temp_dir("theme");
        let staged = root.join("staged-theme");
        std::fs::create_dir_all(&staged).unwrap();
        std::fs::write(
            staged.join("manifest.json"),
            r#"{"name": "x", "css_file": "theme.css"}"#,
        )
        .unwrap();
        std::fs::write(staged.join("theme.css"), ".app {}").unwrap();

        let registry = Rc::new(ExtensionRegistry::in_dir(&root));
        let installed = Rc::new(RefCell::new(Vec::new()));
        let errors = Rc::new(RefCell::new(Vec::new()));
        let source = InstallSource::new("https://example.com/user/repo").unwrap();
        let installed_clone = Rc::clone(&installed);
        let errors_clone = Rc::clone(&errors);
        registry.install_from_staging(
            &source,
            &staged,
            "abc",
            1_700_000_000.0,
            Box::new(move |record| installed_clone.borrow_mut().push(record.id.clone())),
            Box::new(move |error| errors_clone.borrow_mut().push(error.to_string())),
        );
        assert!(installed.borrow().is_empty());
        assert_eq!(errors.borrow().len(), 1);
        assert!(errors.borrow()[0].contains("is a theme, not an extension"));
        assert!(std::fs::read_dir(root.join("extensions"))
            .unwrap()
            .next()
            .is_none());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn rejects_an_incompatible_extension_before_swapping() {
        let root = temp_dir("incompatible");
        let staged = root.join("staged");
        std::fs::create_dir_all(&staged).unwrap();
        std::fs::write(
            staged.join("manifest.json"),
            r#"{"name": "x", "api_version": "4"}"#,
        )
        .unwrap();

        let registry = Rc::new(ExtensionRegistry::in_dir(&root));
        let errors = Rc::new(RefCell::new(Vec::new()));
        let errors_clone = Rc::clone(&errors);
        let source = InstallSource::new("https://example.com/user/repo").unwrap();
        registry.install_from_staging(
            &source,
            &staged,
            "abc",
            1_700_000_000.0,
            Box::new(|_| panic!("should not install")),
            Box::new(move |error| errors_clone.borrow_mut().push(error.to_string())),
        );
        assert_eq!(errors.borrow().len(), 1);
        assert!(errors.borrow()[0].contains("does not support Ulauncher API"));
        assert!(std::fs::read_dir(root.join("extensions"))
            .unwrap()
            .next()
            .is_none());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn installs_a_valid_staged_extension() {
        let root = temp_dir("valid");
        let staged = root.join("staged");
        std::fs::create_dir_all(&staged).unwrap();
        std::fs::write(
            staged.join("manifest.json"),
            r#"{"api_version": "3", "authors": "T", "name": "Staged", "icon": "i", "triggers": {"t": {"name": "T"}}}"#,
        )
        .unwrap();
        std::fs::write(staged.join("main.py"), "").unwrap();

        let registry = Rc::new(ExtensionRegistry::in_dir(&root));
        let installed = Rc::new(RefCell::new(Vec::new()));
        let installed_clone = Rc::clone(&installed);
        let source = InstallSource::new("https://example.com/user/repo").unwrap();
        registry.install_from_staging(
            &source,
            &staged,
            "deadbeefcafe",
            1_700_000_000.0,
            Box::new(move |record| installed_clone.borrow_mut().push(record.id.clone())),
            Box::new(|error| panic!("unexpected error: {error}")),
        );
        assert_eq!(installed.borrow().len(), 1);
        let target = root.join("extensions").join(&source.repo_id);
        assert!(target.join("main.py").is_file());
        // The staged tree was moved, not copied.
        assert!(!staged.exists());

        let record = registry.record(&source.repo_id, &target);
        assert_eq!(record.state().get_str_or("url", ""), source.url);
        assert_eq!(record.state().get_str_or("commit_hash", ""), "deadbeefcafe");
        assert!(record.state().get_str_or("commit_time", "").contains('T'));
        // A fresh install clears any prior error.
        assert_eq!(record.state().get("error"), Some(crate::json::Json::Null));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn uninstalling_a_manageable_extension_removes_its_files() {
        let root = temp_dir("uninstall");
        let user = root.join("extensions");
        std::fs::create_dir_all(&user).unwrap();
        let path = write_extension(&user, "com.example.remove");

        let registry = Rc::new(ExtensionRegistry::in_dir(&root));
        let record = registry.record("com.example.remove", &path);
        assert!(record.is_manageable());
        let done = Rc::new(RefCell::new(false));
        let done_clone = Rc::clone(&done);
        registry.uninstall(
            &record,
            Box::new(move || *done_clone.borrow_mut() = true),
            Box::new(|error| panic!("unexpected error: {error}")),
        );
        assert!(*done.borrow());
        assert!(!path.exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn uninstalling_leaves_a_shadowing_copy_disabled() {
        let root = temp_dir("shadowing");
        let registry = Rc::new(ExtensionRegistry::in_dir(&root));
        // Same id in both the user dir and the system dir. The user copy is the
        // manageable one; removing it must not let the system copy take over
        // its keyword silently.
        let user_path = write_extension(&root.join("extensions"), "com.example.copy");
        let system = root.join("system");
        std::fs::create_dir_all(&system).unwrap();
        let system_path = write_extension(&system, "com.example.copy");

        let record = registry.record("com.example.copy", &user_path);
        assert!(record.is_manageable());
        let done = Rc::new(RefCell::new(false));
        let done_clone = Rc::clone(&done);
        registry.uninstall(
            &record,
            Box::new(move || *done_clone.borrow_mut() = true),
            Box::new(|error| panic!("unexpected error: {error}")),
        );
        assert!(*done.borrow());
        assert!(!user_path.exists());
        // The system copy stays, but disabled.
        assert!(system_path.exists());
        let fallback = registry.get_installed("com.example.copy").unwrap();
        assert_eq!(fallback.path, system_path);
        assert!(!fallback.is_enabled());
        let _ = std::fs::remove_dir_all(&root);
    }
}
