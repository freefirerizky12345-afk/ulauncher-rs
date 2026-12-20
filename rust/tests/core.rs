//! Core dispatch tests, mirroring `ulauncher/core.py`.
//!
//! The modes are fakes and the timer scheduler is manual, so every branch of the
//! core - keyword claiming, mode routing, the result buffer, placeholder timing,
//! activation dispatch and effect validation - is observable without GTK.
//!
//! Everything runs in an isolated XDG environment: the core writes the query
//! history and reads the settings, and both are process-wide caches keyed by path.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use ulauncher_rs::core::{ResultsCallback, UlauncherCore};
use ulauncher_rs::eventbus::EventBus;
use ulauncher_rs::internals::{
    ActionDef, Actions, Effect, ModeId, Query, RenderResults, Result, ResultsUpdate, TimerHandle,
    TimerScheduler,
};
use ulauncher_rs::json::Json;
use ulauncher_rs::mode::{EffectCallback, Mode, ModeError, Trigger};
use ulauncher_rs::settings::Settings;
use ulauncher_rs::state;

// --- environment -------------------------------------------------------------

fn install_environment() -> PathBuf {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    ROOT.get_or_init(|| {
        let root = std::env::temp_dir().join(format!("ulauncher-rs-core-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for sub in ["config", "data", "state", "cache"] {
            std::fs::create_dir_all(root.join(sub).join("ulauncher")).unwrap();
        }
        std::env::set_var("XDG_CONFIG_HOME", root.join("config"));
        std::env::set_var("XDG_DATA_HOME", root.join("data"));
        std::env::set_var("XDG_STATE_HOME", root.join("state"));
        std::env::set_var("XDG_CACHE_HOME", root.join("cache"));
        root
    })
    .clone()
}

/// Serialize the tests: the event bus and the config caches are process-wide.
fn setup() -> MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    install_environment();
    let guard = LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    EventBus::new().clear();
    Settings::load()
        .set("max_recent_apps", Json::Int(0))
        .unwrap();
    // Picks are recorded per query, so a leftover entry would preselect results
    // in whichever test happens to run next.
    state::load_query_history().clear();
    guard
}

// --- manual timer scheduler --------------------------------------------------

#[derive(Default)]
struct ManualScheduler {
    entries: Mutex<Vec<ManualEntry>>,
}

struct ManualEntry {
    cancelled: Arc<AtomicBool>,
    func: Option<Box<dyn FnOnce() + Send + 'static>>,
}

struct ManualHandle {
    cancelled: Arc<AtomicBool>,
}

impl TimerHandle for ManualHandle {
    fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }
}

impl TimerScheduler for ManualScheduler {
    fn timer(
        &self,
        _delay_sec: f64,
        func: Box<dyn FnOnce() + Send + 'static>,
    ) -> Box<dyn TimerHandle> {
        let cancelled = Arc::new(AtomicBool::new(false));
        self.entries.lock().unwrap().push(ManualEntry {
            cancelled: Arc::clone(&cancelled),
            func: Some(func),
        });
        Box::new(ManualHandle { cancelled })
    }
}

impl ManualScheduler {
    /// Fire every pending timer that was not cancelled, oldest first.
    fn fire(&self) -> usize {
        let pending: Vec<ManualEntry> = std::mem::take(&mut *self.entries.lock().unwrap());
        let mut fired = 0;
        for mut entry in pending {
            if entry.cancelled.load(Ordering::SeqCst) {
                continue;
            }
            if let Some(func) = entry.func.take() {
                func();
                fired += 1;
            }
        }
        fired
    }

    fn pending(&self) -> usize {
        self.entries.lock().unwrap().len()
    }
}

// --- recorder ----------------------------------------------------------------

#[derive(Default)]
struct Recorder {
    updates: Mutex<Vec<ResultsUpdate>>,
    events: Mutex<Vec<Effect>>,
}

impl Recorder {
    fn callback(self: &Arc<Self>) -> ResultsCallback {
        let recorder = Arc::clone(self);
        Arc::new(move |update| recorder.updates.lock().unwrap().push(update.clone()))
    }

    fn record_events(self: &Arc<Self>) {
        let recorder = Arc::clone(self);
        EventBus::new().on("app:set_query", move |payload| {
            let query = payload[0].as_str().unwrap_or_default().to_string();
            recorder
                .events
                .lock()
                .unwrap()
                .push(Effect::SetQuery(query));
        });

        let recorder = Arc::clone(self);
        EventBus::new().on("app:copy_and_close", move |payload| {
            let text = payload[0].as_str().unwrap_or_default().to_string();
            recorder
                .events
                .lock()
                .unwrap()
                .push(Effect::LegacyCopy(text));
        });

        let recorder = Arc::clone(self);
        EventBus::new().on("app:close_launcher", move |_payload| {
            recorder.events.lock().unwrap().push(Effect::CloseWindow);
        });
    }

