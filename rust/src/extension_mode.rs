//! Extension query mode, mirroring
//! `ulauncher/modes/extensions/extension_mode.py`.
//!
//! The mode is also the service's listener: the service calls `started`,
//! `errored`, `invalidate_cache` and `handle_message` directly.
//!
//! GTK and the extension processes are main-thread objects (`Rc` runtimes,
//! `gio::Subprocess`, sockets), so the state is kept in a thread-local registry
//! and [`ExtensionMode`] only holds its key. That keeps the type `Send + Sync`
//! as [`Mode`] requires without pretending the objects are thread-safe: every
//! call into a mode comes from the core, which the UI drives on the main thread.
//! Python has the same shape, with one module-level `ext_service`.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use indexmap::IndexMap;

use crate::eventbus::EventBus;
use crate::extension_record::ExtensionRecord;
use crate::extension_service::{ExtensionService, ExtensionServiceListener};
use crate::internals::{Effect, Query, Result};
use crate::json::Json;
use crate::mode::{EffectCallback, Mode, ModeError, Trigger};
use crate::socket_msg_controller::summarize_ipc_args;

/// Seconds to wait for a transitioning extension before giving up.
pub const LOADING_TIMEOUT: f64 = 10.0;

/// Schedules the loading timeout. Injectable so the mode can be exercised
/// without a GLib main loop (`scheduling` requires the main thread).
pub trait LoadingTimer {
    fn schedule(&self, delay_sec: f64, func: Box<dyn FnMut()>) -> Box<dyn LoadingTimerHandle>;
}

pub trait LoadingTimerHandle {
    fn cancel(&self);
}

/// The app's timer: a GLib timeout on the thread-default main context.
pub struct GlibLoadingTimer;

impl LoadingTimer for GlibLoadingTimer {
    fn schedule(&self, delay_sec: f64, func: Box<dyn FnMut()>) -> Box<dyn LoadingTimerHandle> {
        struct Handle(crate::scheduling::Context);

        impl LoadingTimerHandle for Handle {
            fn cancel(&self) {
                self.0.cancel();
            }
        }

        let mut func = func;
        Box::new(Handle(crate::scheduling::timer(delay_sec, move || func())))
    }
}

thread_local! {
    /// Key -> state for every mode created on this thread.
    static MODES: RefCell<HashMap<u64, Rc<ExtensionModeState>>> = RefCell::new(HashMap::new());
    static NEXT_KEY: Cell<u64> = const { Cell::new(1) };
}

/// Where a keyword routes: `(trigger_id, ext_id)`.
type TriggerCache = IndexMap<String, (String, String)>;

/// `event:input_trigger`, with `(argument, trigger_id)` like Python's tuple.
fn input_trigger_event(argument: Option<&str>, trigger_id: &str) -> Json {
    Json::Object(
        [
            (
                "type".to_string(),
                Json::Str("event:input_trigger".to_string()),
            ),
            (
                "args".to_string(),
                Json::Array(vec![
                    argument
                        .map(|value| Json::Str(value.to_string()))
                        .unwrap_or(Json::Null),
                    Json::Str(trigger_id.to_string()),
                ]),
            ),
        ]
        .into_iter()
        .collect(),
    )
}

/// `event:launch_trigger`, with `(trigger_id,)`.
fn launch_trigger_event(trigger_id: &str) -> Json {
    Json::Object(
        [
            (
                "type".to_string(),
                Json::Str("event:launch_trigger".to_string()),
            ),
            (
                "args".to_string(),
                Json::Array(vec![Json::Str(trigger_id.to_string())]),
            ),
        ]
        .into_iter()
        .collect(),
    )
}

/// `event:result_activation`, with `(action_id, result_id)`.
///
/// The id must keep its JSON type: the extension keyed its result cache with an
/// `int`, and `self._result_cache.get(result_id)` misses for a string.
fn result_activation_event(action_id: &str, result_id: Json) -> Json {
    Json::Object(
        [
            (
                "type".to_string(),
                Json::Str("event:result_activation".to_string()),
            ),
            (
                "args".to_string(),
                Json::Array(vec![Json::Str(action_id.to_string()), result_id]),
            ),
        ]
        .into_iter()
        .collect(),
    )
}

/// `event:legacy_activate_custom`. Python puts `ref` and `keep_app_open` at the
/// top level rather than in `args`.
fn legacy_activate_custom_event(reference: i64, keep_app_open: bool) -> Json {
    Json::Object(
        [
            (
                "type".to_string(),
                Json::Str("event:legacy_activate_custom".to_string()),
            ),
            ("ref".to_string(), Json::Int(reference as i128)),
            ("keep_app_open".to_string(), Json::Bool(keep_app_open)),
        ]
        .into_iter()
        .collect(),
    )
}

pub struct ExtensionModeState {
    service: Rc<ExtensionService>,
    timer: Box<dyn LoadingTimer>,
    active_ext: RefCell<Option<ExtensionRecord>>,
    trigger_cache: RefCell<TriggerCache>,
    pending_callback: RefCell<Option<EffectCallback>>,
    loading_timer: RefCell<Option<Box<dyn LoadingTimerHandle>>>,
    request_id: Cell<i64>,
}

impl ExtensionModeState {
    fn new(service: Rc<ExtensionService>, timer: Box<dyn LoadingTimer>) -> Self {
        Self {
            service,
            timer,
            active_ext: RefCell::new(None),
            trigger_cache: RefCell::new(IndexMap::new()),
            pending_callback: RefCell::new(None),
            loading_timer: RefCell::new(None),
            request_id: Cell::new(0),
        }
    }

    fn active_id(&self) -> Option<String> {
        self.active_ext
            .borrow()
            .as_ref()
            .map(|record| record.id.clone())
    }

