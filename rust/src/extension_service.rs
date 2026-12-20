//! Extension service, mirroring
//! `ulauncher/modes/extensions/extension_service.py`.
//!
//! The app's `ExtensionRegistry`: it also owns the extension processes. The
//! lifecycle model has two parts:
//!
//! - Desired state is derived, not stored: an extension should run iff its
//!   record resolves and `record.is_enabled()` (which already folds in the
//!   preview overlay and the persisted error). `reconcile()` aligns the process
//!   with that whenever something relevant changed.
//! - Operations that need exclusive access to the process and directory
//!   (install, update, uninstall, restarts) run as jobs, serialized per
//!   extension id. While a job holds an id, `reconcile()` leaves it alone;
//!   releasing the job reconciles, which re-reads the record's state file and
//!   starts whatever it says should run by then.
//!
//! A job re-resolves its record when it starts rather than trusting the one
//! captured at enqueue time, through `get_installed` rather than `get`, so an id
//! being previewed resolves to the installed copy instead of the dev checkout.
//!
//! `check_update` is inherited unchanged from the registry: it only reads the
//! remote, so it does not need to hold the id and is not a job.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::rc::{Rc, Weak};

use crate::eventbus::EventBus;
use crate::extension_record::{ExitCause, ExtensionRecord};
use crate::extension_registry::{
    Done, ExtensionLifecycle, ExtensionRegistry, InstallSuccess, OnError, UpdateSuccess,
};
use crate::extension_runtime::{ExtensionRuntime, DEBUGPY_HOST, DEBUGPY_PORT};
use crate::json::Json;
use crate::paths;

/// Fires when the process has actually exited, which can be later than the call.
pub type StoppedCallback = Box<dyn FnOnce()>;

/// A job holds its extension's process and directory until it calls `release`.
/// Every completion path, success or error, must release.
pub type Job = Box<dyn FnOnce(Release)>;

/// The idempotent release handle a job is given.
#[derive(Clone)]
pub struct Release(Rc<dyn Fn()>);

impl Release {
    fn call(&self) {
        (self.0)();
    }
}

/// What the service reports back about the extensions it runs. Implemented by
/// `ExtensionMode`, which registers itself via `activate`.
pub trait ExtensionServiceListener {
    fn started(&self, ext_id: &str);
    fn errored(&self, ext_id: &str);
    fn invalidate_cache(&self);
    fn handle_message(&self, ext_id: &str, message: &Json);
}

/// Per-extension bookkeeping for the process and the serialized jobs.
///
/// Only the service touches it, always on the GLib main loop.
#[derive(Default)]
struct ProcessState {
    runtime: Option<Rc<ExtensionRuntime>>,
    /// The record the live runtime was spawned from.
    record: Option<ExtensionRecord>,
    /// `None`: no stop in flight; else callbacks to fire on exit.
    pending_stop: Option<Vec<StoppedCallback>>,
    jobs: VecDeque<Job>,
    job_active: bool,
    draining: bool,
}

/// The service's mutable state, reachable from the process callbacks.
///
/// It is held behind an `Rc` inside the service and handed to the runtime as a
/// strong reference only while a process is alive, so a runtime that outlives
/// the service cannot resurrect it.
struct ServiceInner {
    /// Weak because the registry owns this as its lifecycle.
    registry: RefCell<Weak<ExtensionRegistry>>,
    states: RefCell<HashMap<String, ProcessState>>,
    listener: RefCell<Option<Rc<dyn ExtensionServiceListener>>>,
    /// `cli.get_args().verbose`; previews are always verbose regardless.
    verbose: bool,
    preview_log: RefCell<Option<PreviewLog>>,
}

/// The file the CLI tails for the previewed extension's log.
///
/// Python attaches a `logging.FileHandler` to the extension's logger; here the
/// extension's wire records are mirrored to the file by the sink `log_wire`
/// installs while a preview runs.
struct PreviewLog {
    path: std::path::PathBuf,
}

impl ServiceInner {
    fn new(verbose: bool) -> Self {
        Self {
            registry: RefCell::new(Weak::new()),
            states: RefCell::new(HashMap::new()),
            listener: RefCell::new(None),
            verbose,
            preview_log: RefCell::new(None),
        }
    }

    fn registry(&self) -> Option<Rc<ExtensionRegistry>> {
        self.registry.borrow().upgrade()
    }

    /// Run `body` with the state entry for `ext_id`, creating it on first use
    /// (Python's `defaultdict`).
    fn with_state<R>(&self, ext_id: &str, body: impl FnOnce(&mut ProcessState) -> R) -> R {
        let mut states = self.states.borrow_mut();
        let state = states.entry(ext_id.to_string()).or_default();
        body(state)
    }

    fn has_state(&self, ext_id: &str) -> bool {
        self.states.borrow().contains_key(ext_id)
    }

    /// Read the state without creating it (`_ext_states.get`).
    fn state_of<R>(&self, ext_id: &str, body: impl FnOnce(&ProcessState) -> R) -> Option<R> {
        self.states.borrow().get(ext_id).map(body)
    }

    /// Align the process with the desired state: run iff the id resolves to a
    /// record and, after re-reading its state file, is enabled. A no-op while a
    /// job holds the id or a stop is in flight; both reconcile again when done.
    fn reconcile(self: &Rc<Self>, ext_id: &str) {
        let Some(registry) = self.registry() else {
            return;
        };
        let busy = self.with_state(ext_id, |state| {
            state.job_active || state.pending_stop.is_some()
        });
        if busy {
            return;
        }
        let record = registry.get(ext_id);
        if let Some(record) = &record {
            record.reload_state();
        }
        let running = self.with_state(ext_id, |state| state.runtime.is_some());
        match record {
            Some(record) if record.is_enabled() => {
                if !running {
                    self.start_extension(&record);
                }
            }
            _ => {
                if running {
                    self.stop(ext_id, None);
                }
            }
        }
    }