    fn updates(&self) -> Vec<ResultsUpdate> {
        self.updates.lock().unwrap().clone()
    }

    fn names(&self) -> Vec<Vec<String>> {
        self.updates()
            .iter()
            .map(|update| {
                update
                    .results
                    .iter()
                    .map(|result| result.name.clone())
                    .collect()
            })
            .collect()
    }

    fn events(&self) -> Vec<Effect> {
        self.events.lock().unwrap().clone()
    }
}

// --- fake mode ---------------------------------------------------------------

#[derive(Clone)]
enum QueryBehavior {
    /// One final batch.
    Render(Vec<Result>),
    /// A sequence of batches, each `(results, append, final)`.
    Batches(Vec<RenderResults>),
    /// Never answers, so the placeholder timer decides.
    Silent,
    /// Reports an error, like a raising Python handler.
    Fail(String),
    /// Panics, like an exception the core's barrier has to stop.
    Panic,
    /// Keeps the callback for the test to fire later.
    Deferred,
}

#[derive(Clone)]
struct TriggerSpec {
    result: Result,
    score: Option<f64>,
    class_name: &'static str,
}

#[derive(Clone, Debug, PartialEq)]
struct Activation {
    action_id: String,
    result_name: String,
    query: String,
}

struct FakeMode {
    name: &'static str,
    is_app: bool,
    triggers: Mutex<Vec<TriggerSpec>>,
    trigger_changes: AtomicBool,
    matches: Mutex<Option<Box<dyn Fn(&str) -> bool + Send + Sync>>>,
    behavior: Mutex<QueryBehavior>,
    stored_callback: Mutex<Option<EffectCallback>>,
    placeholder_icon: Mutex<Option<String>>,
    home_results: Mutex<Vec<Result>>,
    home_limits: Mutex<Vec<i64>>,
    fallback: Mutex<Vec<Result>>,
    backspace: Mutex<Option<Query>>,
    activations: Mutex<Vec<Activation>>,
    activation_effect: Mutex<Option<Effect>>,
    queries: Mutex<Vec<Query>>,
}

impl FakeMode {
    fn new(name: &'static str) -> Arc<Self> {
        Arc::new(Self {
            name,
            is_app: false,
            triggers: Mutex::new(Vec::new()),
            trigger_changes: AtomicBool::new(false),
            matches: Mutex::new(None),
            behavior: Mutex::new(QueryBehavior::Render(Vec::new())),
            stored_callback: Mutex::new(None),
            placeholder_icon: Mutex::new(None),
            home_results: Mutex::new(Vec::new()),
            home_limits: Mutex::new(Vec::new()),
            fallback: Mutex::new(Vec::new()),
            backspace: Mutex::new(None),
            activations: Mutex::new(Vec::new()),
            activation_effect: Mutex::new(None),
            queries: Mutex::new(Vec::new()),
        })
    }

    fn app() -> Arc<Self> {
        let mode = Self::new("AppMode");
        // `is_app` is immutable in the struct literal above, so rebuild it.
        let mut inner = Arc::try_unwrap(mode).unwrap_or_else(|_| unreachable!());
        inner.is_app = true;
        Arc::new(inner)
    }

    fn with_trigger(self: &Arc<Self>, result: Result) -> Arc<Self> {
        self.triggers.lock().unwrap().push(TriggerSpec {
            result,
            score: None,
            class_name: "Result",
        });
        Arc::clone(self)
    }

    fn with_scored_trigger(self: &Arc<Self>, result: Result, score: f64) -> Arc<Self> {
        self.triggers.lock().unwrap().push(TriggerSpec {
            result,
            score: Some(score),
            class_name: "Result",
        });
        Arc::clone(self)
    }

    fn matching(
        self: &Arc<Self>,
        predicate: impl Fn(&str) -> bool + Send + Sync + 'static,
    ) -> Arc<Self> {
        *self.matches.lock().unwrap() = Some(Box::new(predicate));
        Arc::clone(self)
    }

    fn behaving(self: &Arc<Self>, behavior: QueryBehavior) -> Arc<Self> {
        *self.behavior.lock().unwrap() = behavior;
        Arc::clone(self)
    }

    fn activations(&self) -> Vec<Activation> {
        self.activations.lock().unwrap().clone()
    }

    fn queries(&self) -> Vec<Query> {
        self.queries.lock().unwrap().clone()
    }

    fn home_limits(&self) -> Vec<i64> {
        self.home_limits.lock().unwrap().clone()
    }

    fn take_stored_callback(&self) -> EffectCallback {
        self.stored_callback
            .lock()
            .unwrap()
            .take()
            .expect("the mode should have stored a callback")
    }
}

struct FakeTrigger {
    result: Result,
    score: Option<f64>,
    class_name: &'static str,
}