    /// `_iter_enabled_triggers`: every trigger of every enabled extension, in
    /// ranked order.
    fn iter_enabled_triggers(
        &self,
    ) -> Vec<(
        ExtensionRecord,
        String,
        crate::extension_record::RecordTrigger,
    )> {
        let mut entries = Vec::new();
        for record in self.service.registry().iterate(true) {
            if !record.is_enabled() {
                continue;
            }
            for (trigger_id, trigger) in record.triggers() {
                entries.push((record.clone(), trigger_id, trigger));
            }
        }
        entries
    }

    fn ensure_trigger_cache(&self) {
        if !self.trigger_cache.borrow().is_empty() {
            return;
        }
        let mut cache = self.trigger_cache.borrow_mut();
        for (record, trigger_id, trigger) in self.iter_enabled_triggers() {
            let keyword = crate::extension_record::trigger_keyword(&trigger);
            if !keyword.is_empty() {
                cache.insert(keyword, (trigger_id, record.id.clone()));
            }
        }
    }

    fn clear_loading_timer(&self) {
        let timer = self.loading_timer.borrow_mut().take();
        if let Some(timer) = timer {
            timer.cancel();
        }
    }

    /// Resolve a pending loading wait, defaulting to empty results.
    fn finish_loading(&self, results: Option<Vec<Result>>) {
        self.clear_loading_timer();
        let callback = self.pending_callback.borrow_mut().take();
        if let Some(callback) = callback {
            callback(Effect::RenderResults(crate::internals::RenderResults::new(
                results.unwrap_or_default(),
            )));
        }
    }

    fn loading_failed_result(&self) -> Result {
        let Some(ext) = self.active_ext.borrow().clone() else {
            return Result::new("Extension failed to start");
        };
        let name = {
            let manifest = ext.display_manifest().name();
            if manifest.is_empty() {
                "Extension".to_string()
            } else {
                manifest
            }
        };
        let error_msg = ext
            .get_error()
            .map(|error| error.get_str_or("message", ""))
            .unwrap_or_default();
        Result {
            name: format!("{name} failed to start"),
            description: error_msg,
            icon: ext.get_icon_value(None),
            ..Result::default()
        }
    }

    fn send_request(&self, event: Json, callback: EffectCallback) {
        let Some(active) = self.active_ext.borrow().clone() else {
            log::error!("No active extension to send request to");
            return;
        };
        if !self.service.is_running(&active) {
            log::warn!("Cannot send event to inactive extension {}", active.id);
            return;
        }
        let request_id = self.request_id.get() + 1;
        self.request_id.set(request_id);
        *self.pending_callback.borrow_mut() = Some(callback);
        self.service.send_message(&active, &event, Some(request_id));
    }

    fn handle_response(&self, response: &Json) {
        if self.pending_callback.borrow().is_none() {
            log::debug!("Ignoring outdated extension response");
            return;
        }
        let Some(effect_json) = response.get("effect") else {
            return;
        };
        // An effect without `keep_app_open: true` runs and then closes the window,
        // except for a render, which keeps it open.
        let keep_app_open = response
            .get("keep_app_open")
            .map(crate::data::py_truthy)
            .unwrap_or(true);
        let is_render = effect_json.get("type").and_then(Json::as_str)
            == Some(crate::internals::EffectType::RenderResults.as_str());
        let effect = if !is_render && !keep_app_open {
            if let Some(effect) = Effect::from_json(effect_json) {
                crate::effect_utils::handle(effect, true);
            }
            Effect::CloseWindow
        } else {
            match Effect::from_json(effect_json) {
                Some(effect) => effect,
                None => return,
            }
        };

        let callback = self.pending_callback.borrow().clone();
        if let Some(callback) = callback {
            callback(effect.clone());
        }
        // A streamed render keeps the callback alive across batches; everything
        // else is terminal.
        let is_streaming_batch = match &effect {
            Effect::RenderResults(render) => !render.final_batch,
            _ => false,
        };
        if !is_streaming_batch {
            *self.pending_callback.borrow_mut() = None;
        }
    }

    /// Replace raw result dicts in a `render_results` effect with [`Result`]s.
    ///
    /// Reverses the dict-to-Result step JSON serialization forced on the wire,
    /// resolving icons against the sending extension. Mutates the effect in place.
    fn rehydrate_results(ext: &ExtensionRecord, effect: &mut Json) {
        let effect_type = effect
            .get("type")
            .and_then(Json::as_str)
            .map(str::to_string);
        match effect_type.as_deref() {
            Some("effect:legacy_run_many") => {
                if let Some(effects) = effect.get_mut("effects").and_then(Json::as_array_mut) {
                    for nested in effects {
                        Self::rehydrate_results(ext, nested);
                    }
                }
                return;
            }
            Some("effect:render_results") => {}
            _ => return,
        }

        let Some(raw_results) = effect.get_mut("results").and_then(Json::as_array_mut) else {
            return;
        };
        let mut rendered: Vec<Result> = Vec::with_capacity(raw_results.len());
        for (index, result_dict) in raw_results.iter().enumerate() {
            let Some(object) = result_dict.as_object() else {
                log::warn!(
                    "Skipping malformed result from extension {} at index {}",
                    ext.id,
                    index
                );
                continue;
            };
            // The extension stamps each result with its cache id; carry it
            // through so activation can map back to the original Result. A
            // result without one never entered that cache, so the positional
            // fallback only keeps activation from crashing.
            let mut object = object.clone();
            object
                .entry("__result_id__".to_string())
                .or_insert(Json::Int(index as i128));

            // Resolve the icon against the sending extension before parsing.
            let icon = object
                .get("icon")
                .and_then(Json::as_str)
                .map(str::to_string);
            object.insert(
                "icon".to_string(),
                Json::Str(ext.get_icon_value(icon.as_deref())),
            );

            // Convert legacy actions to the current actions dictionary format.
            let has_actions = object.get("actions").is_some_and(crate::data::py_truthy);
            if !has_actions {
                // Python adds both independently, so a result can offer both.
                let mut legacy = IndexMap::new();
                if object.get("on_enter").is_some_and(crate::data::py_truthy) {
                    legacy.insert(
                        "__legacy_on_enter__".to_string(),
                        Json::Object(
                            [("name".to_string(), Json::Str("Main action".to_string()))]
                                .into_iter()
                                .collect(),
                        ),
                    );
                }
                if object
                    .get("on_alt_enter")
                    .is_some_and(crate::data::py_truthy)
                {
                    legacy.insert(
                        "__legacy_on_alt_enter__".to_string(),
                        Json::Object(
                            [(
                                "name".to_string(),
                                Json::Str("Secondary action".to_string()),
                            )]
                            .into_iter()
                            .collect(),
                        ),
                    );
                }
                if !legacy.is_empty() {
                    object.insert("actions".to_string(), Json::Object(legacy));
                }
            }

            match Result::result_from_json(&Json::Object(object)) {
                Ok(result) => rendered.push(result),
                Err(error) => log::warn!(
                    "Skipping malformed result from extension {} at index {}: {error}",
                    ext.id,
                    index
                ),
            }
        }
        *raw_results = rendered.iter().map(Result::to_json).collect();
    }

