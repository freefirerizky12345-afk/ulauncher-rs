//! Core application logic, mirroring `ulauncher/core.py`.
//!
//! The core owns the query, decides which mode handles it, keeps the keyword and
//! trigger caches, and funnels every result batch through a [`ResultBuffer`]
//! before handing it to the view.
//!
//! Python reaches back into `self` from the callbacks it hands to modes; here the
//! core is a cheap handle around [`CoreShared`], and callbacks capture a weak
//! reference to it so a mode that outlives the core cannot resurrect it.

use std::sync::{Arc, Mutex, MutexGuard, Weak};

use indexmap::IndexMap;

use crate::effect_utils;
use crate::eventbus::EventBus;
use crate::internals::{
    should_close, Effect, EmitResults, ModeId, Query, Result, ResultBuffer, ResultsUpdate,
    TimerHandle, TimerScheduler,
};
use crate::json::Json;
use crate::mode::{EffectCallback, Mode, Trigger};
use crate::settings::Settings;
use crate::state;

/// Delay in seconds before "Loading..." is rendered.
pub const PLACEHOLDER_DELAY: f64 = 0.3;

/// `search_triggers` defaults.
pub const DEFAULT_MIN_SCORE: f64 = 50.0;
pub const DEFAULT_LIMIT: usize = 50;

/// Receives a self-contained snapshot of what the results view should render.
pub type ResultsCallback = Arc<dyn Fn(&ResultsUpdate) + Send + Sync>;

/// Enough of a trigger to report a duplicate keyword.
#[derive(Clone)]
struct KeywordClaim {
    name: String,
    class_name: &'static str,
}

#[derive(Default)]
struct ModeCache {
    triggers: Vec<Box<dyn Trigger>>,
    keywords: IndexMap<String, KeywordClaim>,
}

struct CoreState {
    mode: Option<usize>,
    query: Query,
    caches: Vec<ModeCache>,
    placeholder_timer: Option<Box<dyn TimerHandle>>,
}

struct CoreShared {
    modes: Vec<Arc<dyn Mode>>,
    app_mode: Option<usize>,
    state: Mutex<CoreState>,
    result_buffer: ResultBuffer,
    scheduler: Arc<dyn TimerScheduler>,
    events: EventBus,
}

/// Core application logic to handle the query events and delegate them to the modes.
#[derive(Clone)]
pub struct UlauncherCore {
    shared: Arc<CoreShared>,
}

impl UlauncherCore {
    pub fn new(modes: Vec<Arc<dyn Mode>>, scheduler: Arc<dyn TimerScheduler>) -> Self {
        let app_mode = modes.iter().position(|mode| mode.is_app_mode());
        let caches = modes.iter().map(|_| ModeCache::default()).collect();
        Self {
            shared: Arc::new(CoreShared {
                modes,
                app_mode,
                state: Mutex::new(CoreState {
                    mode: None,
                    // Python starts with `Query(None, "")`, not an empty query.
                    query: Query::new(None, Some(String::new())),
                    caches,
                    placeholder_timer: None,
                }),
                result_buffer: ResultBuffer::new(),
                scheduler,
                events: EventBus::new(),
            }),
        }
    }

    /// A poisoned lock means a mode panicked while holding it; the state is still
    /// readable, and refusing to serve queries would be worse than continuing.
    fn lock(&self) -> MutexGuard<'_, CoreState> {
        self.shared
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn query(&self) -> Query {
        self.lock().query.clone()
    }

    /// Index of the mode handling the current query, if any.
    pub fn mode(&self) -> Option<usize> {
        self.lock().mode
    }

    pub fn modes(&self) -> &[Arc<dyn Mode>] {
        &self.shared.modes
    }

    /// Name of the result the user last activated for the current query, if any.
    pub fn last_query_result_pick(&self) -> Option<String> {
        state::get_last_query_result_pick(&self.query().to_string())
    }