impl Trigger for FakeTrigger {
    fn result(&self) -> &Result {
        &self.result
    }

    fn search_score(&self, query_str: &str) -> f64 {
        match self.score {
            // `Result.search_score` returns 0 for results that are not searchable.
            Some(score) if self.result.searchable => score,
            Some(_) => 0.0,
            None => self.result.search_score(query_str),
        }
    }

    fn class_name(&self) -> &'static str {
        self.class_name
    }
}

impl Mode for FakeMode {
    fn name(&self) -> &'static str {
        self.name
    }

    fn is_app_mode(&self) -> bool {
        self.is_app
    }

    fn matches_query_str(&self, query_str: &str) -> bool {
        let guard = self.matches.lock().unwrap();
        guard.as_ref().is_some_and(|predicate| predicate(query_str))
    }

    fn handle_backspace(&self, _query_str: &str) -> Option<Query> {
        self.backspace.lock().unwrap().clone()
    }

    fn handle_query(
        &self,
        query: &Query,
        callback: &EffectCallback,
    ) -> std::result::Result<(), ModeError> {
        self.queries.lock().unwrap().push(query.clone());
        match self.behavior.lock().unwrap().clone() {
            QueryBehavior::Render(results) => {
                callback(Effect::RenderResults(RenderResults::new(results)));
                Ok(())
            }
            QueryBehavior::Batches(batches) => {
                for batch in batches {
                    callback(Effect::RenderResults(batch));
                }
                Ok(())
            }
            QueryBehavior::Silent => Ok(()),
            QueryBehavior::Fail(message) => Err(message),
            QueryBehavior::Panic => panic!("mode failure"),
            QueryBehavior::Deferred => {
                *self.stored_callback.lock().unwrap() = Some(Arc::clone(callback));
                Ok(())
            }
        }
    }

    fn get_placeholder_icon(&self) -> Option<String> {
        self.placeholder_icon.lock().unwrap().clone()
    }

    fn get_triggers(&self) -> Vec<Box<dyn Trigger>> {
        self.triggers
            .lock()
            .unwrap()
            .iter()
            .map(|spec| {
                Box::new(FakeTrigger {
                    result: spec.result.clone(),
                    score: spec.score,
                    class_name: spec.class_name,
                }) as Box<dyn Trigger>
            })
            .collect()
    }

    fn has_trigger_changes(&self) -> bool {
        self.trigger_changes.load(Ordering::SeqCst)
    }

    fn get_home_results(&self, limit: i64) -> Vec<Result> {
        self.home_limits.lock().unwrap().push(limit);
        let results = self.home_results.lock().unwrap();
        // `results[:limit]`
        let end = if limit >= 0 {
            (limit as usize).min(results.len())
        } else {
            results.len().saturating_sub(limit.unsigned_abs() as usize)
        };
        results[..end].to_vec()
    }

    fn get_fallback_results(&self, _query_str: &str) -> Vec<Result> {
        self.fallback.lock().unwrap().clone()
    }

    fn activate_result(
        &self,
        action_id: &str,
        result: &Result,
        query: &Query,
        callback: &EffectCallback,
    ) {
        self.activations.lock().unwrap().push(Activation {
            action_id: action_id.to_string(),
            result_name: result.name.clone(),
            query: query.to_string(),
        });
        let effect = self.activation_effect.lock().unwrap().clone();
        if let Some(effect) = effect {
            callback(effect);
        }
    }
}

// --- helpers -----------------------------------------------------------------

fn result(name: &str) -> Result {
    Result {
        name: name.to_string(),
        ..Result::default()
    }
}

fn searchable(name: &str) -> Result {
    Result {
        name: name.to_string(),
        searchable: true,
        ..Result::default()
    }
}

fn keyword_trigger(keyword: &str, name: &str) -> Result {
    Result::keyword_trigger(Result {
        name: name.to_string(),
        keyword: keyword.to_string(),
        ..Result::default()
    })
}

fn with_action(mut result: Result, action_id: &str) -> Result {
    let mut actions = Actions::new();
    actions.insert(action_id.to_string(), ActionDef::new("Run"));
    result.actions = actions;
    result
}

fn core(modes: Vec<Arc<FakeMode>>, scheduler: &Arc<ManualScheduler>) -> UlauncherCore {
    let modes: Vec<Arc<dyn Mode>> = modes
        .into_iter()
        .map(|mode| mode as Arc<dyn Mode>)
        .collect();
    UlauncherCore::new(modes, Arc::clone(scheduler) as Arc<dyn TimerScheduler>)
}

// --- tests -------------------------------------------------------------------