    fn enqueue_job(self: &Rc<Self>, ext_id: &str, job: Job) {
        self.with_state(ext_id, |state| state.jobs.push_back(job));
        self.run_next_job(ext_id);
    }

    /// Run this id's queued jobs until one is still in flight, then reconcile if
    /// it drained. Jobs that release synchronously loop here rather than
    /// recursing, so a long backlog does not nest a stack frame per job.
    fn run_next_job(self: &Rc<Self>, ext_id: &str) {
        if self.with_state(ext_id, |state| state.draining) {
            // The loop below owns the queue and picks up whatever is appended.
            return;
        }
        self.with_state(ext_id, |state| state.draining = true);
        loop {
            let next = self.with_state(ext_id, |state| {
                if state.job_active || state.jobs.is_empty() {
                    None
                } else {
                    state.jobs.pop_front()
                }
            });
            let Some(job) = next else {
                break;
            };
            self.start_job(ext_id, job);
        }
        self.with_state(ext_id, |state| state.draining = false);

        let idle = self.with_state(ext_id, |state| !state.job_active && state.jobs.is_empty());
        if idle {
            self.reconcile(ext_id);
        }
    }

    fn start_job(self: &Rc<Self>, ext_id: &str, job: Job) {
        self.with_state(ext_id, |state| state.job_active = true);
        let released = Rc::new(Cell::new(false));
        let release = {
            let inner = Rc::clone(self);
            let released = Rc::clone(&released);
            let ext_id = ext_id.to_string();
            Release(Rc::new(move || {
                if released.replace(true) {
                    return;
                }
                inner.with_state(&ext_id, |state| state.job_active = false);
                inner.run_next_job(&ext_id);
            }))
        };
        // A job that raises before wiring its callbacks never releases, wedging
        // this id's queue. Release on a synchronous failure so the remaining jobs
        // still drain.
        let outcome =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| job(release.clone())));
        if outcome.is_err() {
            log::error!("Extension job for '{ext_id}' failed");
            release.call();
        }
    }

    /// Queue a stop while holding the id; the reconcile on release starts
    /// whatever the record resolution says should run by then (installed
    /// version, preview, or nothing).
    fn enqueue_restart(self: &Rc<Self>, ext_id: &str) {
        let inner = Rc::clone(self);
        let id = ext_id.to_string();
        self.enqueue_job(
            ext_id,
            Box::new(move |release| {
                inner.stop(&id, Some(Box::new(move || release.call())));
            }),
        );
    }

    fn toggle_enabled(self: &Rc<Self>, record: &ExtensionRecord, enabled: bool) {
        let _ = record
            .state()
            .save_updates(&[("is_enabled", Json::Bool(enabled)), ("error", Json::Null)]);
        self.reconcile(&record.id);
    }

    /// Build the launch command and environment for `record` (`_build_launch_args`).
    fn build_launch_args(&self, record: &ExtensionRecord) -> (Vec<String>, Vec<(String, String)>) {
        let deps =
            crate::extension_dependencies::ExtensionDependencies::new(&record.id, &record.path);
        let extension_main = record.path.join("main.py").to_string_lossy().into_owned();
        let python = paths::python_executable();

        let cmd = if record.is_preview() && record.with_debugger() {
            vec![
                python,
                "-m".to_string(),
                "debugpy".to_string(),
                "--listen".to_string(),
                format!("{DEBUGPY_HOST}:{DEBUGPY_PORT}"),
                "--wait-for-client".to_string(),
                extension_main,
            ]
        } else {
            vec![python, extension_main]
        };

        // The v2 preferences format is flat, with the trigger keywords added back.
        let mut v2_prefs = indexmap::IndexMap::new();
        for (trigger_id, trigger) in record.triggers() {
            v2_prefs.insert(
                trigger_id,
                Json::Str(crate::extension_record::trigger_keyword(&trigger)),
            );
        }
        for (pref_id, pref) in record.preferences() {
            v2_prefs.insert(pref_id, crate::extension_record::preference_value(&pref));
        }

        let mut python_path = vec![paths::paths()
            .extension_python_path
            .to_string_lossy()
            .into_owned()];
        if let Some(dependencies) = deps.get_dependencies_path() {
            python_path.push(dependencies.to_string_lossy().into_owned());
        }

        let manifest = record.display_manifest();
        let verbose = self.verbose || record.is_preview();
        let env = vec![
            (
                "VERBOSE".to_string(),
                if verbose { "1" } else { "0" }.to_string(),
            ),
            ("PYTHONPATH".to_string(), python_path.join(":")),
            (
                "EXTENSION_PREFERENCES".to_string(),
                crate::json::dumps_compact(&Json::Object(v2_prefs)),
            ),
            // Also set by the runtime; repeated here so the env matches Python's.
            ("ULAUNCHER_EXTENSION_ID".to_string(), record.id.clone()),
            (
                "ULAUNCHER_INPUT_DEBOUNCE".to_string(),
                crate::data::py_str(&Json::Float(manifest.input_debounce())),
            ),
            // v2 extensions already get a compatibility-mode warning, so only
            // warn v3 ones.
            (
                "ULAUNCHER_API_DEPRECATION_WARNINGS".to_string(),
                if manifest.supports_current_api() {
                    "1".to_string()
                } else {
                    "0".to_string()
                },
            ),
        ];
        (cmd, env)
    }

    /// Starts the extension in a subprocess.
    fn start_extension(self: &Rc<Self>, record: &ExtensionRecord) {
        if self.with_state(&record.id, |state| state.runtime.is_some()) {
            return;
        }

        // Clearing the persisted error is what makes a previously failing
        // extension retryable at startup.
        if !record.is_preview() {
            let _ = record.state().save_updates(&[("error", Json::Null)]);
        }

        let busy = self.with_state(&record.id, |state| {
            state.job_active || state.pending_stop.is_some()
        });
        if busy {
            // A job or in-flight stop reconciles on release, which starts the
            // extension now that the error is cleared.
            return;
        }

        let manifest = match record.manifest() {
            Ok(manifest) => manifest,
            Err(error) => {
                self.exit_of_start_error(record, ExitCause::Invalid, &error.to_string());
                return;
            }
        };
        // `validate` raises `ManifestError` and `check_compatibility` raises
        // `CompatibilityError`, which map to different causes.
        if let Err(error) = manifest.validate() {
            self.exit_of_start_error(record, ExitCause::Invalid, &error.to_string());
            return;
        }
        if let Err(error) = manifest.check_compatibility(true) {
            self.exit_of_start_error(record, ExitCause::Incompatible, &error.to_string());
            return;
        }

        let (cmd, env) = self.build_launch_args(record);
        let env_refs: Vec<(&str, &str)> = env
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect();

        let id = record.id.clone();
        let record_for_exit = record.clone();
        let inner_for_exit = Rc::downgrade(self);
        let exit_handler = Box::new(move |cause: ExitCause, error_msg: &str| {
            if let Some(inner) = inner_for_exit.upgrade() {
                inner.handle_process_exit(&record_for_exit, cause, error_msg);
            }
        });
        let message_handler = {
            let inner = Rc::downgrade(self);
            let id = id.clone();
            Some(Box::new(move |message: Json| {
                if let Some(inner) = inner.upgrade() {
                    if let Some(listener) = inner.listener.borrow().as_ref() {
                        listener.handle_message(&id, &message);
                    }
                }
            }) as Box<dyn Fn(Json)>)
        };

        match ExtensionRuntime::new(&record.id, &cmd, &env_refs, exit_handler, message_handler) {
            Ok(runtime) => {
                self.with_state(&record.id, |state| {
                    state.runtime = Some(runtime);
                    state.record = Some(record.clone());
                });
                if let Some(listener) = self.listener.borrow().as_ref() {
                    listener.invalidate_cache();
                    listener.started(&record.id);
                }
            }
            Err(error) => {
                self.exit_of_start_error(record, ExitCause::FailedToStart, &error.to_string());
            }
        }
    }

    /// A failure before the process existed takes the same exit path as a crash,
    /// which is what Python does by calling its `exit_handler` directly: the
    /// persisted error, the dead-preview teardown and the queued stop callbacks
    /// all have to happen the same way.
    fn exit_of_start_error(
        self: &Rc<Self>,
        record: &ExtensionRecord,
        cause: ExitCause,
        error_msg: &str,
    ) {
        self.handle_process_exit(record, cause, error_msg);
    }

    fn handle_process_exit(
        self: &Rc<Self>,
        record: &ExtensionRecord,
        cause: ExitCause,
        error_msg: &str,
    ) {
        let errored = cause.is_error();

        if errored {
            log::error!(
                "Extension \"{}\" exited with an error: {} ({})",
                record.id,
                error_msg,
                cause
            );
            self.with_state(&record.id, |state| {
                state.runtime = None;
                state.record = None;
            });
            // A failing preview must not disable the installed extension by
            // persisting its error.
            if !record.is_preview() {
                persist_error(record, cause, error_msg);
            }

            // Tear down the dead preview before the drain below. The drain can
            // reconcile, and a reconcile that still saw the overlay would
            // respawn it.
            if self.is_active_preview(record) {
                self.stop_preview_inner();
            }
        }

        if let Some(listener) = self.listener.borrow().as_ref() {
            listener.invalidate_cache();
        }

        // Drain into a fresh list: a callback may start a new runtime for this id
        // or queue a new stop, neither of which belongs to this exit.
        let callbacks = self.with_state(&record.id, |state| state.pending_stop.take());
        if let Some(callbacks) = callbacks {
            for on_stopped in callbacks {
                on_stopped();
            }
        }

        if errored {
            if let Some(listener) = self.listener.borrow().as_ref() {
                listener.errored(&record.id);
            }
        }

        // Only reconcile after an intentional stop. On error the record has the
        // error persisted (reconcile would not start it) or is a preview, which
        // waits for an explicit relaunch rather than respawn in a crash loop.
        if !errored {
            self.reconcile(&record.id);
        }
    }

    /// Whether `record` is the preview the registry currently serves under its id.
    fn is_active_preview(&self, record: &ExtensionRecord) -> bool {
        self.registry()
            .and_then(|registry| registry.preview())
            .is_some_and(|preview| preview.id == record.id && preview.path == record.path)
    }

    fn stop(self: &Rc<Self>, ext_id: &str, on_stopped: Option<StoppedCallback>) {
        enum Action {
            Stop(Rc<ExtensionRuntime>),
            Pending,
            Idle(Option<StoppedCallback>),
        }

        let action = self.with_state(ext_id, |state| match state.runtime.take() {
            Some(runtime) => {
                state.record = None;
                state.pending_stop = Some(Vec::new());
                if let Some(callback) = on_stopped {
                    state.pending_stop.as_mut().unwrap().push(callback);
                }
                Action::Stop(runtime)
            }
            // A stop is already in flight, so report on the same exit.
            None => match state.pending_stop.as_mut() {
                Some(pending) => {
                    if let Some(callback) = on_stopped {
                        pending.push(callback);
                    }
                    Action::Pending
                }
                None => Action::Idle(on_stopped),
            },
        });

        match action {
            Action::Stop(runtime) => runtime.stop(),
            Action::Pending => {}
            // No runtime and no stop in flight: report immediately.
            Action::Idle(callback) => {
                if let Some(callback) = callback {
                    callback();
                }
            }
        }
    }

    /// Stop the extension process if it is running. Does not block: `on_stopped`
    /// fires once the process has actually exited, or immediately if it is not
    /// running.
    fn stop_for_record(
        self: &Rc<Self>,
        record: &ExtensionRecord,
        on_stopped: Option<StoppedCallback>,
    ) {
        let preview_mismatch = self
            .state_of(&record.id, |state| {
                state
                    .record
                    .as_ref()
                    .is_some_and(|current| current.is_preview() && !record.is_preview())
            })
            .unwrap_or(false);
        if preview_mismatch {
            // A previewed extension runs from its dev path, so it must survive an
            // install/update of the installed copy: it is not the process this
            // call means to stop, despite the shared id.
            if let Some(callback) = on_stopped {
                callback();
            }
            return;
        }
        self.stop(&record.id, on_stopped);
    }

    fn send_message(&self, record: &ExtensionRecord, message: &Json, request_id: Option<i64>) {
        let runtime = self
            .state_of(&record.id, |state| state.runtime.clone())
            .flatten();
        if let Some(runtime) = runtime {
            runtime.send_message(message, request_id);
        }
    }

    fn stop_preview_inner(self: &Rc<Self>) {
        let Some(registry) = self.registry() else {
            return;
        };
        let Some(preview) = registry.preview() else {
            // Happens if the preview is interrupted before it started.
            log::debug!("[preview] Ignoring stop_preview; no preview active");
            return;
        };
        let ext_id = preview.id.clone();
        log::info!("[preview] Stopping preview {ext_id}");
        registry.set_preview(None);
        self.detach_preview_log();
        // Restore the installed extension, or leave the id stopped if it was
        // never installed.
        self.enqueue_restart(&ext_id);
    }

    fn attach_preview_log(self: &Rc<Self>, ext_id: &str) {
        self.detach_preview_log();
        let path = paths::paths().preview_log_file.clone();
        // The CLI tails the file; create it so an idle tail has something to open.
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        // The wire layer mirrors the extension's records into this file while
        // the sink is attached.
        crate::log_wire::attach_preview_sink(ext_id, &path);
        *self.preview_log.borrow_mut() = Some(PreviewLog { path });
    }

    fn detach_preview_log(&self) {
        let Some(previous) = self.preview_log.borrow_mut().take() else {
            return;
        };
        crate::log_wire::detach_preview_sink();
        // Load-bearing: dropping the file is what tells the CLI that the preview
        // is over.
        let _ = std::fs::remove_file(&previous.path);
    }
}

