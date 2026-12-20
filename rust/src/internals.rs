//! Shared result/query/effect types and the streaming result buffer, mirroring:
//! - `ulauncher/internals/query.py`
//! - `ulauncher/internals/result.py`
//! - `ulauncher/internals/effects.py`
//! - `ulauncher/internals/effect_utils.py`
//! - `ulauncher/internals/result_buffer.py`
//! - `ulauncher/internals/results_update.py`

use std::fmt;
use std::result::Result as StdResult;
use std::sync::Arc;

use indexmap::IndexMap;

use crate::data::ConfError;
use crate::fuzzy;
use crate::json::Json;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Query {
    pub keyword: Option<String>,
    /// `None` when nothing follows the keyword, `Some("")` when only a space follows.
    pub argument: Option<String>,
}

impl Query {
    pub fn new(keyword: Option<String>, argument: Option<String>) -> Self {
        Self { keyword, argument }
    }

    pub fn from_strs(keyword: Option<&str>, argument: Option<&str>) -> Self {
        Self {
            keyword: keyword.map(str::to_string),
            argument: argument.map(str::to_string),
        }
    }

    pub fn is_active(&self) -> bool {
        self.argument.is_some()
    }

    pub fn query_str(&self) -> String {
        self.to_string()
    }
}

impl fmt::Display for Query {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(keyword) = &self.keyword {
            if !keyword.is_empty() {
                if let Some(argument) = &self.argument {
                    return write!(f, "{keyword} {argument}");
                }
                return f.write_str(keyword);
            }
        }
        if let Some(argument) = &self.argument {
            return f.write_str(argument);
        }
        if let Some(keyword) = &self.keyword {
            return f.write_str(keyword);
        }
        Ok(())
    }
}

impl From<&str> for Query {
    fn from(value: &str) -> Self {
        Query::new(None, Some(value.to_string()))
    }
}

/// Index of a mode in the core's mode list.
///
/// Python keeps the producing mode in a `WeakKeyDictionary` keyed by result
/// identity; results here are values, so the tag travels with the result instead
/// and is never serialized.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct ModeId(pub usize);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionDef {
    pub name: String,
    pub icon: Option<String>,
}

impl ActionDef {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            icon: None,
        }
    }

    pub fn with_icon(name: impl Into<String>, icon: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            icon: Some(icon.into()),
        }
    }

    pub fn to_json(&self) -> Json {
        let mut map = IndexMap::new();
        map.insert("name".to_string(), Json::Str(self.name.clone()));
        if let Some(icon) = &self.icon {
            map.insert("icon".to_string(), Json::Str(icon.clone()));
        }
        Json::Object(map)
    }

    pub fn from_json(value: &Json) -> Option<Self> {
        let object = value.as_object()?;
        let name = object.get("name").and_then(Json::as_str)?.to_string();
        let icon = object
            .get("icon")
            .and_then(Json::as_str)
            .map(str::to_string);
        Some(Self { name, icon })
    }
}

pub type Actions = IndexMap<String, ActionDef>;

#[derive(Debug, Clone, PartialEq)]
pub struct Result {
    pub compact: bool,
    pub wrap: bool,
    pub highlightable: bool,
    pub searchable: bool,
    pub name: String,
    pub description: String,
    pub keyword: String,
    pub icon: String,
    pub actions: Actions,
    pub result: Option<String>,
    pub completion: Option<String>,
    pub action_id: Option<String>,
    pub parent_result: Option<Box<Result>>,
    pub app_id: Option<String>,
    pub path: Option<String>,
    pub is_default_search: bool,
    pub run_without_argument: bool,
    pub cmd: Option<String>,
    pub ext_id: Option<String>,
    pub trigger_id: Option<String>,
    /// Raw JSON for extension-specific fields (unknown keys round-trip).
    pub extra: IndexMap<String, Json>,
    /// Mode that produced this result, so the core can route activation back to
    /// it. Not serialized.
    pub mode_id: Option<ModeId>,
    /// `KeywordTrigger` marker: activating it sets the query instead of running an
    /// action. Not serialized.
    pub is_keyword_trigger: bool,
}