#[test]
fn empty_query_renders_home_results_from_the_app_mode() {
    let _guard = setup();
    let app = FakeMode::app();
    *app.home_results.lock().unwrap() = vec![result("Recent 1"), result("Recent 2")];

    let scheduler = Arc::new(ManualScheduler::default());
    let core = core(vec![Arc::clone(&app)], &scheduler);
    let recorder = Arc::new(Recorder::default());
    recorder.record_events();

    // No home results while the setting is off, but the view is still updated.
    core.set_query("", recorder.callback());
    assert_eq!(recorder.updates().len(), 1);
    assert!(recorder.updates()[0].results.is_empty());
    assert!(app.home_limits().is_empty());

    Settings::load()
        .set("max_recent_apps", Json::Int(2))
        .unwrap();
    core.set_query("", recorder.callback());
    Settings::load()
        .set("max_recent_apps", Json::Int(0))
        .unwrap();

    let updates = recorder.updates();
    assert_eq!(updates.len(), 2);
    assert_eq!(app.home_limits(), vec![2]);
    assert_eq!(updates[1].results.len(), 2);
    assert_eq!(updates[1].results[0].name, "Recent 1");
    // Home results are tagged with the mode that produced them.
    assert_eq!(updates[1].results[0].mode_id, Some(ModeId(0)));
    assert_eq!(updates[1].query.to_string(), "");
    assert!(!updates[1].append);
}

#[test]
fn a_claimed_keyword_routes_the_query_to_its_mode() {
    let _guard = setup();
    let shortcuts = FakeMode::new("ShortcutMode")
        .with_trigger(keyword_trigger("g", "Google"))
        .behaving(QueryBehavior::Render(vec![result("Google result")]));
    let other = FakeMode::new("OtherMode").behaving(QueryBehavior::Render(vec![result("Other")]));

    let scheduler = Arc::new(ManualScheduler::default());
    let core = core(vec![Arc::clone(&shortcuts), Arc::clone(&other)], &scheduler);
    let recorder = Arc::new(Recorder::default());

    core.load_triggers(true);
    core.set_query("g rust", recorder.callback());

    assert_eq!(
        shortcuts.queries(),
        vec![Query::from_strs(Some("g"), Some("rust"))]
    );
    assert!(other.queries().is_empty());
    assert_eq!(recorder.names(), vec![vec!["Google result".to_string()]]);
}

#[test]
fn a_keyword_without_an_argument_is_not_a_keyword_query() {
    let _guard = setup();
    let shortcuts = FakeMode::new("ShortcutMode")
        .with_trigger(keyword_trigger("g", "Google"))
        .behaving(QueryBehavior::Render(vec![result("Google result")]));

    let scheduler = Arc::new(ManualScheduler::default());
    let core = core(vec![Arc::clone(&shortcuts)], &scheduler);
    let recorder = Arc::new(Recorder::default());

    core.load_triggers(true);
    core.set_query("g", recorder.callback());

    // No mode claimed it, so it falls through to the trigger search, which scores
    // the keyword trigger itself against the whole query.
    assert!(shortcuts.queries().is_empty());
    assert_eq!(recorder.names(), vec![vec!["Google".to_string()]]);
}

#[test]
fn a_mode_can_claim_a_query_without_a_keyword() {
    let _guard = setup();
    let calc = FakeMode::new("CalcMode")
        .matching(|query| query.starts_with('='))
        .behaving(QueryBehavior::Render(vec![result("42")]));

    let scheduler = Arc::new(ManualScheduler::default());
    let core = core(vec![Arc::clone(&calc)], &scheduler);
    let recorder = Arc::new(Recorder::default());

    core.set_query("=6*7", recorder.callback());

    assert_eq!(calc.queries(), vec![Query::from_strs(None, Some("=6*7"))]);
    assert_eq!(recorder.names(), vec![vec!["42".to_string()]]);
}

#[test]
fn search_scores_sorts_limits_and_filters() {
    let _guard = setup();
    let apps = FakeMode::new("AppMode")
        .with_scored_trigger(searchable("Low"), 10.0)
        .with_scored_trigger(searchable("High"), 90.0)
        .with_scored_trigger(searchable("Mid"), 60.0);
    let other = FakeMode::new("OtherMode").with_scored_trigger(searchable("Top"), 100.0);

    let scheduler = Arc::new(ManualScheduler::default());
    let core = core(vec![Arc::clone(&apps), Arc::clone(&other)], &scheduler);
    let recorder = Arc::new(Recorder::default());
    recorder.record_events();

    core.load_triggers(true);
    core.set_query("fire", recorder.callback());

    let updates = recorder.updates();
    assert_eq!(updates.len(), 1);
    let names: Vec<&str> = updates[0]
        .results
        .iter()
        .map(|result| result.name.as_str())
        .collect();
    // `score > min_score` drops "Low", and equal scores keep discovery order.
    assert_eq!(names, vec!["Top", "High", "Mid"]);
    // Results are tagged with the mode that produced them.
    assert_eq!(updates[0].results[0].mode_id, Some(ModeId(1)));
    assert_eq!(updates[0].results[1].mode_id, Some(ModeId(0)));

    // The limit slices before the score filter.
    let limited = core.search_triggers(50.0, 2);
    let names: Vec<&str> = limited.iter().map(|result| result.name.as_str()).collect();
    assert_eq!(names, vec!["Top", "High"]);
}

