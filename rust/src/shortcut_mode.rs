//! Shortcut mode, mirroring:
//! - `ulauncher/modes/shortcuts/results.py`
//! - `ulauncher/modes/shortcuts/shortcut_mode.py`

use crate::internals::{do_nothing, render_results, ActionDef, Actions, Query, Result};
use crate::json::Json;
use crate::mode::{EffectCallback, Mode, ModeError, Trigger};
use crate::run_script::run_shortcut;
use crate::shortcuts::{load_shortcuts, Shortcut, Shortcuts};

fn run_action() -> ActionDef {
    ActionDef::with_icon("Run shortcut", "system-run")
}

/// `ShortcutResult`/`StaticShortcutResult` actions, which differ only in the id.
fn actions_for(action_id: &str) -> Actions {
    let mut actions = Actions::new();
    actions.insert(action_id.to_string(), run_action());
    actions
}

/// The result fields shared by every shortcut result: `Result(**shortcut, ...)`.
fn base_result(shortcut: &Shortcut) -> Result {
    let mut result = Result {
        name: shortcut.name(),
        keyword: shortcut.keyword(),
        icon: shortcut.icon(),
        cmd: Some(shortcut.cmd()),
        is_default_search: shortcut.is_default_search(),
        run_without_argument: shortcut.run_without_argument(),
        ..Result::default()
    };
    // `**shortcut` spreads every shortcut field, including the two the Result
    // classes do not declare.
    result
        .extra
        .insert("added".to_string(), Json::Int(shortcut.added() as i128));
    result
        .extra
        .insert("id".to_string(), Json::Str(shortcut.id()));
    result
}

/// `get_description(shortcut, query)`.
pub fn get_description(shortcut: &Shortcut, query: Option<&Query>) -> String {
    let cmd = shortcut.cmd();
    let description = if cmd.starts_with("#!") {
        String::new()
    } else {
        cmd
    };

    if let Some(query) = query {
        if query.keyword.as_deref() == Some(shortcut.keyword().as_str()) {
            let argument = query.argument.as_deref().unwrap_or_default();
            if argument.is_empty() {
                return "Type in your query and press Enter...".to_string();
            }
            return description.replace("%s", argument);
        }
    }
    description.replace(
        "%s",
        &query
            .map(|query| query.to_string())
            .unwrap_or_else(|| "...".to_string()),
    )
}

/// `convert_to_result(shortcut, query)`.
pub fn convert_to_result(shortcut: &Shortcut, query: Option<&Query>) -> Result {
    let mut result = base_result(shortcut);
    result.description = get_description(shortcut, query);
    result.actions = if shortcut.run_without_argument() {
        actions_for("run_static")
    } else {
        actions_for("run")
    };
    result
}

/// `results.ShortcutStaticTrigger`: searchable, and activated with `run_static`.
struct ShortcutStaticTrigger(Result);

impl Trigger for ShortcutStaticTrigger {
    fn result(&self) -> &Result {
        &self.0
    }

    fn class_name(&self) -> &'static str {
        "ShortcutStaticTrigger"
    }
}

/// `internals.result.KeywordTrigger`: activating it only sets the query.
struct ShortcutKeywordTrigger(Result);

impl Trigger for ShortcutKeywordTrigger {
    fn result(&self) -> &Result {
        &self.0
    }

    fn class_name(&self) -> &'static str {
        "KeywordTrigger"
    }
}

/// Mode that runs user-configured shortcuts, mirroring `ShortcutMode`.
pub struct ShortcutMode {
    shortcuts: Shortcuts,
}

impl ShortcutMode {
    pub fn load() -> Self {
        Self {
            shortcuts: load_shortcuts(),
        }
    }

    pub fn new(shortcuts: Shortcuts) -> Self {
        Self { shortcuts }
    }

    fn get_active_shortcut(&self, query: &Query) -> Option<Shortcut> {
        self.shortcuts.values().into_iter().find(|shortcut| {
            query.keyword.as_deref() == Some(shortcut.keyword().as_str())
                && (query.is_active() || shortcut.run_without_argument())
        })
    }
}