fn persist_error(record: &ExtensionRecord, cause: ExitCause, error_msg: &str) {
    let error = Json::Object(
        [
            ("type".to_string(), Json::Str(cause.as_str().to_string())),
            ("message".to_string(), Json::Str(error_msg.to_string())),
        ]
        .into_iter()
        .collect(),
    );
    let _ = record.state().save_updates(&[("error", error)]);
}

impl ExtensionLifecycle for ServiceInner {
    fn stop_extension(
        self: Rc<Self>,
        record: &ExtensionRecord,
        on_stopped: Option<Box<dyn FnOnce()>>,
    ) {
        self.stop_for_record(record, on_stopped);
    }
}

/// The app's extension registry plus the running processes.
///
/// Constructed together with its registry: the registry needs the service as its
/// lifecycle, and the service needs the registry for lookups.
pub struct ExtensionService {
    inner: Rc<ServiceInner>,
    registry: Rc<ExtensionRegistry>,
}

impl ExtensionService {
    pub fn new(verbose: bool) -> Self {
        let inner = Rc::new(ServiceInner::new(verbose));
        let registry = Rc::new(ExtensionRegistry::new(Some(
            Rc::clone(&inner) as Rc<dyn ExtensionLifecycle>
        )));
        *inner.registry.borrow_mut() = Rc::downgrade(&registry);
        Self { inner, registry }
    }