#[test]
fn fallback_results_fill_an_empty_search() {
    let _guard = setup();
    let apps = FakeMode::new("AppMode").with_scored_trigger(searchable("App"), 10.0);
    let shortcuts = FakeMode::new("ShortcutMode");
    *shortcuts.fallback.lock().unwrap() = vec![result("Google"), result("Wikipedia")];

    let scheduler = Arc::new(ManualScheduler::default());
    let core = core(vec![Arc::clone(&apps), Arc::clone(&shortcuts)], &scheduler);
    let recorder = Arc::new(Recorder::default());

    core.load_triggers(true);
    core.set_query("fire", recorder.callback());

    let updates = recorder.updates();
    assert_eq!(updates.len(), 1);
    let names: Vec<&str> = updates[0]
        .results
        .iter()
        .map(|result| result.name.as_str())
        .collect();
    assert_eq!(names, vec!["Google", "Wikipedia"]);
    // Fallback results are tagged with their mode.
    assert_eq!(updates[0].results[0].mode_id, Some(ModeId(1)));
}

#[test]
fn a_silent_mode_gets_a_placeholder_after_the_delay() {
    let _guard = setup();
    let mode = FakeMode::new("ExtensionMode")
        .matching(|_| true)
        .behaving(QueryBehavior::Silent);
    *mode.placeholder_icon.lock().unwrap() = Some("ext-icon".to_string());

    let scheduler = Arc::new(ManualScheduler::default());
    let core = core(vec![Arc::clone(&mode)], &scheduler);
    let recorder = Arc::new(Recorder::default());

    core.set_query("ext query", recorder.callback());
    // The mode claims it through `matches_query_str`.
    assert!(recorder.updates().is_empty());
    assert_eq!(scheduler.pending(), 1);

    scheduler.fire();

    let updates = recorder.updates();
    assert_eq!(updates.len(), 1);
    assert_eq!(updates[0].results[0].name, "Loading...");
    assert_eq!(updates[0].results[0].icon, "ext-icon");
    assert!(!updates[0].append);
}

#[test]
fn results_cancel_the_pending_placeholder() {
    let _guard = setup();
    let mode = FakeMode::new("ExtensionMode")
        .matching(|_| true)
        .behaving(QueryBehavior::Deferred);

    let scheduler = Arc::new(ManualScheduler::default());
    let core = core(vec![Arc::clone(&mode)], &scheduler);
    let recorder = Arc::new(Recorder::default());

    core.set_query("ext query", recorder.callback());
    assert_eq!(scheduler.pending(), 1);

    let callback = mode.take_stored_callback();
    callback(Effect::RenderResults(RenderResults::new(vec![result(
        "Answer",
    )])));

    assert_eq!(recorder.names(), vec![vec!["Answer".to_string()]]);
    // The placeholder timer was cancelled, so firing it renders nothing.
    assert_eq!(scheduler.fire(), 0);
    assert_eq!(recorder.updates().len(), 1);
}

#[test]
fn a_failing_mode_drops_the_placeholder() {
    let _guard = setup();
    let mode = FakeMode::new("BrokenMode")
        .matching(|_| true)
        .behaving(QueryBehavior::Fail("no shortcut".to_string()));

    let scheduler = Arc::new(ManualScheduler::default());
    let core = core(vec![Arc::clone(&mode)], &scheduler);
    let recorder = Arc::new(Recorder::default());

    core.set_query("boom", recorder.callback());

    assert!(recorder.updates().is_empty());
    assert_eq!(scheduler.fire(), 0);
}

#[test]
fn a_panicking_mode_does_not_take_the_core_down() {
    let _guard = setup();
    let mode = FakeMode::new("PanickingMode")
        .matching(|_| true)
        .behaving(QueryBehavior::Panic);

    let scheduler = Arc::new(ManualScheduler::default());
    let core = core(vec![Arc::clone(&mode)], &scheduler);
    let recorder = Arc::new(Recorder::default());

    let previous_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    core.set_query("boom", recorder.callback());
    std::panic::set_hook(previous_hook);

    assert!(recorder.updates().is_empty());
    assert_eq!(scheduler.fire(), 0);
}