    fn handle_message_impl(&self, ext_id: &str, message: &Json) {
        let Some(name) = message
            .get("name")
            .and_then(Json::as_str)
            .map(str::to_string)
        else {
            return;
        };

        let effect = if name == "response" {
            message
                .get("response")
                .and_then(|response| response.get("effect"))
        } else {
            None
        };
        let is_render = effect
            .and_then(|effect| effect.get("type"))
            .and_then(Json::as_str)
            == Some("effect:render_results");
        // Render results are not logged, or a streamed request logs every result.
        if !is_render {
            log::debug!(
                "Incoming message {} from {ext_id:?}",
                summarize_ipc_args(&[message.clone()])
            );
        }

        match name.as_str() {
            "response" => self.handle_response_message(ext_id, message),
            "clipboard_store" => {
                let Some(text) = message.get("text") else {
                    log::warn!(
                        "Received malformed 'clipboard_store' message from {ext_id}: {}",
                        crate::data::py_repr(message)
                    );
                    return;
                };
                // Extension API: only copies; the launcher stays open and the
                // extension is responsible for any subsequent UI changes.
                EventBus::new().emit("app:clipboard_store", vec![text.clone()]);
            }
            "notify" => {
                if message.get("body").is_none() || message.get("notification_id").is_none() {
                    log::warn!(
                        "Received malformed 'notify' message from {ext_id}: {}",
                        crate::data::py_repr(message)
                    );
                    return;
                }
                let Some(ext) = self.service.registry().get(ext_id) else {
                    log::warn!(
                        "Notification sent from an extension, '{ext_id}', which was not found"
                    );
                    return;
                };
                let notification_id =
                    crate::data::py_str(message.get("notification_id").unwrap_or(&Json::Null));
                let body = message.get("body").cloned().unwrap_or(Json::Null);
                EventBus::new().emit(
                    "app:show_notification",
                    vec![
                        Json::Str(format!("ext-{}-{notification_id}", ext.id)),
                        Json::Str(format!(
                            "Message from {} extension",
                            ext.display_manifest().name()
                        )),
                        body,
                    ],
                );
            }
            other => log::warn!(
                "Received unknown message from {ext_id}: {other} ({})",
                crate::data::py_repr(message)
            ),
        }
    }

    fn handle_response_message(&self, ext_id: &str, message: &Json) {
        let Some(active) = self.active_ext.borrow().clone() else {
            log::error!("No active extension to handle response");
            return;
        };

        let request_id = message.get("request_id");
        let valid_request_id = matches!(request_id, Some(Json::Int(_)));
        let response = message.get("response");
        let valid_effect = response
            .and_then(|response| response.get("effect"))
            .is_some_and(crate::internals::is_effect_message);
        if !valid_request_id || !valid_effect {
            log::warn!(
                "Received malformed 'response' message from {ext_id}: {}",
                crate::data::py_repr(message)
            );
            return;
        }

        let matches_request =
            matches!(request_id, Some(Json::Int(id)) if *id == self.request_id.get() as i128);
        if active.id != ext_id || self.pending_callback.borrow().is_none() || !matches_request {
            log::debug!("Ignoring outdated extension response");
            return;
        }

        let Some(mut response) = response.cloned() else {
            return;
        };
        if let Some(effect) = response.get_mut("effect") {
            Self::rehydrate_results(&active, effect);
        }
        self.handle_response(&response);
    }
}

impl ExtensionServiceListener for ExtensionModeState {
    fn started(&self, ext_id: &str) {
        // Defer: a start can fire from inside another lifecycle callback, and
        // re-running the query re-enters this mode.
        if self.active_id().as_deref() == Some(ext_id) {
            crate::scheduling::run_when_idle(|| {
                EventBus::new().emit_no_args("app:reload_query");
            });
        }
    }

    fn errored(&self, ext_id: &str) {
        if self.active_id().as_deref() != Some(ext_id) {
            return;
        }
        if self.loading_timer.borrow().is_some() {
            let result = self.loading_failed_result();
            self.finish_loading(Some(vec![result]));
        } else {
            *self.pending_callback.borrow_mut() = None;
        }
    }

    fn invalidate_cache(&self) {
        self.trigger_cache.borrow_mut().clear();
    }

    fn handle_message(&self, ext_id: &str, message: &Json) {
        self.handle_message_impl(ext_id, message);
    }
}