    /// A service whose registry only looks inside `root`, used by tests.
    pub fn in_dir(root: impl AsRef<Path>, verbose: bool) -> Self {
        let inner = Rc::new(ServiceInner::new(verbose));
        let registry = Rc::new(ExtensionRegistry::in_dir_with(
            root,
            Some(Rc::clone(&inner) as Rc<dyn ExtensionLifecycle>),
        ));
        *inner.registry.borrow_mut() = Rc::downgrade(&registry);
        Self { inner, registry }
    }

    pub fn registry(&self) -> &Rc<ExtensionRegistry> {
        &self.registry
    }

    /// Set the listener that lifecycle events report to, and start the enabled
    /// extensions. Called by `ExtensionMode` when the app loads its modes.
    ///
    /// The start is deferred one idle turn so a caller constructing the mode can
    /// finish first; `start` lets tests run the same pass synchronously.
    pub fn activate(self: &Rc<Self>, listener: Rc<dyn ExtensionServiceListener>) {
        self.set_listener(listener);
        let inner = Rc::clone(&self.inner);
        crate::scheduling::run_when_idle(move || start_extensions(&inner));
    }

    /// Wire the listener without scheduling the initial start, so a caller with
    /// no main loop can run it with `start_extensions` itself.
    pub fn set_listener(&self, listener: Rc<dyn ExtensionServiceListener>) {
        *self.inner.listener.borrow_mut() = Some(listener);
    }