    /// Load or refresh triggers from modes that have changes.
    pub fn load_triggers(&self, force: bool) {
        let modes = &self.shared.modes;
        let outdated: Vec<bool> = modes
            .iter()
            .map(|mode| force || mode.has_trigger_changes())
            .collect();

        // Keywords claimed by the modes that are up to date keep priority over the
        // ones about to be reloaded.
        let mut claimed: IndexMap<String, KeywordClaim> = IndexMap::new();
        {
            let state = self.lock();
            for (index, cache) in state.caches.iter().enumerate() {
                if !outdated[index] {
                    for (keyword, claim) in &cache.keywords {
                        claimed.insert(keyword.clone(), claim.clone());
                    }
                }
            }
        }

        // Python iterates a set here, so the order between reloaded modes is
        // arbitrary; mode order is the deterministic equivalent.
        for (index, mode) in modes.iter().enumerate() {
            if !outdated[index] {
                continue;
            }
            self.lock().caches[index] = ModeCache::default();

            let triggers = mode.get_triggers();
            let mut keywords = IndexMap::new();
            for trigger in &triggers {
                let result = trigger.result();
                if result.keyword.is_empty() {
                    continue;
                }
                match claimed.get(&result.keyword) {
                    Some(current) => log::warn!(
                        "Cannot register keyword \"{}\" for \"{}\" ({}). It is already used by \"{}\" ({}).",
                        result.keyword,
                        result.name,
                        trigger.class_name(),
                        current.name,
                        current.class_name
                    ),
                    None => {
                        let claim = KeywordClaim {
                            name: result.name.clone(),
                            class_name: trigger.class_name(),
                        };
                        keywords.insert(result.keyword.clone(), claim.clone());
                        claimed.insert(result.keyword.clone(), claim);
                    }
                }
            }

            let mut state = self.lock();
            state.caches[index] = ModeCache { triggers, keywords };
        }
    }

    /// Set the query string and propagate the update to the modes.
    pub fn set_query(&self, query_str: &str, callback: ResultsCallback) {
        if query_str.is_empty() {
            {
                let mut state = self.lock();
                state.mode = None;
                state.query = Query::new(None, Some(String::new()));
            }
            self.shared.result_buffer.reset();
            let home_results = self.get_home_results();
            self.render_results(home_results, &callback, false);
            return;
        }

        // keyword match
        let (keyword, argument) = match query_str.find(' ') {
            Some(index) => (&query_str[..index], Some(&query_str[index + 1..])),
            None => (query_str, None),
        };

        let mut mode = None;
        let mut query = Query::new(None, Some(query_str.to_string()));
        {
            let state = self.lock();
            for (index, cache) in state.caches.iter().enumerate() {
                if argument.is_some() && cache.keywords.contains_key(keyword) {
                    mode = Some(index);
                    query = Query::new(Some(keyword.to_string()), argument.map(str::to_string));
                    break;
                }
            }
        }

        // non-keyword match
        if mode.is_none() {
            for (index, candidate) in self.shared.modes.iter().enumerate() {
                if candidate.matches_query_str(query_str) {
                    mode = Some(index);
                    query = Query::new(None, Some(query_str.to_string()));
                    break;
                }
            }
        }

        {
            let mut state = self.lock();
            state.mode = mode;
            state.query = query;
        }
        self.handle_change(callback);
    }

    /// Score every trigger against the current query argument.
    pub fn search_triggers(&self, min_score: f64, limit: usize) -> Vec<Result> {
        self.load_triggers(false);

        let Some(query_str) = self.lock().query.argument.clone() else {
            return Vec::new();
        };
        if query_str.is_empty() {
            return Vec::new();
        }

        let scored: Vec<(usize, f64, Result)> = {
            let state = self.lock();
            let mut scored = Vec::new();
            for (mode_index, cache) in state.caches.iter().enumerate() {
                for trigger in &cache.triggers {
                    scored.push((
                        mode_index,
                        trigger.search_score(&query_str),
                        trigger.result().clone(),
                    ));
                }
            }
            scored
        };

        // A stable sort keeps the discovery order for equal scores, like Python's
        // `list.sort(reverse=True)`.
        let mut scored = scored;
        scored.sort_by(|left, right| {
            right
                .1
                .partial_cmp(&left.1)
                .unwrap_or(std::cmp::Ordering::Equal)
        });

        scored
            .into_iter()
            .take(limit)
            .filter(|(_, score, _)| *score > min_score)
            .map(|(mode_index, _, mut result)| {
                result.mode_id = Some(ModeId(mode_index));
                result
            })
            .collect()
    }

    /// The results to show when there is no query input.
    pub fn get_home_results(&self) -> Vec<Result> {
        // `if limit := Settings.load().max_recent_apps`: zero disables the feature,
        // negative values stay truthy and reach the mode as a Python slice.
        let limit = Settings::load().max_recent_apps();
        if limit == 0 {
            return Vec::new();
        }
        let Some(app_mode) = self.shared.app_mode else {
            return Vec::new();
        };

        self.shared.modes[app_mode]
            .get_home_results(limit)
            .into_iter()
            .map(|mut result| {
                result.mode_id = Some(ModeId(app_mode));
                result
            })
            .collect()
    }