#[test]
fn streamed_batches_are_throttled_and_appended() {
    let _guard = setup();
    let mode = FakeMode::new("ExtensionMode")
        .matching(|_| true)
        .behaving(QueryBehavior::Deferred);

    let scheduler = Arc::new(ManualScheduler::default());
    let core = core(vec![Arc::clone(&mode)], &scheduler);
    let recorder = Arc::new(Recorder::default());

    core.set_query("stream", recorder.callback());
    let callback = mode.take_stored_callback();

    // A batch that is not final waits for the throttle timer.
    callback(Effect::RenderResults(RenderResults::with_flags(
        vec![result("First")],
        false,
        false,
    )));
    assert!(recorder.updates().is_empty());
    scheduler.fire();
    assert_eq!(recorder.names(), vec![vec!["First".to_string()]]);
    assert!(!recorder.updates()[0].append);

    // A final batch paints immediately, appended onto what is already shown.
    callback(Effect::RenderResults(RenderResults::with_flags(
        vec![result("Second")],
        true,
        true,
    )));
    let updates = recorder.updates();
    assert_eq!(updates.len(), 2);
    assert_eq!(updates[1].results[0].name, "Second");
    assert!(updates[1].append);
}

#[test]
fn appended_batches_coalesce_until_the_next_paint() {
    let _guard = setup();
    let mode = FakeMode::new("ExtensionMode")
        .matching(|_| true)
        .behaving(QueryBehavior::Batches(vec![
            RenderResults::with_flags(vec![result("A")], true, false),
            RenderResults::with_flags(vec![result("B")], true, false),
        ]));

    let scheduler = Arc::new(ManualScheduler::default());
    let core = core(vec![Arc::clone(&mode)], &scheduler);
    let recorder = Arc::new(Recorder::default());

    core.set_query("stream", recorder.callback());
    assert!(recorder.updates().is_empty());

    scheduler.fire();

    let updates = recorder.updates();
    assert_eq!(updates.len(), 1);
    let names: Vec<&str> = updates[0]
        .results
        .iter()
        .map(|result| result.name.as_str())
        .collect();
    assert_eq!(names, vec!["A", "B"]);
    // Nothing was painted yet, so the coalesced batch replaces the list.
    assert!(!updates[0].append);
}

#[test]
fn activation_uses_the_mode_that_produced_the_result() {
    let _guard = setup();
    let apps = FakeMode::new("AppMode")
        .with_scored_trigger(with_action(searchable("App"), "launch"), 100.0);
    let other = FakeMode::new("OtherMode")
        .matching(|query| query.starts_with("other"))
        .behaving(QueryBehavior::Render(vec![result("Other")]));

    let scheduler = Arc::new(ManualScheduler::default());
    let core = core(vec![Arc::clone(&apps), Arc::clone(&other)], &scheduler);
    let recorder = Arc::new(Recorder::default());
    recorder.record_events();

    core.load_triggers(true);
    // The trigger search renders an app result...
    core.set_query("app", recorder.callback());
    let app_result = recorder.updates()[0].results[0].clone();
    assert_eq!(app_result.mode_id, Some(ModeId(0)));

    // ...and a later query hands the input to another mode.
    core.set_query("other", recorder.callback());
    // The mode is no longer active, so its effects are not validated against it.
    *apps.activation_effect.lock().unwrap() = Some(Effect::SetQuery("from apps".to_string()));

    core.activate_result(&app_result, recorder.callback(), false);

    assert_eq!(
        apps.activations(),
        vec![Activation {
            action_id: "launch".to_string(),
            result_name: "App".to_string(),
            query: "other".to_string(),
        }]
    );
    assert!(other.activations().is_empty());
    assert_eq!(
        recorder.events(),
        vec![Effect::SetQuery("from apps".to_string())]
    );
}

#[test]
fn effects_from_a_mode_that_is_no_longer_active_are_dropped() {
    let _guard = setup();
    let mode = FakeMode::new("ExtensionMode")
        .matching(|_| true)
        .behaving(QueryBehavior::Deferred);

    let scheduler = Arc::new(ManualScheduler::default());
    let core = core(vec![Arc::clone(&mode)], &scheduler);
    let recorder = Arc::new(Recorder::default());

    core.set_query("ext query", recorder.callback());
    let callback = mode.take_stored_callback();

    // The query changes, so the mode is no longer the active one.
    core.set_query("", recorder.callback());
    let before = recorder.updates().len();

    callback(Effect::RenderResults(RenderResults::new(vec![result(
        "Stale",
    )])));

    assert_eq!(recorder.updates().len(), before);
}

#[test]
fn activating_a_keyword_trigger_sets_the_query() {
    let _guard = setup();
    let shortcuts = FakeMode::new("ShortcutMode").with_trigger(keyword_trigger("g", "Google"));

    let scheduler = Arc::new(ManualScheduler::default());
    let core = core(vec![Arc::clone(&shortcuts)], &scheduler);
    let recorder = Arc::new(Recorder::default());
    recorder.record_events();

    core.load_triggers(true);
    core.set_query("goo", recorder.callback());
    let trigger = recorder.updates()[0].results[0].clone();

    core.activate_result(&trigger, recorder.callback(), false);

    assert_eq!(recorder.events(), vec![Effect::SetQuery("g ".to_string())]);
    assert!(shortcuts.activations().is_empty());
}