    /// `_start_extensions` (`activate`'s deferred half).
    pub fn start_extensions(&self) {
        start_extensions(&self.inner);
    }

    pub fn is_running(&self, record: &ExtensionRecord) -> bool {
        self.inner
            .state_of(&record.id, |state| state.runtime.is_some())
            .unwrap_or(false)
    }

    pub fn toggle_enabled(self: &Rc<Self>, record: &ExtensionRecord, enabled: bool) {
        self.inner.toggle_enabled(record, enabled);
    }

    pub fn install(
        self: &Rc<Self>,
        url: &str,
        on_success: InstallSuccess,
        on_error: OnError,
        commit_hash: Option<&str>,
    ) {
        let source = match crate::install_source::resolve_source(url) {
            Ok(source) => source,
            Err(error) => {
                on_error(error);
                return;
            }
        };
        let ext_id = source.repo_id.clone();
        let registry = Rc::clone(&self.registry);
        let url = url.to_string();
        let commit_hash = commit_hash.map(str::to_string);
        let on_success = Rc::new(RefCell::new(Some(on_success)));
        let on_error = Rc::new(RefCell::new(Some(on_error)));

        self.inner.enqueue_job(
            &ext_id,
            Box::new(move |release| {
                let success_release = release.clone();
                let error_release = release.clone();
                let success = Rc::clone(&on_success);
                let errors = Rc::clone(&on_error);
                registry.install(
                    &url,
                    Box::new(move |record| {
                        if let Some(callback) = success.borrow_mut().take() {
                            callback(record);
                        }
                        success_release.call();
                    }),
                    Box::new(move |error| {
                        if let Some(callback) = errors.borrow_mut().take() {
                            callback(error);
                        }
                        error_release.call();
                    }),
                    commit_hash.as_deref(),
                );
            }),
        );
    }

    pub fn uninstall(self: &Rc<Self>, record: &ExtensionRecord, on_done: Done, on_error: OnError) {
        let registry = Rc::clone(&self.registry);
        let id = record.id.clone();
        let job_id = id.clone();
        self.inner.enqueue_job(
            &id,
            Box::new(move |release| {
                let Some(current) = registry.get_installed(&job_id) else {
                    on_error(not_installed(&job_id));
                    release.call();
                    return;
                };
                let done_release = release.clone();
                let error_release = release.clone();
                let on_done = Rc::new(RefCell::new(Some(on_done)));
                let on_error = Rc::new(RefCell::new(Some(on_error)));
                registry.uninstall(
                    &current,
                    Box::new(move || {
                        if let Some(callback) = on_done.borrow_mut().take() {
                            callback();
                        }
                        done_release.call();
                    }),
                    Box::new(move |error| {
                        if let Some(callback) = on_error.borrow_mut().take() {
                            callback(error);
                        }
                        error_release.call();
                    }),
                );
            }),
        );
    }

    pub fn update(
        self: &Rc<Self>,
        record: &ExtensionRecord,
        on_success: UpdateSuccess,
        on_error: OnError,
    ) {
        let registry = Rc::clone(&self.registry);
        let id = record.id.clone();
        let job_id = id.clone();
        self.inner.enqueue_job(
            &id,
            Box::new(move |release| {
                let Some(current) = registry.get_installed(&job_id) else {
                    on_error(not_installed(&job_id));
                    release.call();
                    return;
                };
                let success_release = release.clone();
                let error_release = release.clone();
                let on_success = Rc::new(RefCell::new(Some(on_success)));
                let on_error = Rc::new(RefCell::new(Some(on_error)));
                registry.update(
                    &current,
                    Box::new(move |updated| {
                        if let Some(callback) = on_success.borrow_mut().take() {
                            callback(updated);
                        }
                        success_release.call();
                    }),
                    Box::new(move |error| {
                        if let Some(callback) = on_error.borrow_mut().take() {
                            callback(error);
                        }
                        error_release.call();
                    }),
                );
            }),
        );
    }

    pub fn send_message(&self, record: &ExtensionRecord, message: &Json, request_id: Option<i64>) {
        self.inner.send_message(record, message, request_id);
    }

    /// Persist user preferences and notify the running extension about the
    /// values that changed.
    pub fn save_user_preferences(&self, record: &ExtensionRecord, data: &Json) {
        let old_preferences: HashMap<String, Json> = record
            .preferences()
            .into_iter()
            .map(|(id, pref)| (id, crate::extension_record::preference_value(&pref)))
            .collect();
        record.persist_preferences(data.clone());
        let Some(preferences) = data.get("preferences").and_then(Json::as_object) else {
            return;
        };
        for (pref_id, new_value) in preferences {
            // Only notify about values changing for preferences declared in the
            // manifest.
            let Some(old_value) = old_preferences.get(pref_id) else {
                continue;
            };
            if old_value == new_value {
                continue;
            }
            let event = Json::Object(
                [
                    (
                        "type".to_string(),
                        Json::Str("event:update_preferences".to_string()),
                    ),
                    (
                        "args".to_string(),
                        Json::Array(vec![
                            Json::Str(pref_id.clone()),
                            new_value.clone(),
                            old_value.clone(),
                        ]),
                    ),
                ]
                .into_iter()
                .collect(),
            );
            self.inner.send_message(record, &event, None);
        }
    }