impl Mode for ShortcutMode {
    fn name(&self) -> &'static str {
        "ShortcutMode"
    }

    fn handle_query(
        &self,
        query: &Query,
        callback: &EffectCallback,
    ) -> std::result::Result<(), ModeError> {
        let Some(shortcut) = self.get_active_shortcut(query) else {
            return Err("Query doesn't match any shortcut".to_string());
        };
        callback(render_results(vec![convert_to_result(
            &shortcut,
            Some(query),
        )]));
        Ok(())
    }

    fn get_fallback_results(&self, query_str: &str) -> Vec<Result> {
        let query = Query::new(None, Some(query_str.to_string()));
        self.shortcuts
            .values()
            .into_iter()
            .filter(|shortcut| shortcut.is_default_search())
            .map(|shortcut| convert_to_result(&shortcut, Some(&query)))
            .collect()
    }

    fn get_triggers(&self) -> Vec<Box<dyn Trigger>> {
        self.shortcuts
            .values()
            .into_iter()
            .map(|shortcut| {
                let mut result = base_result(&shortcut);
                result.description = get_description(&shortcut, None);
                if shortcut.run_without_argument() {
                    result.searchable = true;
                    result.actions = actions_for("run_static");
                    Box::new(ShortcutStaticTrigger(result)) as Box<dyn Trigger>
                } else {
                    // `KeywordTrigger` inherits `Result`'s empty actions.
                    Box::new(ShortcutKeywordTrigger(Result::keyword_trigger(result)))
                        as Box<dyn Trigger>
                }
            })
            .collect()
    }

    fn activate_result(
        &self,
        action_id: &str,
        result: &Result,
        query: &Query,
        callback: &EffectCallback,
    ) {
        let cmd = result.cmd.clone().unwrap_or_default();
        if action_id == "run_static" {
            callback(run_shortcut(&cmd, None));
        } else if action_id == "run" {
            // for fallback results (no keyword match) then the full query is the argument
            let argument = if query.keyword.as_deref() == Some(result.keyword.as_str()) {
                query.argument.clone().unwrap_or_default()
            } else {
                query.to_string()
            };
            if !argument.is_empty() {
                callback(run_shortcut(&cmd, Some(&argument)));
            } else {
                callback(do_nothing());
            }
        } else {
            log::error!(
                "Unexpected action '{action_id}' for Shortcut mode result '{}'",
                result.name
            );
            callback(do_nothing());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shortcuts::Shortcut;

    fn make_shortcut(keyword: &str, cmd: &str, run_without_argument: bool) -> Shortcut {
        let mut shortcut = Shortcut::make("Search", keyword, cmd, "icon", true, 0, "id");
        shortcut
            .set_bool("run_without_argument", run_without_argument)
            .unwrap();
        shortcut
    }

    #[test]
    fn description_replaces_the_argument_placeholder() {
        let shortcut = make_shortcut("g", "https://google.com/search?q=%s", false);
        assert_eq!(
            get_description(&shortcut, None),
            "https://google.com/search?q=..."
        );
        assert_eq!(
            get_description(&shortcut, Some(&Query::from_strs(Some("g"), Some("rust")))),
            "https://google.com/search?q=rust"
        );
        assert_eq!(
            get_description(&shortcut, Some(&Query::from_strs(Some("g"), Some("")))),
            "Type in your query and press Enter..."
        );
        // A query for another keyword substitutes the whole query string.
        assert_eq!(
            get_description(&shortcut, Some(&Query::from_strs(Some("so"), Some("rust")))),
            "https://google.com/search?q=so rust"
        );
    }

    #[test]
    fn scripts_hide_their_description() {
        let shortcut = make_shortcut("run", "#!/bin/sh\necho %s", false);
        assert_eq!(get_description(&shortcut, None), "");
    }

    #[test]
    fn results_carry_the_shortcut_fields() {
        let shortcut = make_shortcut("g", "echo %s", false);
        let result = convert_to_result(&shortcut, None);
        assert_eq!(result.name, "Search");
        assert_eq!(result.keyword, "g");
        assert_eq!(result.cmd.as_deref(), Some("echo %s"));
        assert!(result.actions.contains_key("run"));
        assert_eq!(result.extra.get("id"), Some(&Json::Str("id".to_string())));

        let static_shortcut = make_shortcut("g", "echo hi", true);
        let static_result = convert_to_result(&static_shortcut, None);
        assert!(static_result.actions.contains_key("run_static"));
    }
}