/// The extension query mode.
///
/// Holds the registry key rather than the state; see the module docs.
pub struct ExtensionMode {
    key: u64,
}

impl ExtensionMode {
    pub fn new(service: Rc<ExtensionService>) -> Self {
        Self::build(service, Box::new(GlibLoadingTimer), true)
    }

    /// `new`, for callers without a GLib main loop (tests): the loading timeout
    /// is recorded instead of scheduled, and the initial extension start is left
    /// to `ExtensionService::start_extensions`.
    pub fn with_timer(service: Rc<ExtensionService>, timer: Box<dyn LoadingTimer>) -> Self {
        Self::build(service, timer, false)
    }

    fn build(
        service: Rc<ExtensionService>,
        timer: Box<dyn LoadingTimer>,
        defer_start: bool,
    ) -> Self {
        let state = Rc::new(ExtensionModeState::new(service, timer));
        let key = NEXT_KEY.with(|next| {
            let key = next.get();
            next.set(key + 1);
            key
        });
        MODES.with(|modes| {
            modes.borrow_mut().insert(key, Rc::clone(&state));
        });
        // The service keeps the same allocation as its listener, so lifecycle
        // callbacks land on this mode's state.
        let listener = Rc::clone(&state) as Rc<dyn ExtensionServiceListener>;
        if defer_start {
            state.service.activate(listener);
        } else {
            state.service.set_listener(listener);
        }
        Self { key }
    }

    fn state(&self) -> Option<Rc<ExtensionModeState>> {
        MODES.with(|modes| modes.borrow().get(&self.key).cloned())
    }
}