impl Default for Result {
    fn default() -> Self {
        Self {
            compact: false,
            wrap: false,
            highlightable: false,
            searchable: false,
            name: String::new(),
            description: String::new(),
            keyword: String::new(),
            icon: String::new(),
            actions: Actions::new(),
            result: None,
            completion: None,
            action_id: None,
            parent_result: None,
            app_id: None,
            path: None,
            is_default_search: false,
            run_without_argument: false,
            cmd: None,
            ext_id: None,
            trigger_id: None,
            extra: IndexMap::new(),
            mode_id: None,
            is_keyword_trigger: false,
        }
    }
}

impl Result {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            ..Self::default()
        }
    }

    pub fn get_highlightable_input(&self, query_str: &str) -> String {
        query_str.to_string()
    }

    pub fn get_searchable_fields(&self) -> Vec<(String, f64)> {
        vec![(self.name.clone(), 1.0), (self.description.clone(), 0.8)]
    }

    pub fn search_score(&self, query_str: &str) -> f64 {
        if !self.searchable {
            return 0.0;
        }
        self.get_searchable_fields()
            .iter()
            .map(|(field, weight)| fuzzy::get_score(query_str, field) * weight)
            .fold(0.0_f64, f64::max)
    }

    /// `ActionResult` for one entry of a parent result's actions, mirroring
    /// `UlauncherCore._get_action_results`.
    pub fn action_result(action_id: &str, action: &ActionDef, parent: &Result) -> Self {
        Self {
            name: action.name.clone(),
            icon: action.icon.clone().unwrap_or_else(|| parent.icon.clone()),
            action_id: Some(action_id.to_string()),
            compact: true,
            parent_result: Some(Box::new(parent.clone())),
            ..Self::default()
        }
    }

    /// `KeywordTrigger(**fields)`: searchable, and activating it sets the query
    /// instead of running an action.
    pub fn keyword_trigger(fields: Result) -> Self {
        Self {
            searchable: true,
            is_keyword_trigger: true,
            ..fields
        }
    }

    /// Whether this is an `ActionResult` with both an action id and a parent.
    pub fn is_action_result(&self) -> bool {
        self.parent_result.is_some()
            && self
                .action_id
                .as_deref()
                .is_some_and(|action_id| !action_id.is_empty())
    }

    pub fn to_json(&self) -> Json {
        let mut map = IndexMap::new();
        if self.compact {
            map.insert("compact".to_string(), Json::Bool(true));
        }
        if self.wrap {
            map.insert("wrap".to_string(), Json::Bool(true));
        }
        if self.highlightable {
            map.insert("highlightable".to_string(), Json::Bool(true));
        }
        if self.searchable {
            map.insert("searchable".to_string(), Json::Bool(true));
        }
        map.insert("name".to_string(), Json::Str(self.name.clone()));
        if !self.description.is_empty() {
            map.insert(
                "description".to_string(),
                Json::Str(self.description.clone()),
            );
        }
        if !self.keyword.is_empty() {
            map.insert("keyword".to_string(), Json::Str(self.keyword.clone()));
        }
        if !self.icon.is_empty() {
            map.insert("icon".to_string(), Json::Str(self.icon.clone()));
        }
        if !self.actions.is_empty() {
            let mut actions = IndexMap::new();
            for (action_id, action) in &self.actions {
                actions.insert(action_id.clone(), action.to_json());
            }
            map.insert("actions".to_string(), Json::Object(actions));
        }
        if let Some(result) = &self.result {
            map.insert("result".to_string(), Json::Str(result.clone()));
        }
        if let Some(completion) = &self.completion {
            map.insert("completion".to_string(), Json::Str(completion.clone()));
        }
        if let Some(action_id) = &self.action_id {
            map.insert("action_id".to_string(), Json::Str(action_id.clone()));
        }
        if let Some(app_id) = &self.app_id {
            map.insert("app_id".to_string(), Json::Str(app_id.clone()));
        }
        if let Some(path) = &self.path {
            map.insert("path".to_string(), Json::Str(path.clone()));
        }
        if self.is_default_search {
            map.insert("is_default_search".to_string(), Json::Bool(true));
        }
        if self.run_without_argument {
            map.insert("run_without_argument".to_string(), Json::Bool(true));
        }
        if let Some(cmd) = &self.cmd {
            map.insert("cmd".to_string(), Json::Str(cmd.clone()));
        }
        if let Some(ext_id) = &self.ext_id {
            map.insert("ext_id".to_string(), Json::Str(ext_id.clone()));
        }
        if let Some(trigger_id) = &self.trigger_id {
            map.insert("trigger_id".to_string(), Json::Str(trigger_id.clone()));
        }
        for (key, value) in &self.extra {
            map.entry(key.clone()).or_insert_with(|| value.clone());
        }
        Json::Object(map)
    }

    pub fn result_from_json(value: &Json) -> StdResult<Self, ConfError> {
        let object = value.as_object().ok_or_else(|| {
            ConfError::Convert(format!("expected an object, got {}", value.type_name()))
        })?;
        let mut result = Result::default();
        for (key, value) in object {
            match key.as_str() {
                "compact" => result.compact = crate::data::py_truthy(value),
                "wrap" => result.wrap = crate::data::py_truthy(value),
                "highlightable" => result.highlightable = crate::data::py_truthy(value),
                "searchable" => result.searchable = crate::data::py_truthy(value),
                "name" => result.name = crate::data::py_str(value),
                "description" => result.description = crate::data::py_str(value),
                "keyword" => result.keyword = crate::data::py_str(value),
                "icon" => result.icon = crate::data::py_str(value),
                "actions" => {
                    if let Some(actions) = value.as_object() {
                        for (action_id, action) in actions {
                            if let Some(parsed) = ActionDef::from_json(action) {
                                result.actions.insert(action_id.clone(), parsed);
                            }
                        }
                    }
                }
                "result" => result.result = Some(crate::data::py_str(value)),
                "completion" => result.completion = Some(crate::data::py_str(value)),
                "action_id" => result.action_id = Some(crate::data::py_str(value)),
                "parent_result" => {
                    if !value.is_null() {
                        result.parent_result = Some(Box::new(Self::result_from_json(value)?));
                    }
                }
                "app_id" => result.app_id = Some(crate::data::py_str(value)),
                "path" => result.path = Some(crate::data::py_str(value)),
                "is_default_search" => result.is_default_search = crate::data::py_truthy(value),
                "run_without_argument" => {
                    result.run_without_argument = crate::data::py_truthy(value)
                }
                "cmd" => result.cmd = Some(crate::data::py_str(value)),
                "ext_id" => result.ext_id = Some(crate::data::py_str(value)),
                "trigger_id" => result.trigger_id = Some(crate::data::py_str(value)),
                other => {
                    result.extra.insert(other.to_string(), value.clone());
                }
            }
        }
        Ok(result)
    }

    /// Build a result from a Python-side extension result dict, keeping unknown
    /// fields in `extra` and normalizing actions.
    pub fn from_json_lenient(value: &Json) -> StdResult<Self, ConfError> {
        Self::result_from_json(value)
    }
}

