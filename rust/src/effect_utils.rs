//! Effect dispatch, mirroring `ulauncher/internals/effect_utils.py`.
//!
//! The validation helpers (`is_effect_message`, `should_close`,
//! `is_valid_input_effect`) live next to the effect types in [`crate::internals`];
//! this module is the part that acts on them.

use crate::eventbus::EventBus;
use crate::internals::{should_close, Effect};
use crate::json::Json;
use crate::launch_detached::open_detached;
use crate::run_script::run_script;

/// Process non-rendering effects by dispatching to the appropriate handlers.
pub fn handle(effect: Effect, prevent_close: bool) {
    match &effect {
        Effect::SetQuery(query) => {
            EventBus::new().emit("app:set_query", vec![Json::Str(query.clone())]);
        }
        Effect::Open(path) => open_detached(path),
        Effect::LegacyCopy(text) => {
            EventBus::new().emit("app:copy_and_close", vec![Json::Str(text.clone())]);
        }
        Effect::LegacyRunScript(args) => match args.as_slice() {
            [script, arg] => run_script(script, arg),
            other => {
                log::error!("Unexpected arguments for the legacy run_script effect: {other:?}")
            }
        },
        Effect::LegacyRunMany(effects) => {
            // Only the deprecated ActionList produces this, and nested renders are
            // dropped because the callers that can render intercept run_many first.
            // Goes away with the v2 extension API, so it stays separate from the
            // current effect paths instead of unifying the two.
            for nested in effects {
                if !matches!(nested, Effect::RenderResults(_)) {
                    handle(nested.clone(), true);
                }
            }
        }
        Effect::DoNothing
        | Effect::CloseWindow
        | Effect::RenderResults(_)
        | Effect::LegacyActivateCustom { .. } => {}
    }

    if should_close(&effect) && !prevent_close {
        EventBus::new().emit_no_args("app:close_launcher");
    }
}