#[test]
fn alt_activation_renders_the_action_list() {
    let _guard = setup();
    let mut app = with_action(searchable("App"), "launch");
    let mut actions = Actions::new();
    actions.insert(
        "launch".to_string(),
        ActionDef::with_icon("Launch", "app-icon"),
    );
    actions.insert("action:new".to_string(), ActionDef::new("New window"));
    app.actions = actions;

    let apps = FakeMode::new("AppMode").with_scored_trigger(app, 100.0);

    let scheduler = Arc::new(ManualScheduler::default());
    let core = core(vec![Arc::clone(&apps)], &scheduler);
    let recorder = Arc::new(Recorder::default());

    core.load_triggers(true);
    core.set_query("app", recorder.callback());
    let app_result = recorder.updates()[0].results[0].clone();

    core.activate_result(&app_result, recorder.callback(), true);

    let updates = recorder.updates();
    let action_results = &updates[1].results;
    assert_eq!(action_results.len(), 2);
    assert_eq!(action_results[0].name, "Launch");
    assert_eq!(action_results[0].icon, "app-icon");
    assert_eq!(action_results[0].action_id.as_deref(), Some("launch"));
    assert!(action_results[0].compact);
    assert!(action_results[0].is_action_result());
    // An action without an icon falls back to the parent's icon.
    assert_eq!(action_results[1].icon, app_result.icon);
    // Alt activation does not record the pick.
    assert!(apps.activations().is_empty());
}

#[test]
fn activating_an_action_result_uses_its_parent() {
    let _guard = setup();
    let apps = FakeMode::new("AppMode")
        .with_scored_trigger(with_action(searchable("App"), "launch"), 100.0);

    let scheduler = Arc::new(ManualScheduler::default());
    let core = core(vec![Arc::clone(&apps)], &scheduler);
    let recorder = Arc::new(Recorder::default());

    core.load_triggers(true);
    core.set_query("app", recorder.callback());
    let app_result = recorder.updates()[0].results[0].clone();

    core.activate_result(&app_result, recorder.callback(), true);
    let action_result = recorder.updates()[1].results[0].clone();

    core.activate_result(&action_result, recorder.callback(), false);

    assert_eq!(
        apps.activations(),
        vec![Activation {
            action_id: "launch".to_string(),
            result_name: "App".to_string(),
            query: "app".to_string(),
        }]
    );
}

#[test]
fn results_without_actions_are_ignored() {
    let _guard = setup();
    let mode = FakeMode::new("AppMode").with_scored_trigger(searchable("Header"), 100.0);

    let scheduler = Arc::new(ManualScheduler::default());
    let core = core(vec![Arc::clone(&mode)], &scheduler);
    let recorder = Arc::new(Recorder::default());

    core.load_triggers(true);
    core.set_query("header", recorder.callback());
    let header = recorder.updates()[0].results[0].clone();

    core.activate_result(&header, recorder.callback(), false);

    assert!(mode.activations().is_empty());
}

#[test]
fn backspace_can_rewrite_the_query() {
    let _guard = setup();
    let mode = FakeMode::new("FileBrowserMode").matching(|query| query.starts_with('/'));
    *mode.backspace.lock().unwrap() = Some(Query::from_strs(None, Some("/usr/bin/")));

    let scheduler = Arc::new(ManualScheduler::default());
    let core = core(vec![Arc::clone(&mode)], &scheduler);
    let recorder = Arc::new(Recorder::default());
    recorder.record_events();

    // No active mode: backspace is not handled.
    assert!(!core.handle_backspace("fire"));

    core.set_query("/usr/bin/ls", recorder.callback());

    assert!(core.handle_backspace("/usr/bin/ls"));
    assert_eq!(core.query().to_string(), "/usr/bin/");
    assert_eq!(
        recorder.events(),
        vec![Effect::SetQuery("/usr/bin/".to_string())]
    );
}

#[test]
fn only_the_first_mode_claims_a_keyword() {
    let _guard = setup();
    let first = FakeMode::new("FirstMode")
        .with_trigger(keyword_trigger("g", "Google"))
        .behaving(QueryBehavior::Render(vec![result("First")]));
    let second = FakeMode::new("SecondMode")
        .with_trigger(keyword_trigger("g", "Other Google"))
        .behaving(QueryBehavior::Render(vec![result("Second")]));

    let scheduler = Arc::new(ManualScheduler::default());
    let core = core(vec![Arc::clone(&first), Arc::clone(&second)], &scheduler);
    let recorder = Arc::new(Recorder::default());

    core.load_triggers(true);
    core.set_query("g rust", recorder.callback());

    assert_eq!(first.queries().len(), 1);
    assert!(second.queries().is_empty());
}

