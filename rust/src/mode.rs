//! Mode interface, mirroring `ulauncher/modes/mode.py`.
//!
//! Python's modes are classes with a couple of abstract methods; the port keeps
//! the same split between the parts the core drives synchronously (triggers,
//! fallback and home results, backspace) and the parts that answer through a
//! callback (`handle_query`, `activate_result`).

use std::sync::Arc;

use crate::internals::{Effect, Query, Result};

/// Callback a mode uses to hand effects back to the core.
pub type EffectCallback = Arc<dyn Fn(Effect) + Send + Sync>;

/// Why a mode refused to handle a query. Python raises, and the core catches.
pub type ModeError = String;

/// A searchable trigger offered by a mode.
///
/// Python dispatches `search_score` and the duplicate-keyword warning on the
/// trigger's class; the trait keeps that dispatch without subclassing, so a mode
/// can weigh its own fields (the app mode adds keywords and a ranking weight).
pub trait Trigger: Send + Sync {
    /// The result as it is rendered and later activated.
    fn result(&self) -> &Result;

    /// `Result.search_score`, overridable per mode.
    fn search_score(&self, query_str: &str) -> f64 {
        self.result().search_score(query_str)
    }

    /// `type(trigger).__name__`, used in the duplicate-keyword warning.
    fn class_name(&self) -> &'static str {
        "Result"
    }
}

impl Trigger for Result {
    fn result(&self) -> &Result {
        self
    }
}

/// A query handler, mirroring `ulauncher/modes/mode.py`.
pub trait Mode: Send + Sync {
    /// Name used in log messages; Python logs `repr(self._mode)`.
    fn name(&self) -> &'static str;

    /// Whether this is the app mode, which supplies the home results
    /// (`core.get_app_mode()`).
    fn is_app_mode(&self) -> bool {
        false
    }

    /// Whether the input should be handled by this mode (only for dynamic modes
    /// without extensions).
    fn matches_query_str(&self, _query_str: &str) -> bool {
        false
    }

    /// A query if it should override the default backspace behavior.
    fn handle_backspace(&self, _query_str: &str) -> Option<Query> {
        None
    }

    /// Handle a query and provide the result list via `callback`.
    ///
    /// Returning `Err` mirrors a Python exception: the core logs it and drops the
    /// pending "Loading..." placeholder.
    fn handle_query(
        &self,
        query: &Query,
        callback: &EffectCallback,
    ) -> std::result::Result<(), ModeError>;

    /// Icon for the placeholder result shown while waiting for async results.
    fn get_placeholder_icon(&self) -> Option<String> {
        None
    }

    /// Keyword triggers provided by this mode.
    fn get_triggers(&self) -> Vec<Box<dyn Trigger>> {
        Vec::new()
    }

    /// Whether this mode's triggers may need to be reloaded.
    fn has_trigger_changes(&self) -> bool {
        false
    }

    /// Results to show when there is no query input. Only the app mode implements it.
    ///
    /// `limit` comes straight from the `max_recent_apps` setting and keeps Python's
    /// slice semantics, so a negative value drops that many results from the end.
    fn get_home_results(&self, _limit: i64) -> Vec<Result> {
        Vec::new()
    }

    fn get_fallback_results(&self, _query_str: &str) -> Vec<Result> {
        Vec::new()
    }

    /// Called when a result is activated.
    fn activate_result(
        &self,
        action_id: &str,
        result: &Result,
        query: &Query,
        callback: &EffectCallback,
    );
}