    /// `events:reload`: restart the named extensions.
    pub fn reload(self: &Rc<Self>, extension_ids: &[String]) {
        if extension_ids.is_empty() {
            log::warn!(
                "Reload message received without any extension IDs. No extensions will be restarted."
            );
            return;
        }
        log::info!("Reloading extension(s): {}", extension_ids.join(", "));
        for ext_id in extension_ids {
            // An id with neither a record nor process state has nothing to
            // converge to, and the state map is lazy, so queueing would only
            // leave an empty entry behind.
            if self.registry.get(ext_id).is_some() || self.inner.has_state(ext_id) {
                self.inner.enqueue_restart(ext_id);
            }
        }
    }

    /// Run an extension from a dev path WITHOUT installing it.
    ///
    /// While the preview is active, the record with this id launches from the
    /// dev path; its dependencies are installed by the CLI before this is called.
    pub fn preview_ext(self: &Rc<Self>, ext_id: &str, path: &Path, with_debugger: bool) {
        log::info!(
            "[preview] Previewing ext_id={ext_id} path={} debugger={with_debugger}",
            path.display()
        );
        let previous = self.registry.preview();
        self.registry.set_preview(Some(self.registry.preview_record(
            ext_id,
            path,
            with_debugger,
        )));
        // Attaching drops any previous handler, so the newest preview owns the log.
        self.inner.attach_preview_log(ext_id);
        if let Some(previous) = previous {
            if previous.id != ext_id {
                // A superseded preview of another extension: converge that id
                // back to its installed state.
                self.inner.enqueue_restart(&previous.id);
            }
        }
        self.inner.enqueue_restart(ext_id);
    }

    /// Stop the active preview and restore the installed extension.
    pub fn stop_preview(self: &Rc<Self>) {
        self.inner.stop_preview_inner();
    }

    /// Also called on app shutdown, so a CLI tailing the log is not left waiting
    /// for an end that can no longer come.
    pub fn detach_preview_log(&self) {
        self.inner.detach_preview_log();
    }
}

thread_local! {
    /// `extension_service.ext_service`: one service per thread.
    ///
    /// The service owns main-thread objects (`Rc` runtimes, `gio::Subprocess`
    /// sockets), while the D-Bus-triggered event listeners that reach it must be
    /// `Send + Sync`. Resolving the singleton from a thread-local keeps both: the
    /// listeners are thread-agnostic, and the service is only ever touched on the
    /// thread that emits, which for the app is the main loop.
    static SERVICE: std::cell::OnceCell<Rc<ExtensionService>> = const { std::cell::OnceCell::new() };
}

/// The app's shared extension service, constructed on first use.
pub fn ext_service() -> Rc<ExtensionService> {
    let service = SERVICE.with(|cell| {
        Rc::clone(
            cell.get_or_init(|| Rc::new(ExtensionService::new(crate::init_helpers::verbose()))),
        )
    });
    register_events();
    service
}

/// Wire the events the CLI and D-Bus send to this process, mirroring the
/// `@events.on` methods on `ExtensionService`. Idempotent.
pub fn register_events() {
    static REGISTERED: std::sync::Once = std::sync::Once::new();
    REGISTERED.call_once(|| {
        let bus = EventBus::new();
        // `events:reload`; the D-Bus payload is one argument: the list of ids.
        bus.on("extensions:reload", |payload| {
            let ids: Vec<String> = payload
                .first()
                .and_then(Json::as_array)
                .map(|items| items.iter().map(|item| crate::data::py_str(item)).collect())
                .unwrap_or_default();
            ext_service().reload(&ids);
        });
        bus.on("extensions:preview_ext", |payload| {
            let mut args = payload.iter();
            let ext_id = args.next().map(crate::data::py_str).unwrap_or_default();
            let path = args.next().map(crate::data::py_str).unwrap_or_default();
            let with_debugger = args.next().is_some_and(crate::data::py_truthy);
            ext_service().preview_ext(&ext_id, Path::new(&path), with_debugger);
        });
        bus.on("extensions:stop_preview", |_payload| {
            ext_service().stop_preview();
        });
    });
}

fn not_installed(id: &str) -> crate::install_errors::InstallError {
    crate::install_errors::InstallError::Install(format!("Extension {id} is no longer installed"))
}