/// Marker for results that activate a keyword trigger rather than running an action.
#[derive(Debug, Clone, PartialEq)]
pub struct KeywordTrigger {
    pub result: Result,
}

impl KeywordTrigger {
    pub fn new(result: Result) -> Self {
        Self {
            result: Result::keyword_trigger(result),
        }
    }

    pub fn keyword(&self) -> &str {
        &self.result.keyword
    }

    pub fn name(&self) -> &str {
        &self.result.name
    }

    pub fn description(&self) -> &str {
        &self.result.description
    }

    pub fn search_score(&self, query_str: &str) -> f64 {
        self.result.search_score(query_str)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EffectType {
    DoNothing,
    CloseWindow,
    SetQuery,
    RenderResults,
    Open,
    LegacyCopy,
    LegacyRunScript,
    LegacyRunMany,
    LegacyActivateCustom,
}

impl EffectType {
    pub fn as_str(&self) -> &'static str {
        match self {
            EffectType::DoNothing => "effect:do_nothing",
            EffectType::CloseWindow => "effect:close_window",
            EffectType::SetQuery => "effect:set_query",
            EffectType::RenderResults => "effect:render_results",
            EffectType::Open => "effect:open",
            EffectType::LegacyCopy => "effect:legacy_copy",
            EffectType::LegacyRunScript => "effect:legacy_run_script",
            EffectType::LegacyRunMany => "effect:legacy_run_many",
            EffectType::LegacyActivateCustom => "effect:legacy_activate_custom",
        }
    }

    pub fn from_str(value: &str) -> Option<Self> {
        Some(match value {
            "effect:do_nothing" => EffectType::DoNothing,
            "effect:close_window" => EffectType::CloseWindow,
            "effect:set_query" => EffectType::SetQuery,
            "effect:render_results" => EffectType::RenderResults,
            "effect:open" => EffectType::Open,
            "effect:legacy_copy" => EffectType::LegacyCopy,
            "effect:legacy_run_script" => EffectType::LegacyRunScript,
            "effect:legacy_run_many" => EffectType::LegacyRunMany,
            "effect:legacy_activate_custom" => EffectType::LegacyActivateCustom,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct RenderResults {
    pub results: Vec<Result>,
    pub append: bool,
    pub final_batch: bool,
}

impl RenderResults {
    pub fn new(results: Vec<Result>) -> Self {
        Self {
            results,
            append: false,
            final_batch: true,
        }
    }

    pub fn with_flags(results: Vec<Result>, append: bool, final_batch: bool) -> Self {
        Self {
            results,
            append,
            final_batch,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    DoNothing,
    CloseWindow,
    SetQuery(String),
    RenderResults(RenderResults),
    Open(String),
    LegacyCopy(String),
    LegacyRunScript(Vec<String>),
    LegacyRunMany(Vec<Effect>),
    LegacyActivateCustom { reference: i64, keep_app_open: bool },
}

impl Effect {
    pub fn effect_type(&self) -> EffectType {
        match self {
            Effect::DoNothing => EffectType::DoNothing,
            Effect::CloseWindow => EffectType::CloseWindow,
            Effect::SetQuery(_) => EffectType::SetQuery,
            Effect::RenderResults(_) => EffectType::RenderResults,
            Effect::Open(_) => EffectType::Open,
            Effect::LegacyCopy(_) => EffectType::LegacyCopy,
            Effect::LegacyRunScript(_) => EffectType::LegacyRunScript,
            Effect::LegacyRunMany(_) => EffectType::LegacyRunMany,
            Effect::LegacyActivateCustom { .. } => EffectType::LegacyActivateCustom,
        }
    }

    pub fn to_json(&self) -> Json {
        let mut map = IndexMap::new();
        map.insert(
            "type".to_string(),
            Json::Str(self.effect_type().as_str().to_string()),
        );
        match self {
            Effect::DoNothing | Effect::CloseWindow => {}
            Effect::SetQuery(query) => {
                map.insert("query".to_string(), Json::Str(query.clone()));
            }
            Effect::RenderResults(render) => {
                map.insert(
                    "results".to_string(),
                    Json::Array(render.results.iter().map(Result::to_json).collect()),
                );
                map.insert("append".to_string(), Json::Bool(render.append));
                map.insert("final".to_string(), Json::Bool(render.final_batch));
            }
            Effect::Open(path) => {
                map.insert("path".to_string(), Json::Str(path.clone()));
            }
            Effect::LegacyCopy(text) => {
                map.insert("text".to_string(), Json::Str(text.clone()));
            }
            Effect::LegacyRunScript(args) => {
                map.insert(
                    "args".to_string(),
                    Json::Array(args.iter().cloned().map(Json::Str).collect()),
                );
            }
            Effect::LegacyRunMany(effects) => {
                map.insert(
                    "effects".to_string(),
                    Json::Array(effects.iter().map(Effect::to_json).collect()),
                );
            }
            Effect::LegacyActivateCustom {
                reference,
                keep_app_open,
            } => {
                map.insert("ref".to_string(), Json::Int(*reference as i128));
                map.insert("keep_app_open".to_string(), Json::Bool(*keep_app_open));
            }
        }
        Json::Object(map)
    }

    pub fn from_json(value: &Json) -> Option<Self> {
        let object = value.as_object()?;
        let effect_type = object.get("type").and_then(Json::as_str)?;
        match EffectType::from_str(effect_type)? {
            EffectType::DoNothing => Some(Effect::DoNothing),
            EffectType::CloseWindow => Some(Effect::CloseWindow),
            EffectType::SetQuery => Some(Effect::SetQuery(
                object.get("query").and_then(Json::as_str)?.to_string(),
            )),
            EffectType::RenderResults => {
                let results_json = object.get("results")?.as_array()?;
                let mut results = Vec::with_capacity(results_json.len());
                for item in results_json {
                    results.push(Result::result_from_json(item).ok()?);
                }
                let append = object
                    .get("append")
                    .map(crate::data::py_truthy)
                    .unwrap_or(false);
                let final_batch = object
                    .get("final")
                    .map(crate::data::py_truthy)
                    .unwrap_or(true);
                Some(Effect::RenderResults(RenderResults {
                    results,
                    append,
                    final_batch,
                }))
            }
            EffectType::Open => Some(Effect::Open(
                object.get("path").and_then(Json::as_str)?.to_string(),
            )),
            EffectType::LegacyCopy => Some(Effect::LegacyCopy(
                object.get("text").and_then(Json::as_str)?.to_string(),
            )),
            EffectType::LegacyRunScript => {
                let args = object.get("args")?.as_array()?;
                let mut parsed = Vec::with_capacity(args.len());
                for arg in args {
                    parsed.push(crate::data::py_str(arg));
                }
                Some(Effect::LegacyRunScript(parsed))
            }
            EffectType::LegacyRunMany => {
                let effects = object.get("effects")?.as_array()?;
                let mut parsed = Vec::with_capacity(effects.len());
                for effect in effects {
                    parsed.push(Effect::from_json(effect)?);
                }
                Some(Effect::LegacyRunMany(parsed))
            }
            EffectType::LegacyActivateCustom => Some(Effect::LegacyActivateCustom {
                reference: object.get("ref").and_then(Json::as_i64)?,
                keep_app_open: object
                    .get("keep_app_open")
                    .map(crate::data::py_truthy)
                    .unwrap_or(false),
            }),
        }
    }
}

pub fn do_nothing() -> Effect {
    Effect::DoNothing
}

pub fn close_window() -> Effect {
    Effect::CloseWindow
}

pub fn set_query(query: impl Into<String>) -> Effect {
    Effect::SetQuery(query.into())
}

pub fn render_results(results: Vec<Result>) -> Effect {
    Effect::RenderResults(RenderResults::new(results))
}

pub fn render_results_with_flags(results: Vec<Result>, append: bool, final_batch: bool) -> Effect {
    Effect::RenderResults(RenderResults::with_flags(results, append, final_batch))
}

pub fn open_effect(path: impl Into<String>) -> StdResult<Effect, ConfError> {
    let path = path.into();
    if path.is_empty() {
        return Err(ConfError::Convert(
            "Open argument cannot be empty".to_string(),
        ));
    }
    Ok(Effect::Open(path))
}

const VALID_EFFECT_TYPES: &[&str] = &[
    "effect:do_nothing",
    "effect:close_window",
    "effect:set_query",
    "effect:render_results",
    "effect:open",
    "effect:legacy_copy",
    "effect:legacy_run_script",
    "effect:legacy_run_many",
    "effect:legacy_activate_custom",
];

fn required_effect_fields(effect_type: &str) -> &'static [&'static str] {
    match effect_type {
        "effect:set_query" => &["query"],
        "effect:render_results" => &["results"],
        "effect:open" => &["path"],
        "effect:legacy_copy" => &["text"],
        "effect:legacy_run_script" => &["args"],
        "effect:legacy_run_many" => &["effects"],
        "effect:legacy_activate_custom" => &["ref", "keep_app_open"],
        _ => &[],
    }
}

/// Mirrors `effect_utils.is_effect_message`.
pub fn is_effect_message(value: &Json) -> bool {
    let Some(object) = value.as_object() else {
        return false;
    };
    let Some(effect_type) = object.get("type").and_then(Json::as_str) else {
        return false;
    };
    if !VALID_EFFECT_TYPES.contains(&effect_type) {
        return false;
    }
    required_effect_fields(effect_type)
        .iter()
        .all(|field| object.contains_key(*field))
}

/// Mirrors `effect_utils.should_close`.
pub fn should_close(effect: &Effect) -> bool {
    match effect {
        Effect::DoNothing | Effect::SetQuery(_) | Effect::RenderResults(_) => false,
        Effect::LegacyRunMany(effects) => effects.iter().all(should_close),
        _ => true,
    }
}

/// Mirrors `effect_utils.is_valid_input_effect`.
pub fn is_valid_input_effect(effect: &Effect) -> bool {
    match effect {
        Effect::LegacyRunMany(effects) => effects.iter().all(is_valid_input_effect),
        Effect::RenderResults(_) => true,
        Effect::DoNothing => true,
        _ => false,
    }
}

pub fn is_valid_input_effect_json(value: &Json) -> bool {
    let Some(object) = value.as_object() else {
        return false;
    };
    let Some(effect_type) = object.get("type").and_then(Json::as_str) else {
        return false;
    };
    if effect_type == "effect:legacy_run_many" {
        let Some(effects) = object.get("effects").and_then(Json::as_array) else {
            return false;
        };
        return effects
            .iter()
            .all(|effect| is_effect_message(effect) && is_valid_input_effect_json(effect));
    }
    if effect_type == "effect:render_results" {
        return object
            .get("results")
            .is_some_and(|value| value.as_array().is_some());
    }
    effect_type == "effect:do_nothing"
}

/// Emit callback used by `ResultBuffer`: `(results, append)`.
pub type EmitResults = Arc<dyn Fn(Vec<Result>, bool) + Send + Sync>;

pub trait TimerScheduler: Send + Sync {
    /// Schedule `func` after `delay_sec` and return a cancellation handle.
    fn timer(
        &self,
        delay_sec: f64,
        func: Box<dyn FnOnce() + Send + 'static>,
    ) -> Box<dyn TimerHandle>;
}

pub trait TimerHandle: Send + Sync {
    fn cancel(&self);
}

struct BufferState {
    buffer: Option<Vec<Result>>,
    painted: bool,
    is_appending: bool,
    timer: Option<Box<dyn TimerHandle>>,
    emit: Option<EmitResults>,
}

impl Default for BufferState {
    fn default() -> Self {
        Self {
            buffer: None,
            painted: false,
            is_appending: false,
            timer: None,
            emit: None,
        }
    }
}

/// In-flight stream of result batches for a query, mirroring `ResultBuffer`.
#[derive(Clone, Default)]
pub struct ResultBuffer {
    state: Arc<std::sync::Mutex<BufferState>>,
}

impl ResultBuffer {
    pub const RENDER_THROTTLE: f64 = 0.05;

    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&self) {
        let mut state = self.state.lock().unwrap();
        if let Some(timer) = state.timer.take() {
            timer.cancel();
        }
        state.buffer = None;
        state.painted = false;
        state.is_appending = false;
        state.emit = None;
    }

    pub fn enqueue(
        &self,
        effect: &RenderResults,
        emit: EmitResults,
        scheduler: &dyn TimerScheduler,
    ) {
        let mut state = self.state.lock().unwrap();
        state.emit = Some(emit);
        if effect.append && state.buffer.is_some() {
            state
                .buffer
                .as_mut()
                .unwrap()
                .extend(effect.results.iter().cloned());
        } else {
            state.buffer = Some(effect.results.clone());
            state.is_appending = effect.append;
        }

        if effect.final_batch {
            drop(state);
            self.paint();
        } else if state.timer.is_none() {
            let weak = Arc::downgrade(&self.state);
            let handle = scheduler.timer(
                Self::RENDER_THROTTLE,
                Box::new(move || {
                    let Some(state) = weak.upgrade() else {
                        return;
                    };
                    let should_paint = {
                        let mut guard = state.lock().unwrap();
                        if guard.timer.is_some() {
                            guard.timer = None;
                            true
                        } else {
                            false
                        }
                    };
                    if should_paint {
                        ResultBuffer { state }.paint();
                    }
                }),
            );
            state.timer = Some(handle);
        }
    }

    fn paint(&self) {
        let mut state = self.state.lock().unwrap();
        let Some(emit) = state.emit.clone() else {
            return;
        };
        let Some(results) = state.buffer.clone() else {
            return;
        };
        let append = state.painted && state.is_appending;
        if let Some(timer) = state.timer.take() {
            timer.cancel();
        }
        state.buffer = None;
        state.painted = false;
        state.is_appending = false;
        state.emit = None;
        state.painted = true;
        drop(state);
        emit(results, append);
    }
}

/// Snapshot of what the results view should render, mirroring `ResultsUpdate`.
#[derive(Debug, Clone, PartialEq)]
pub struct ResultsUpdate {
    pub results: Vec<Result>,
    pub query: Query,
    pub selected_name: Option<String>,
    pub append: bool,
}

impl ResultsUpdate {
    pub fn new(
        results: Vec<Result>,
        query: Query,
        selected_name: Option<String>,
        append: bool,
    ) -> Self {
        Self {
            results,
            query,
            selected_name,
            append,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_display_and_active() {
        assert_eq!(
            Query::from_strs(Some("kw"), Some("arg")).to_string(),
            "kw arg"
        );
        assert_eq!(Query::from_strs(Some("kw"), None).to_string(), "kw");
        assert_eq!(Query::from_strs(None, Some("arg")).to_string(), "arg");
        assert_eq!(Query::from_strs(None, None).to_string(), "");
        assert_eq!(Query::from_strs(Some("kw"), Some("")).to_string(), "kw ");
        assert!(Query::from_strs(Some("kw"), Some("arg")).is_active());
        assert!(Query::from_strs(Some("kw"), Some("")).is_active());
        assert!(!Query::from_strs(Some("kw"), None).is_active());
    }

    #[test]
    fn empty_search_fields_score_zero() {
        let mut result = Result::new("");
        result.searchable = true;
        assert_eq!(result.search_score("fire"), 0.0);
    }

    #[test]
    fn effect_validation_and_close_semantics() {
        assert!(!is_effect_message(&Json::Str(
            "effect:do_nothing".to_string()
        )));
        assert!(!is_effect_message(&Json::from("effect:bogus")));
        assert!(!is_effect_message(&Json::object()));

        let cases = [
            r#"{"type": "effect:do_nothing"}"#,
            r#"{"type": "effect:set_query", "query": "hello"}"#,
            r#"{"type": "effect:render_results", "results": []}"#,
            r#"{"type": "effect:open", "path": "/path/to/file"}"#,
            r#"{"type": "effect:legacy_copy", "text": "hi"}"#,
            r#"{"type": "effect:legacy_run_script", "args": ["script", ""]}"#,
            r#"{"type": "effect:legacy_run_many", "effects": []}"#,
            r#"{"type": "effect:legacy_activate_custom", "ref": 1, "keep_app_open": false}"#,
        ];
        for case in cases {
            let parsed = super::super::json::parse_py(case).unwrap();
            assert!(is_effect_message(&parsed));
            if let Some(object) = parsed.as_object() {
                for field in object.keys() {
                    if field == "type" {
                        continue;
                    }
                    let mut without = object.clone();
                    without.shift_remove(field);
                    assert!(!is_effect_message(&Json::Object(without)));
                }
            }
        }
    }

    #[test]
    fn should_close_matches_python() {
        assert!(!should_close(&render_results(vec![])));
        assert!(!should_close(&set_query("test query")));
        assert!(!should_close(&do_nothing()));
        assert!(should_close(&close_window()));
        assert!(should_close(&open_effect("/path/to/file").unwrap()));
        assert!(should_close(&Effect::LegacyRunMany(vec![
            open_effect("/a").unwrap(),
            close_window()
        ])));
        assert!(!should_close(&Effect::LegacyRunMany(vec![
            open_effect("/a").unwrap(),
            do_nothing()
        ])));
    }

    #[test]
    fn result_json_round_trip_keeps_extra_fields() {
        let raw = crate::json::parse_py(
            r#"{"name":"N","description":"D","compact":true,"actions":{"run":{"name":"Run","icon":"system-run"}},"ext_field":42}"#,
        )
        .unwrap();
        let result = Result::result_from_json(&raw).unwrap();
        assert_eq!(result.name, "N");
        assert!(result.compact);
        assert_eq!(
            result.actions.get("run").unwrap().icon.as_deref(),
            Some("system-run")
        );
        assert_eq!(result.extra.get("ext_field"), Some(&Json::Int(42)));
    }
}