    /// Hand a result list to the view. Stream state is owned by [`ResultBuffer`]
    /// and untouched here.
    fn render_results(&self, results: Vec<Result>, callback: &ResultsCallback, append: bool) {
        let query = {
            let mut state = self.lock();
            state.clear_placeholder_timer();
            state.query.clone()
        };
        let selected_name = state::get_last_query_result_pick(&query.to_string());
        callback(&ResultsUpdate::new(results, query, selected_name, append));
    }

    fn show_placeholder(&self, callback: &ResultsCallback) {
        let icon = self
            .mode()
            .and_then(|index| self.shared.modes[index].get_placeholder_icon())
            .unwrap_or_default();
        let placeholder = Result {
            name: "Loading...".to_string(),
            icon,
            ..Result::default()
        };
        self.render_results(vec![placeholder], callback, false);
    }

    fn clear_placeholder_timer(&self) {
        let timer = self.lock().placeholder_timer.take();
        if let Some(timer) = timer {
            timer.cancel();
        }
    }

    pub fn handle_change(&self, callback: ResultsCallback) {
        self.shared.result_buffer.reset();
        let (mode, query) = {
            let mut state = self.lock();
            state.clear_placeholder_timer();
            (state.mode, state.query.clone())
        };

        let Some(mode_index) = mode else {
            // No mode selected, which means search
            let mut results = self.search_triggers(DEFAULT_MIN_SCORE, DEFAULT_LIMIT);
            // If the search result is empty, add the default items for all other
            // modes (only shortcuts currently)
            let query_str = query.to_string();
            if results.is_empty() && !query_str.is_empty() {
                for (index, candidate) in self.shared.modes.iter().enumerate() {
                    for mut fallback in candidate.get_fallback_results(&query_str) {
                        fallback.mode_id = Some(ModeId(index));
                        results.push(fallback);
                    }
                }
            }
            self.render_results(results, &callback, false);
            return;
        };

        let mode = Arc::clone(&self.shared.modes[mode_index]);
        let weak = Arc::downgrade(&self.shared);
        let timer_callback = callback.clone();
        let handle = self.shared.scheduler.timer(
            PLACEHOLDER_DELAY,
            Box::new(move || {
                if let Some(shared) = weak.upgrade() {
                    UlauncherCore { shared }.show_placeholder(&timer_callback);
                }
            }),
        );
        self.lock().placeholder_timer = Some(handle);

        let effect_callback = self.mode_callback(Some(mode_index), callback);
        // Mode handlers can fail in any way - catch broadly to prevent crashes.
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            mode.handle_query(&query, &effect_callback)
        }));
        match outcome {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                log::error!(
                    "Mode '{}' triggered an error while handling query '{query}': {error}",
                    mode.name()
                );
                self.clear_placeholder_timer();
            }
            Err(_) => {
                log::error!(
                    "Mode '{}' panicked while handling query '{query}'",
                    mode.name()
                );
                self.clear_placeholder_timer();
            }
        }
    }

    /// Whether a mode consumed the backspace by rewriting the query.
    pub fn handle_backspace(&self, query_str: &str) -> bool {
        let Some(mode_index) = self.mode() else {
            return false;
        };
        let Some(new_query) = self.shared.modes[mode_index].handle_backspace(query_str) else {
            return false;
        };
        self.lock().query = new_query.clone();
        self.shared
            .events
            .emit("app:set_query", vec![Json::Str(new_query.to_string())]);
        true
    }

    pub fn activate_result(&self, result: &Result, callback: ResultsCallback, alt: bool) {
        // drop any pending buffer so it doesn't interfere with the activation results
        self.shared.result_buffer.reset();

        if !alt {
            self.remember_pick(result);
        }

        if result.is_keyword_trigger {
            // activate keyword trigger
            effect_utils::handle(Effect::SetQuery(format!("{} ", result.keyword)), false);
            return;
        }

        if alt && !result.actions.is_empty() && !result.is_action_result() {
            // alt activation: show action result list (unless it's already showing)
            let action_results = self.get_action_results(result);
            self.render_results(action_results, &callback, false);
            return;
        }

        let (action_id, target) = if result.is_action_result() {
            // activated an action from the action list: use parent with given action id
            let parent = result.parent_result.as_deref().unwrap_or(result);
            (result.action_id.clone(), parent)
        } else if !result.actions.is_empty() {
            // activated result without alt: use first action
            (result.actions.keys().next().cloned(), result)
        } else {
            // ignore results with no actions (can be used as headers, spacers or
            // status messages)
            (None, result)
        };

        let Some(action_id) = action_id else {
            return;
        };

        let current_mode = self.mode();
        let mode_index = target.mode_id.map(|mode_id| mode_id.0).or(current_mode);
        let Some(mode_index) = mode_index else {
            log::warn!(
                "Cannot activate result '{}' because no mode is set",
                target.name
            );
            return;
        };

        let valid_mode = if current_mode == Some(mode_index) {
            Some(mode_index)
        } else {
            None
        };
        let effect_callback = self.mode_callback(valid_mode, callback);
        let query = self.query();
        Arc::clone(&self.shared.modes[mode_index]).activate_result(
            &action_id,
            target,
            &query,
            &effect_callback,
        );
    }

    /// Callback to handle results and effects from modes.
    ///
    /// `valid_mode` ensures this mode is still active when the callback is called
    /// (`None` skips validation).
    fn mode_callback(
        &self,
        valid_mode: Option<usize>,
        callback: ResultsCallback,
    ) -> EffectCallback {
        let weak: Weak<CoreShared> = Arc::downgrade(&self.shared);
        Arc::new(move |effect| {
            let Some(shared) = weak.upgrade() else {
                return;
            };
            UlauncherCore { shared }.handle_effect(valid_mode, effect, &callback);
        })
    }

    fn handle_effect(&self, valid_mode: Option<usize>, effect: Effect, callback: &ResultsCallback) {
        {
            let mut state = self.lock();
            if let Some(valid_mode) = valid_mode {
                if state.mode != Some(valid_mode) {
                    return;
                }
            }
            state.clear_placeholder_timer();
        }

        match effect {
            Effect::RenderResults(render) => {
                let weak = Arc::downgrade(&self.shared);
                let emit_callback = callback.clone();
                let emit: EmitResults = Arc::new(move |results, append| {
                    if let Some(shared) = weak.upgrade() {
                        UlauncherCore { shared }.render_results(results, &emit_callback, append);
                    }
                });
                self.shared
                    .result_buffer
                    .enqueue(&render, emit, self.shared.scheduler.as_ref());
            }
            Effect::LegacyRunMany(effects) => {
                // `effect_utils::handle` has no callback to render with, so route any
                // nested render here and let it process the rest (preserving its
                // close behavior).
                for nested in &effects {
                    match nested {
                        Effect::RenderResults(render) => {
                            self.render_results(render.results.clone(), callback, false)
                        }
                        other => effect_utils::handle(other.clone(), true),
                    }
                }
                if should_close(&Effect::LegacyRunMany(effects)) {
                    self.shared.events.emit_no_args("app:close_launcher");
                }
            }
            other => effect_utils::handle(other, false),
        }
    }

    /// Record the activated result in query history so it preselects for the same
    /// query later.
    fn remember_pick(&self, result: &Result) {
        let query_str = self.query().to_string();
        if !query_str.is_empty() && result.searchable {
            state::remember_query_result_pick(&query_str, &result.name);
        }
    }

    fn get_action_results(&self, result: &Result) -> Vec<Result> {
        result
            .actions
            .iter()
            .map(|(action_id, action)| Result::action_result(action_id, action, result))
            .collect()
    }
}

impl CoreState {
    fn clear_placeholder_timer(&mut self) {
        if let Some(timer) = self.placeholder_timer.take() {
            timer.cancel();
        }
    }
}

/// The modes the core drives, in the order `core.get_modes()` returns them.
pub fn default_modes() -> Vec<Arc<dyn Mode>> {
    vec![
        Arc::new(crate::file_browser_mode::FileBrowserMode::new()),
        Arc::new(crate::calc_mode::CalcMode::new()),
        Arc::new(crate::shortcut_mode::ShortcutMode::load()),
        Arc::new(crate::extension_mode::ExtensionMode::new(
            crate::extension_service::ext_service(),
        )),
        Arc::new(crate::app_mode::AppMode::new()),
    ]
}

/// Convenience constructor for the application shell.
pub fn default_core(scheduler: Arc<dyn TimerScheduler>) -> UlauncherCore {
    UlauncherCore::new(default_modes(), scheduler)
}