/// Start explicitly rather than reconcile, so extensions that errored last
/// session get retried (`start_extension` clears the persisted error).
fn start_extensions(inner: &Rc<ServiceInner>) {
    let Some(registry) = inner.registry() else {
        return;
    };
    for record in registry.iterate(false) {
        if record.state().get_bool_or("is_enabled", true) {
            inner.start_extension(&record);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "ulauncher-rs-service-{}-{name}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_extension(root: &Path, ext_id: &str) {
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
    }

    #[test]
    fn jobs_run_in_order_and_release_idempotently() {
        let root = temp_dir("jobs");
        let service = Rc::new(ExtensionService::in_dir(&root, false));
        let order = Rc::new(RefCell::new(Vec::new()));
        for index in 0..3 {
            let order = Rc::clone(&order);
            service.inner.enqueue_job(
                // Unknown ids still have state; the queue is independent of records.
                "test.ext",
                Box::new(move |release| {
                    order.borrow_mut().push(index);
                    // A double release must not run the queue twice.
                    release.call();
                    release.call();
                }),
            );
        }
        assert_eq!(*order.borrow(), vec![0, 1, 2]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_failing_job_releases_its_id() {
        let root = temp_dir("failing-job");
        let service = Rc::new(ExtensionService::in_dir(&root, false));
        let ran = Rc::new(Cell::new(false));
        let ran_clone = Rc::clone(&ran);
        // Wrapped outside `enqueue_job`'s own barrier, so the panic is caught
        // there and the queued job behind it still runs.
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            service.inner.enqueue_job(
                "test.ext",
                Box::new(move |_release| {
                    ran_clone.set(true);
                    panic!("boom");
                }),
            );
        }));
        assert!(outcome.is_ok(), "the barrier belongs to the service");
        assert!(ran.get());
        let next = Rc::new(Cell::new(false));
        let next_clone = Rc::clone(&next);
        service.inner.enqueue_job(
            "test.ext",
            Box::new(move |release| {
                next_clone.set(true);
                release.call();
            }),
        );
        assert!(next.get(), "the queue drained after the failed job");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Push a private main context as the thread default for the duration of `body`.
    ///
    /// Starting an extension spawns a real process and attaches async sources,
    /// which only works on the thread owning the thread-default context. A
    /// private context keeps the sources off the contexts the other tests use,
    /// and nothing iterates it here, so no exit callback fires mid-test.
    fn with_context<R>(body: impl FnOnce() -> R) -> R {
        use glib::translate::ToGlibPtr;

        let context = glib::MainContext::new();
        unsafe { glib::ffi::g_main_context_push_thread_default(context.to_glib_none().0) };
        let result = body();
        unsafe { glib::ffi::g_main_context_pop_thread_default(context.to_glib_none().0) };
        result
    }

    #[test]
    fn enabling_persists_the_state_and_clears_the_error() {
        let root = temp_dir("enable");
        write_extension(&root.join("extensions"), "test.ext");
        let service = Rc::new(ExtensionService::in_dir(&root, false));
        let record = service.registry.get("test.ext").unwrap();
        assert!(record.is_enabled());

        // A persisted error makes the record not enabled even with the flag set,
        // which is what a crash from the previous session leaves behind.
        let _ = record.state().save_updates(&[(
            "error",
            crate::json::parse_py(r#"{"type": "Exited", "message": "boom"}"#).unwrap(),
        )]);
        let state = service.registry.get("test.ext").unwrap();
        assert!(state.has_error());
        assert!(!state.is_enabled());

        with_context(|| {
            // Re-enabling clears both the flag and the error. The start attempt
            // spawns the extension, but its exit is never observed here because
            // the private context is not iterated.
            service.toggle_enabled(&state, false);
            assert!(!service.registry.get("test.ext").unwrap().is_enabled());
            service.toggle_enabled(&state, true);
            let enabled = service.registry.get("test.ext").unwrap();
            assert!(!enabled.has_error());
            assert!(enabled.is_enabled());
        });
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_manifest_error_is_persisted_like_a_crash() {
        let root = temp_dir("manifest-error");
        let path = root.join("extensions").join("broken.ext");
        std::fs::create_dir_all(&path).unwrap();
        // Missing the required `authors` field, so validation fails before any
        // process is spawned.
        std::fs::write(
            path.join("manifest.json"),
            r#"{"api_version": "3", "name": "Broken", "icon": "i",
                "triggers": {"t": {"name": "T", "default_keyword": "k"}}}"#,
        )
        .unwrap();
        std::fs::write(path.join("main.py"), "").unwrap();

        let service = Rc::new(ExtensionService::in_dir(&root, false));
        let record = service.registry.get("broken.ext").unwrap();
        assert!(record.is_enabled());
        service.inner.start_extension(&record);

        let after = service.registry.get("broken.ext").unwrap();
        let error = after.get_error().expect("the start error was persisted");
        assert_eq!(error.get_str_or("type", ""), "Invalid");
        assert!(!after.is_enabled());
        // Nothing spawned, so nothing is running and no stop is pending.
        assert!(!service.is_running(&after));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_unreadable_state_does_not_create_a_state_entry() {
        let root = temp_dir("no-state-entry");
        write_extension(&root.join("extensions"), "test.ext");
        let service = Rc::new(ExtensionService::in_dir(&root, false));
        let record = service.registry.get("test.ext").unwrap();
        // Python's `is_running` uses `_ext_states.get`, so probing must not grow
        // the map and leave an entry `reload` would then act on.
        assert!(!service.is_running(&record));
        assert!(!service.inner.has_state("test.ext"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn install_rejects_a_bad_url_before_queueing() {
        let root = temp_dir("bad-url");
        let service = Rc::new(ExtensionService::in_dir(&root, false));
        let errors = Rc::new(RefCell::new(Vec::new()));
        let errors_clone = Rc::clone(&errors);
        service.install(
            "not a url at all",
            Box::new(|_record| panic!("must not install")),
            Box::new(move |error| errors_clone.borrow_mut().push(error.to_string())),
            None,
        );
        assert_eq!(errors.borrow().len(), 1);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn uninstalling_an_unknown_id_reports_an_error() {
        let root = temp_dir("unknown");
        let service = Rc::new(ExtensionService::in_dir(&root, false));
        write_extension(&root.join("extensions"), "test.ext");
        let record = service.registry.get("test.ext").unwrap();
        std::fs::remove_dir_all(&record.path).unwrap();
        let errors = Rc::new(RefCell::new(Vec::new()));
        let errors_clone = Rc::clone(&errors);
        service.uninstall(
            &record,
            Box::new(|| panic!("must not succeed")),
            Box::new(move |error| errors_clone.borrow_mut().push(error.to_string())),
        );
        assert_eq!(errors.borrow().len(), 1);
        assert!(errors.borrow()[0].contains("no longer installed"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn reload_ignores_unknown_ids() {
        let root = temp_dir("reload");
        let service = Rc::new(ExtensionService::in_dir(&root, false));
        service.reload(&["never.seen".to_string()]);
        // Queueing would have left an empty state entry behind.
        assert!(!service.inner.has_state("never.seen"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_reload_event_carries_the_extension_ids() {
        crate::eventbus::EventBus::new().clear();
        let root = temp_dir("reload-event");
        write_extension(&root.join("extensions"), "test.ext");
        // The event listeners resolve the process-wide singleton, so this only
        // checks the payload shape they accept.
        let payload = vec![Json::Array(vec![Json::Str("test.ext".to_string())])];
        let ids: Vec<String> = payload
            .first()
            .and_then(Json::as_array)
            .map(|items| items.iter().map(|item| crate::data::py_str(item)).collect())
            .unwrap_or_default();
        assert_eq!(ids, vec!["test.ext".to_string()]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_preview_overlays_the_installed_record() {
        let root = temp_dir("preview-overlay");
        write_extension(&root.join("extensions"), "test.ext");
        let dev = root.join("dev-checkout");
        std::fs::create_dir_all(&dev).unwrap();

        // Only the registry is touched: `preview_ext` also restarts the process,
        // which needs a main loop, and that is covered separately below.
        let registry = crate::extension_registry::ExtensionRegistry::in_dir(&root);
        let installed = registry.get("test.ext").unwrap();
        assert!(!installed.is_preview());
        assert_eq!(registry.iterate(false).len(), 1);

        let preview = registry.preview_record("test.ext", &dev, true);
        registry.set_preview(Some(preview.clone()));
        assert_eq!(registry.get("test.ext").unwrap().path, dev);
        assert!(registry.get("test.ext").unwrap().is_preview());
        // The overlay replaces the installed record in place rather than adding a
        // second entry for the same id.
        assert_eq!(registry.iterate(false).len(), 1);
        // Operations that touch the installed files still resolve to them.
        assert_eq!(
            registry.get_installed("test.ext").unwrap().path,
            installed.path
        );

        registry.set_preview(None);
        assert!(!registry.get("test.ext").unwrap().is_preview());
        assert!(registry.preview().is_none());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_failing_preview_does_not_disable_the_installed_extension() {
        let root = temp_dir("preview-error");
        write_extension(&root.join("extensions"), "test.ext");
        // A dev checkout with an invalid manifest: the preview fails startup
        // without ever spawning a process.
        let dev = root.join("dev-checkout");
        std::fs::create_dir_all(&dev).unwrap();
        std::fs::write(
            dev.join("manifest.json"),
            r#"{"api_version": "3", "name": "Dev"}"#,
        )
        .unwrap();
        std::fs::write(dev.join("main.py"), "").unwrap();

        let service = Rc::new(ExtensionService::in_dir(&root, false));
        // Disabling the installed copy keeps the reconcile after the failed
        // preview from trying to start it.
        let installed = service.registry.get("test.ext").unwrap();
        let _ = installed
            .state()
            .save_updates(&[("is_enabled", Json::Bool(false))]);

        service.preview_ext("test.ext", &dev, false);

        // The failure tore the preview down instead of leaving it to crash-loop,
        // and the installed record still has no error of its own.
        assert!(service.registry.preview().is_none());
        let after = service.registry.get("test.ext").unwrap();
        assert!(!after.is_preview());
        assert!(!after.has_error());
        assert!(!service.is_running(&after));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn stopping_without_a_preview_is_a_no_op() {
        let root = temp_dir("no-preview");
        let service = Rc::new(ExtensionService::in_dir(&root, false));
        // No preview to remove: this must not queue work for an absent id.
        service.stop_preview();
        assert!(!service.inner.has_state(""));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn preference_changes_are_persisted_and_notified() {
        let root = temp_dir("preferences");
        let path = root.join("extensions").join("test.ext");
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(
            path.join("manifest.json"),
            r#"{"api_version": "3", "authors": "T", "name": "Test", "icon": "i",
                "triggers": {"t": {"name": "T", "default_keyword": "k"}},
                "preferences": {"greeting": {"type": "input", "name": "Greeting", "default_value": "hi"}}}"#,
        )
        .unwrap();
        std::fs::write(path.join("main.py"), "").unwrap();

        let service = Rc::new(ExtensionService::in_dir(&root, false));
        let record = service.registry.get("test.ext").unwrap();
        let data = Json::Object(
            [(
                "preferences".to_string(),
                Json::Object(
                    [("greeting".to_string(), Json::Str("hello".to_string()))]
                        .into_iter()
                        .collect(),
                ),
            )]
            .into_iter()
            .collect(),
        );
        service.save_user_preferences(&record, &data);
        let reloaded = service.registry.get("test.ext").unwrap();
        let preferences = reloaded.preferences();
        let greeting = preferences.get("greeting").unwrap();
        assert_eq!(
            crate::extension_record::preference_value(greeting),
            Json::Str("hello".to_string())
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}