impl Mode for ExtensionMode {
    fn name(&self) -> &'static str {
        "ExtensionMode"
    }

    fn has_trigger_changes(&self) -> bool {
        // An empty cache means the triggers have never been loaded (or the mode
        // was invalidated), which is also what Python keys this on.
        self.state()
            .is_some_and(|state| state.trigger_cache.borrow().is_empty())
    }

    fn get_placeholder_icon(&self) -> Option<String> {
        let state = self.state()?;
        let active = state.active_ext.borrow().clone()?;
        Some(active.get_icon_value(None))
    }

    fn get_triggers(&self) -> Vec<Box<dyn Trigger>> {
        let Some(state) = self.state() else {
            return Vec::new();
        };
        state.trigger_cache.borrow_mut().clear();
        let mut triggers: Vec<Box<dyn Trigger>> = Vec::new();
        for (record, trigger_id, trigger) in state.iter_enabled_triggers() {
            let name = trigger.get_str_or("name", "");
            let description = trigger.get_str_or("description", "");
            let icon = record.get_icon_value(Some(&trigger.get_str_or("icon", "")));
            let keyword = crate::extension_record::trigger_keyword(&trigger);

            if !keyword.is_empty() {
                state
                    .trigger_cache
                    .borrow_mut()
                    .insert(keyword.clone(), (trigger_id, record.id.clone()));
                let result = Result {
                    name,
                    description,
                    icon,
                    keyword,
                    ..Result::default()
                };
                triggers.push(Box::new(Result::keyword_trigger(result)));
            } else {
                let mut actions = crate::internals::Actions::new();
                actions.insert(
                    "__launch__".to_string(),
                    crate::internals::ActionDef::new("Launch"),
                );
                let result = Result {
                    name,
                    description,
                    icon,
                    searchable: true,
                    actions,
                    ext_id: Some(record.id.clone()),
                    trigger_id: Some(trigger_id),
                    ..Result::default()
                };
                triggers.push(Box::new(result));
            }
        }
        triggers
    }

    fn handle_query(
        &self,
        query: &Query,
        callback: &EffectCallback,
    ) -> std::result::Result<(), ModeError> {
        let Some(state) = self.state() else {
            return Err("ExtensionMode is only usable on the thread that created it".to_string());
        };
        state.clear_loading_timer();

        let Some(keyword) = query.keyword.clone().filter(|keyword| !keyword.is_empty()) else {
            return Err(format!(
                "Extensions currently only support queries with a keyword ('{query}' given)"
            ));
        };

        state.ensure_trigger_cache();
        let entry = state.trigger_cache.borrow().get(&keyword).cloned();
        let ext = entry
            .as_ref()
            .and_then(|(_, ext_id)| state.service.registry().get(ext_id));

        let Some(((trigger_id, _), ext)) = entry.zip(ext) else {
            // Core only routes a keyword here when its own cache claims this mode
            // owns it, so a miss means the two caches disagree (for example, the
            // extension was removed since core last loaded).
            log::warn!("Extension query '{query}' did not match any enabled extension");
            callback(Effect::RenderResults(crate::internals::RenderResults::new(
                vec![Result::new("Extension not available")],
            )));
            return Ok(());
        };

        *state.active_ext.borrow_mut() = Some(ext.clone());
        if !state.service.is_running(&ext) {
            // Transitioning (restart/preview/update/startup): wait for it to come
            // up. Returning without a result lets core show "Loading..." after
            // PLACEHOLDER_DELAY, and `started` re-runs the query once the
            // extension is ready. The wait ends with a failure message if the
            // extension exits with an error, otherwise empty after
            // LOADING_TIMEOUT.
            *state.pending_callback.borrow_mut() = Some(std::sync::Arc::clone(callback));
            let state_for_timer = Rc::clone(&state);
            let timer = state.timer.schedule(
                LOADING_TIMEOUT,
                Box::new(move || state_for_timer.finish_loading(None)),
            );
            *state.loading_timer.borrow_mut() = Some(timer);
            return Ok(());
        }

        let event = input_trigger_event(query.argument.as_deref(), &trigger_id);
        state.send_request(event, std::sync::Arc::clone(callback));
        Ok(())
    }

    fn activate_result(
        &self,
        action_id: &str,
        result: &Result,
        _query: &Query,
        callback: &EffectCallback,
    ) {
        let Some(state) = self.state() else {
            return;
        };
        let mut effect = Effect::CloseWindow;

        let legacy = match action_id {
            "__legacy_on_enter__" => result.extra.get("on_enter").cloned(),
            "__legacy_on_alt_enter__" => result.extra.get("on_alt_enter").cloned(),
            _ => None,
        };
        if let Some(legacy) = legacy {
            effect = Effect::from_json(&legacy).unwrap_or(Effect::CloseWindow);
        } else if action_id == "__launch__" {
            if let Some(ext_id) = result.ext_id.clone() {
                *state.active_ext.borrow_mut() = state.service.registry().get(&ext_id);
                let trigger_id = result.trigger_id.clone().unwrap_or_default();
                state.send_request(
                    launch_trigger_event(&trigger_id),
                    std::sync::Arc::clone(callback),
                );
                return;
            }
        } else {
            let result_id = result
                .extra
                .get("__result_id__")
                .cloned()
                .unwrap_or(Json::Null);
            state.send_request(
                result_activation_event(action_id, result_id),
                std::sync::Arc::clone(callback),
            );
            return;
        }

        // Only the deprecated `legacy_activate_custom` effect is forwarded to the
        // extension rather than handled in-process.
        if let Effect::LegacyActivateCustom {
            reference,
            keep_app_open,
        } = effect
        {
            state.send_request(
                legacy_activate_custom_event(reference, keep_app_open),
                std::sync::Arc::clone(callback),
            );
            return;
        }

        callback(effect);
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::sync::{Arc, Mutex};

    use super::*;

    fn temp_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "ulauncher-rs-ext-mode-{}-{name}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_extension(root: &std::path::Path, ext_id: &str, keyword: &str, description: &str) {
        let path = root.join(ext_id);
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(
            path.join("manifest.json"),
            format!(
                r#"{{"api_version": "3", "authors": "T", "name": "{ext_id}", "icon": "icon.png",
                    "triggers": {{"t": {{"name": "Trigger", "description": "{description}", "default_keyword": "{keyword}"}}}}}}"#
            ),
        )
        .unwrap();
        std::fs::write(path.join("main.py"), "").unwrap();
    }

    /// `EffectCallback` is `Send + Sync`, so the sink is too, even though the mode
    /// itself only ever runs on the main thread.
    type Sink = Arc<Mutex<Vec<Effect>>>;

    fn new_sink() -> Sink {
        Arc::new(Mutex::new(Vec::new()))
    }

    fn record_callback(sink: Sink) -> EffectCallback {
        Arc::new(move |effect| sink.lock().unwrap().push(effect))
    }

    /// Loading timeouts are recorded instead of handed to GLib, so a test can
    /// fire them without a main loop.
    #[derive(Default)]
    struct ManualLoadingTimer {
        entries: Mutex<Vec<ManualLoadingEntry>>,
    }

    struct ManualLoadingEntry {
        cancelled: Rc<Cell<bool>>,
        func: Option<Box<dyn FnMut()>>,
    }

    struct ManualLoadingHandle {
        cancelled: Rc<Cell<bool>>,
    }

    impl LoadingTimerHandle for ManualLoadingHandle {
        fn cancel(&self) {
            self.cancelled.set(true);
        }
    }

    impl LoadingTimer for ManualLoadingTimer {
        fn schedule(&self, _delay_sec: f64, func: Box<dyn FnMut()>) -> Box<dyn LoadingTimerHandle> {
            let cancelled = Rc::new(Cell::new(false));
            self.entries.lock().unwrap().push(ManualLoadingEntry {
                cancelled: Rc::clone(&cancelled),
                func: Some(func),
            });
            Box::new(ManualLoadingHandle { cancelled })
        }
    }

    impl ManualLoadingTimer {
        /// Fire the scheduled, uncancelled timeouts.
        fn fire(&self) {
            let pending: Vec<ManualLoadingEntry> =
                std::mem::take(&mut *self.entries.lock().unwrap());
            for mut entry in pending {
                if entry.cancelled.get() {
                    continue;
                }
                if let Some(func) = entry.func.as_mut() {
                    func();
                }
            }
        }

        fn pending(&self) -> usize {
            self.entries.lock().unwrap().len()
        }
    }

    /// Lets a test keep the recorder it also handed to the mode.
    struct SharedTimer(Rc<ManualLoadingTimer>);

    impl LoadingTimer for SharedTimer {
        fn schedule(&self, delay_sec: f64, func: Box<dyn FnMut()>) -> Box<dyn LoadingTimerHandle> {
            self.0.schedule(delay_sec, func)
        }
    }

    fn mode_in(root: &std::path::Path) -> (ExtensionMode, Rc<ManualLoadingTimer>) {
        let service = Rc::new(ExtensionService::in_dir(root, false));
        let timer = Rc::new(ManualLoadingTimer::default());
        let mode = ExtensionMode::with_timer(service, Box::new(SharedTimer(Rc::clone(&timer))));
        (mode, timer)
    }

    #[test]
    fn triggers_claim_keywords_and_launch_ones_do_not() {
        let root = temp_dir("triggers");
        write_extension(
            &root.join("extensions"),
            "with.keyword",
            "kw",
            "A keyword trigger",
        );
        write_extension(
            &root.join("extensions"),
            "no.keyword",
            "",
            "A launch trigger",
        );

        let (mode, _timer) = mode_in(&root);
        let triggers = mode.get_triggers();
        assert_eq!(triggers.len(), 2);

        let keywords: Vec<&str> = triggers
            .iter()
            .map(|trigger| trigger.result().keyword.as_str())
            .collect();
        assert!(keywords.contains(&"kw"));

        let launch = triggers
            .iter()
            .find(|trigger| !trigger.result().is_keyword_trigger)
            .unwrap()
            .result()
            .clone();
        assert!(launch.searchable);
        assert_eq!(launch.ext_id.as_deref(), Some("no.keyword"));
        assert_eq!(launch.trigger_id.as_deref(), Some("t"));
        assert!(launch.actions.contains_key("__launch__"));

        // `get_triggers` repopulates the cache it just cleared.
        assert!(!mode.has_trigger_changes());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_keyword_trigger_is_a_keyword_trigger() {
        let root = temp_dir("keyword-trigger");
        write_extension(&root.join("extensions"), "some.ext", "kw", "Desc");
        let (mode, _timer) = mode_in(&root);
        let trigger = mode.get_triggers().remove(0);
        let result = trigger.result();
        assert!(result.is_keyword_trigger);
        assert_eq!(result.keyword, "kw");
        assert_eq!(result.name, "Trigger");
        assert_eq!(result.description, "Desc");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_unknown_keyword_renders_a_placeholder() {
        let root = temp_dir("unknown-keyword");
        write_extension(&root.join("extensions"), "some.ext", "kw", "");
        let (mode, _timer) = mode_in(&root);
        let effects = new_sink();
        let callback = record_callback(Arc::clone(&effects));

        // Load the cache so the keyword lookup runs, then ask for a keyword the
        // cache does not claim.
        mode.get_triggers();
        let query = Query::new(Some("other".to_string()), Some("arg".to_string()));
        mode.handle_query(&query, &callback).unwrap();
        let recorded = effects.lock().unwrap();
        match &recorded[0] {
            Effect::RenderResults(render) => {
                assert_eq!(render.results.len(), 1);
                assert_eq!(render.results[0].name, "Extension not available");
            }
            other => panic!("unexpected effect: {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_query_without_a_keyword_is_an_error() {
        let root = temp_dir("no-keyword");
        let (mode, _timer) = mode_in(&root);
        let callback = record_callback(new_sink());
        let query = Query::new(None, Some("just search".to_string()));
        let error = mode.handle_query(&query, &callback).unwrap_err();
        assert!(error.contains("only support queries with a keyword"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_inactive_extension_waits_for_its_loading_timeout() {
        let root = temp_dir("loading");
        write_extension(&root.join("extensions"), "sleepy.ext", "kw", "");
        let (mode, timer) = mode_in(&root);
        mode.get_triggers();
        let effects = new_sink();
        let callback = record_callback(Arc::clone(&effects));
        let query = Query::new(Some("kw".to_string()), Some("arg".to_string()));
        mode.handle_query(&query, &callback).unwrap();

        let state = mode.state().unwrap();
        // Nothing is running, so the callback is parked instead of answered.
        assert!(state.pending_callback.borrow().is_some());
        assert!(state.loading_timer.borrow().is_some());
        assert_eq!(state.active_id().as_deref(), Some("sleepy.ext"));
        assert_eq!(timer.pending(), 1);
        assert!(effects.lock().unwrap().is_empty());

        // The timeout resolves the wait with empty results.
        timer.fire();
        assert!(state.pending_callback.borrow().is_none());
        assert!(state.loading_timer.borrow().is_none());
        let recorded = effects.lock().unwrap();
        match &recorded[0] {
            Effect::RenderResults(render) => assert!(render.results.is_empty()),
            other => panic!("unexpected effect: {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_error_while_loading_renders_why_it_failed() {
        let root = temp_dir("loading-error");
        write_extension(&root.join("extensions"), "broken.ext", "kw", "");
        let (mode, timer) = mode_in(&root);
        mode.get_triggers();
        let effects = new_sink();
        let callback = record_callback(Arc::clone(&effects));
        let query = Query::new(Some("kw".to_string()), Some("arg".to_string()));
        mode.handle_query(&query, &callback).unwrap();

        // The listener is the same state the mode reads.
        let state = mode.state().unwrap();
        let service = Rc::clone(&state.service);
        let saved = service
            .registry()
            .get("broken.ext")
            .unwrap()
            .state()
            .save_updates(&[(
                "error",
                crate::json::parse_py(r#"{"type": "Exited", "message": "boom"}"#).unwrap(),
            )]);
        assert!(matches!(saved, Ok(true)));
        state.errored("broken.ext");

        let recorded = effects.lock().unwrap();
        match &recorded[0] {
            Effect::RenderResults(render) => {
                assert_eq!(render.results.len(), 1);
                assert!(render.results[0].name.ends_with("failed to start"));
                assert_eq!(render.results[0].description, "boom");
            }
            other => panic!("unexpected effect: {other:?}"),
        }
        // The pending timeout was cancelled rather than left to fire later.
        drop(recorded);
        timer.fire();
        assert_eq!(effects.lock().unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_error_without_a_pending_wait_drops_the_callback() {
        let root = temp_dir("error-no-wait");
        write_extension(&root.join("extensions"), "some.ext", "kw", "");
        let (mode, _timer) = mode_in(&root);
        mode.get_triggers();
        let state = mode.state().unwrap();
        *state.active_ext.borrow_mut() = state.service.registry().get("some.ext");
        *state.pending_callback.borrow_mut() = Some(record_callback(new_sink()));

        state.errored("some.ext");
        assert!(state.pending_callback.borrow().is_none());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn invalidating_the_cache_frees_the_keywords() {
        let root = temp_dir("invalidate");
        write_extension(&root.join("extensions"), "some.ext", "kw", "");
        let (mode, _timer) = mode_in(&root);
        mode.get_triggers();
        assert!(!mode.has_trigger_changes());
        mode.state().unwrap().invalidate_cache();
        assert!(mode.has_trigger_changes());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn rehydration_resolves_icons_and_keeps_result_ids() {
        let root = temp_dir("rehydrate");
        let path = root.join("extensions").join("some.ext");
        write_extension(&root.join("extensions"), "some.ext", "kw", "");
        std::fs::write(path.join("icon.png"), "").unwrap();
        let service = Rc::new(ExtensionService::in_dir(&root, false));
        let record = service.registry().get("some.ext").unwrap();

        let mut effect = crate::json::parse_py(
            r#"{"type": "effect:render_results", "results": [
                {"name": "One", "icon": "icon.png"},
                {"name": "Two", "on_enter": {"type": "effect:close_window"}},
                "not a dict"
            ]}"#,
        )
        .unwrap();
        ExtensionModeState::rehydrate_results(&record, &mut effect);

        let results = effect.get("results").unwrap().as_array().unwrap();
        // The malformed entry is dropped.
        assert_eq!(results.len(), 2);
        let first = Result::result_from_json(&results[0]).unwrap();
        assert_eq!(first.name, "One");
        // The bundled icon is resolved against the extension's directory.
        assert_eq!(first.icon, path.join("icon.png").to_string_lossy());
        assert_eq!(first.extra.get("__result_id__"), Some(&Json::Int(0)));
        let second = Result::result_from_json(&results[1]).unwrap();
        assert_eq!(second.extra.get("__result_id__"), Some(&Json::Int(1)));
        // A legacy `on_enter` becomes an action.
        assert!(second.actions.contains_key("__legacy_on_enter__"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn both_legacy_actions_are_kept() {
        let root = temp_dir("legacy-actions");
        write_extension(&root.join("extensions"), "some.ext", "kw", "");
        let service = Rc::new(ExtensionService::in_dir(&root, false));
        let record = service.registry().get("some.ext").unwrap();

        let mut effect = crate::json::parse_py(
            r#"{"type": "effect:render_results", "results": [
                {"name": "Both",
                 "on_enter": {"type": "effect:close_window"},
                 "on_alt_enter": {"type": "effect:do_nothing"}}
            ]}"#,
        )
        .unwrap();
        ExtensionModeState::rehydrate_results(&record, &mut effect);
        let results = effect.get("results").unwrap().as_array().unwrap();
        let result = Result::result_from_json(&results[0]).unwrap();
        assert!(result.actions.contains_key("__legacy_on_enter__"));
        assert!(result.actions.contains_key("__legacy_on_alt_enter__"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn nested_legacy_run_many_results_are_rehydrated() {
        let root = temp_dir("run-many");
        write_extension(&root.join("extensions"), "some.ext", "kw", "");
        let service = Rc::new(ExtensionService::in_dir(&root, false));
        let record = service.registry().get("some.ext").unwrap();

        let mut effect = crate::json::parse_py(
            r#"{"type": "effect:legacy_run_many", "effects": [
                {"type": "effect:render_results", "results": [{"name": "Nested"}]}
            ]}"#,
        )
        .unwrap();
        ExtensionModeState::rehydrate_results(&record, &mut effect);
        let nested = effect.get("effects").unwrap().as_array().unwrap();
        let results = nested[0].get("results").unwrap().as_array().unwrap();
        let result = Result::result_from_json(&results[0]).unwrap();
        assert_eq!(result.name, "Nested");
        assert_eq!(result.extra.get("__result_id__"), Some(&Json::Int(0)));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_response_is_ignored_once_the_callback_is_gone() {
        let root = temp_dir("stale-response");
        let (mode, _timer) = mode_in(&root);
        let state = mode.state().unwrap();
        let effects = new_sink();
        *state.pending_callback.borrow_mut() = Some(record_callback(Arc::clone(&effects)));
        *state.active_ext.borrow_mut() = None;

        let response = crate::json::parse_py(
            r#"{"name": "response", "request_id": 1, "response": {"effect": {"type": "effect:close_window"}}}"#,
        )
        .unwrap();
        state.handle_message_impl("some.ext", &response);
        // Without an active extension the response is refused, not applied.
        assert!(effects.lock().unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_response_with_an_old_request_id_is_ignored() {
        let root = temp_dir("old-request");
        write_extension(&root.join("extensions"), "some.ext", "kw", "");
        let (mode, _timer) = mode_in(&root);
        mode.get_triggers();
        let state = mode.state().unwrap();
        *state.active_ext.borrow_mut() = state.service.registry().get("some.ext");
        state.request_id.set(2);

        let effects = new_sink();
        *state.pending_callback.borrow_mut() = Some(record_callback(Arc::clone(&effects)));
        let response = crate::json::parse_py(
            r#"{"name": "response", "request_id": 1, "response": {"effect": {"type": "effect:close_window"}}}"#,
        )
        .unwrap();
        state.handle_message_impl("some.ext", &response);
        assert!(effects.lock().unwrap().is_empty());
        assert!(state.pending_callback.borrow().is_some());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_malformed_response_is_refused() {
        let root = temp_dir("malformed-response");
        write_extension(&root.join("extensions"), "some.ext", "kw", "");
        let (mode, _timer) = mode_in(&root);
        mode.get_triggers();
        let state = mode.state().unwrap();
        *state.active_ext.borrow_mut() = state.service.registry().get("some.ext");
        let effects = new_sink();
        *state.pending_callback.borrow_mut() = Some(record_callback(Arc::clone(&effects)));

        // `request_id` as a string and an unknown effect type are both rejected
        // before the callback is consulted.
        for message in [
            r#"{"name": "response", "request_id": "1", "response": {"effect": {"type": "effect:close_window"}}}"#,
            r#"{"name": "response", "request_id": 1, "response": {"effect": {"type": "effect:nope"}}}"#,
            r#"{"name": "response", "request_id": 1, "response": {}}"#,
        ] {
            let response = crate::json::parse_py(message).unwrap();
            state.handle_message_impl("some.ext", &response);
        }
        assert!(effects.lock().unwrap().is_empty());
        assert!(state.pending_callback.borrow().is_some());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_streamed_render_keeps_the_callback_alive() {
        let root = temp_dir("streamed");
        write_extension(&root.join("extensions"), "some.ext", "kw", "");
        let (mode, _timer) = mode_in(&root);
        mode.get_triggers();
        let state = mode.state().unwrap();
        *state.active_ext.borrow_mut() = state.service.registry().get("some.ext");
        state.request_id.set(1);
        let effects = new_sink();
        *state.pending_callback.borrow_mut() = Some(record_callback(Arc::clone(&effects)));

        let batch = crate::json::parse_py(
            r#"{"name": "response", "request_id": 1, "response": {"effect": {
                "type": "effect:render_results", "results": [{"name": "Batch"}], "final": false
            }}}"#,
        )
        .unwrap();
        state.handle_message_impl("some.ext", &batch);
        assert_eq!(effects.lock().unwrap().len(), 1);
        assert!(state.pending_callback.borrow().is_some());

        // A terminal batch releases it.
        let last = crate::json::parse_py(
            r#"{"name": "response", "request_id": 1, "response": {"effect": {
                "type": "effect:render_results", "results": [{"name": "Last"}]
            }}}"#,
        )
        .unwrap();
        state.handle_message_impl("some.ext", &last);
        assert_eq!(effects.lock().unwrap().len(), 2);
        assert!(state.pending_callback.borrow().is_none());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_closing_effect_runs_before_the_window_closes() {
        let root = temp_dir("keep-app-open");
        write_extension(&root.join("extensions"), "some.ext", "kw", "");
        let (mode, _timer) = mode_in(&root);
        mode.get_triggers();
        let state = mode.state().unwrap();
        *state.active_ext.borrow_mut() = state.service.registry().get("some.ext");
        state.request_id.set(1);
        let effects = new_sink();
        *state.pending_callback.borrow_mut() = Some(record_callback(Arc::clone(&effects)));

        // `legacy_activate_custom` is forwarded when `keep_app_open` is set, so
        // the response must not turn into a plain close.
        let response = crate::json::parse_py(
            r#"{"name": "response", "request_id": 1, "response": {
                "keep_app_open": true,
                "effect": {"type": "effect:open", "path": "/tmp"}
            }}"#,
        )
        .unwrap();
        state.handle_message_impl("some.ext", &response);
        let recorded = effects.lock().unwrap();
        assert!(matches!(recorded[0], Effect::Open(_)));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_notify_message_needs_a_body_and_an_id() {
        let root = temp_dir("notify");
        write_extension(&root.join("extensions"), "some.ext", "kw", "");
        let (mode, _timer) = mode_in(&root);
        let state = mode.state().unwrap();
        let notifications = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&notifications);
        // The global event bus is shared with other tests, so this listener only
        // records what its own extension could have sent.
        EventBus::new().on("app:show_notification", move |payload| {
            sink.lock().unwrap().push(payload.clone())
        });

        let malformed = crate::json::parse_py(r#"{"name": "notify", "body": "hi"}"#).unwrap();
        state.handle_message_impl("some.ext", &malformed);
        assert!(notifications.lock().unwrap().is_empty());

        let valid =
            crate::json::parse_py(r#"{"name": "notify", "body": "hi", "notification_id": "abc"}"#)
                .unwrap();
        state.handle_message_impl("some.ext", &valid);
        let recorded = notifications.lock().unwrap();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0][0], Json::Str("ext-some.ext-abc".to_string()));
        assert_eq!(recorded[0][2], Json::Str("hi".to_string()));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn request_events_match_the_wire_format() {
        assert_eq!(
            input_trigger_event(None, "t"),
            crate::json::parse_py(r#"{"type": "event:input_trigger", "args": [null, "t"]}"#)
                .unwrap()
        );
        assert_eq!(
            input_trigger_event(Some("text"), "t"),
            crate::json::parse_py(r#"{"type": "event:input_trigger", "args": ["text", "t"]}"#)
                .unwrap()
        );
        assert_eq!(
            launch_trigger_event("t"),
            crate::json::parse_py(r#"{"type": "event:launch_trigger", "args": ["t"]}"#).unwrap()
        );
        // The id keeps its numeric type: the extension looks it up in a dict
        // keyed by int.
        assert_eq!(
            result_activation_event("open", Json::Int(3)),
            crate::json::parse_py(r#"{"type": "event:result_activation", "args": ["open", 3]}"#)
                .unwrap()
        );
        assert_eq!(
            legacy_activate_custom_event(9, false),
            crate::json::parse_py(
                r#"{"type": "event:legacy_activate_custom", "ref": 9, "keep_app_open": false}"#
            )
            .unwrap()
        );
    }

    #[test]
    fn the_result_id_stays_numeric_on_the_wire() {
        // The extension keys its cache with an `int`, so the id must not be
        // stringified anywhere between rehydration and the outgoing message.
        let wire = crate::json::dumps_compact(&result_activation_event("open", Json::Int(1)));
        let round_tripped = crate::json::parse_py(&wire).unwrap();
        let args = round_tripped.get("args").and_then(Json::as_array).unwrap();
        assert_eq!(args[0], Json::Str("open".to_string()));
        assert_eq!(args[1], Json::Int(1));
    }

    #[test]
    fn an_unknown_message_namespace_is_ignored() {
        let root = temp_dir("unknown-message");
        let (mode, _timer) = mode_in(&root);
        let state = mode.state().unwrap();
        // No panic, no effect: the warning is the whole behavior.
        state.handle_message_impl(
            "some.ext",
            &crate::json::parse_py(r#"{"name": "wat"}"#).unwrap(),
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}