#[test]
fn triggers_are_reloaded_only_for_modes_with_changes() {
    let _guard = setup();
    let mode = FakeMode::new("ExtensionMode");
    mode.trigger_changes.store(true, Ordering::SeqCst);

    let scheduler = Arc::new(ManualScheduler::default());
    let core = core(vec![Arc::clone(&mode)], &scheduler);

    core.load_triggers(false);
    assert_eq!(mode.triggers.lock().unwrap().len(), 0);

    // Once the mode reports no changes, an unforced reload keeps the cache.
    mode.with_trigger(keyword_trigger("g", "Google"));
    mode.trigger_changes.store(false, Ordering::SeqCst);
    core.load_triggers(true);
    assert_eq!(mode.triggers.lock().unwrap().len(), 1);

    let stale = mode.triggers.lock().unwrap().len();
    mode.triggers.lock().unwrap().clear();
    core.load_triggers(false);
    assert_eq!(mode.triggers.lock().unwrap().len(), 0);
    assert_eq!(stale, 1);
}

#[test]
fn the_activated_result_is_remembered_for_the_same_query() {
    let _guard = setup();
    let mode = FakeMode::new("AppMode")
        .with_scored_trigger(with_action(searchable("App"), "launch"), 100.0);

    let scheduler = Arc::new(ManualScheduler::default());
    let core = core(vec![Arc::clone(&mode)], &scheduler);
    let recorder = Arc::new(Recorder::default());

    core.load_triggers(true);
    core.set_query("app", recorder.callback());
    assert_eq!(recorder.updates()[0].selected_name, None);

    let app_result = recorder.updates()[0].results[0].clone();
    core.activate_result(&app_result, recorder.callback(), false);

    assert_eq!(core.last_query_result_pick().as_deref(), Some("App"));

    // The next render of the same query preselects it.
    core.set_query("app", recorder.callback());
    let updates = recorder.updates();
    assert_eq!(updates[1].selected_name.as_deref(), Some("App"));
}

#[test]
fn legacy_run_many_renders_nested_results_and_closes_only_if_everything_closes() {
    let _guard = setup();
    let mode = FakeMode::new("ExtensionMode")
        .matching(|_| true)
        .behaving(QueryBehavior::Render(Vec::new()));
    // The mode answers with a legacy run_many on activation instead.
    *mode.activation_effect.lock().unwrap() = Some(Effect::LegacyRunMany(vec![
        Effect::RenderResults(RenderResults::new(vec![result("Nested")])),
        Effect::LegacyCopy("copied".to_string()),
    ]));

    let scheduler = Arc::new(ManualScheduler::default());
    let core = core(vec![Arc::clone(&mode)], &scheduler);
    let recorder = Arc::new(Recorder::default());
    recorder.record_events();

    core.set_query("legacy", recorder.callback());
    let mut activated = result("Legacy");
    let mut actions = Actions::new();
    actions.insert("run".to_string(), ActionDef::new("Run"));
    activated.actions = actions;
    activated.mode_id = Some(ModeId(0));

    core.activate_result(&activated, recorder.callback(), false);

    // The nested render is routed to the view and the copy effect is handled
    // without closing; a render keeps the whole run_many from closing.
    assert_eq!(
        recorder.names().last().unwrap(),
        &vec!["Nested".to_string()]
    );
    assert_eq!(
        recorder.events(),
        vec![Effect::LegacyCopy("copied".to_string())]
    );

    // Without a render every nested effect closes, so the launcher closes once.
    *mode.activation_effect.lock().unwrap() =
        Some(Effect::LegacyRunMany(vec![Effect::LegacyCopy(
            "again".to_string(),
        )]));
    core.activate_result(&activated, recorder.callback(), false);

    assert_eq!(
        recorder.events(),
        vec![
            Effect::LegacyCopy("copied".to_string()),
            Effect::LegacyCopy("again".to_string()),
            Effect::CloseWindow,
        ]
    );
}

#[test]
fn a_mode_effect_is_rendered_through_the_buffer() {
    let _guard = setup();
    let mode = FakeMode::new("ExtensionMode")
        .matching(|_| true)
        .behaving(QueryBehavior::Render(vec![searchable("Answer")]));

    let scheduler = Arc::new(ManualScheduler::default());
    let core = core(vec![Arc::clone(&mode)], &scheduler);
    let recorder = Arc::new(Recorder::default());

    core.set_query("query", recorder.callback());

    let updates = recorder.updates();
    assert_eq!(updates.len(), 1);
    assert_eq!(updates[0].results[0].name, "Answer");
    assert_eq!(updates[0].query.to_string(), "query");
    // Nothing was painted before, so the batch replaces the list.
    assert!(!updates[0].append);
}
