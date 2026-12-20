//! Navigation and streaming behavior of the results list, mirroring
//! `tests/ui/test_results_view.py`.
//!
//! GTK binds to the thread that initializes it, so this binary holds one test.

use std::cell::RefCell;
use std::rc::Rc;

use gtk::prelude::*;
use ulauncher_rs::internals::{Query, Result, ResultsUpdate};
use ulauncher_rs::json::Json;
use ulauncher_rs::settings::Settings;
use ulauncher_rs::ui::results_view::ResultsView;

fn settings() -> Settings {
    Settings::from_pairs(&[("jump_keys", Json::Str("12345".to_string()))]).unwrap()
}

fn update(names: &[&str], query: &str, selected_name: Option<&str>, append: bool) -> ResultsUpdate {
    ResultsUpdate::new(
        names
            .iter()
            .map(|name| {
                let mut result = Result::new(*name);
                // Only searchable results can be the default pick, like the
                // `_named_widget` helper in the Python suite.
                result.searchable = true;
                result
            })
            .collect(),
        Query::from_strs(None, Some(query)),
        selected_name.map(str::to_string),
        append,
    )
}

#[test]
fn navigation_and_streaming() {
    if let Err(error) = gtk::init() {
        eprintln!("no display, skipping: {error}");
        return;
    }

    let activated = Rc::new(RefCell::new(Vec::<(usize, bool)>::new()));
    let activated_in_view = Rc::clone(&activated);

    let view = ResultsView::new(
        settings(),
        Rc::new(|_| {}),
        Rc::new(move |alt| {
            // The view tells us only about the gesture; the index comes from the
            // selection, exactly like Python's `activate_result`.
            activated_in_view.borrow_mut().push((0, alt));
        }),
    );

    // Navigation on an empty list is a no-op.
    view.select(2);
    view.go_up();
    view.go_down();
    assert!(view.active_result().is_none());
    assert!(!view.has_results());

    let restore_stock_sizing = |view: &ResultsView| view.widget().min_content_height() == -1;

    // Replace: five results, the first is selected.
    view.render(&update(&["a", "b", "c", "d", "e"], "q", Some("a"), false));
    assert!(view.has_results());
    assert_eq!(view.widget_count(), 5);
    assert_eq!(view.active_result().unwrap().name, "a");
    assert!(!view.user_selected());
    assert!(restore_stock_sizing(&view));

    // `select` marks the user as having navigated.
    view.select(1);
    assert_eq!(view.selected_index(), 1);
    assert_eq!(view.active_result().unwrap().name, "b");
    assert!(view.user_selected());

    // Out-of-bounds selection falls back to the first row.
    view.select(5);
    assert_eq!(view.selected_index(), 0);
    assert_eq!(view.active_result().unwrap().name, "a");

    // Going up from the first row wraps to the last.
    view.go_up();
    assert_eq!(view.active_result().unwrap().name, "e");
    view.select(1);
    view.go_up();
    assert_eq!(view.active_result().unwrap().name, "a");
    view.select(2);
    view.go_down();
    assert_eq!(view.active_result().unwrap().name, "d");
    view.select(4);
    view.go_down();
    assert_eq!(view.active_result().unwrap().name, "a");

    // Replace preserves the user's pick when the name is still present.
    view.render(&update(&["a", "b", "c"], "q", None, false));
    view.go_down(); // "b"
    view.render(&update(&["x", "a", "b", "c"], "q", None, false));
    assert_eq!(view.active_result().unwrap().name, "b");

    // A pick that disappears falls back to the default name.
    view.render(&update(&["a", "b"], "q", None, false));
    view.select(1); // "b"
    view.render(&update(&["a", "c"], "q", Some("a"), false));
    assert_eq!(view.active_result().unwrap().name, "a");
    assert!(!view.user_selected());

    // Append grows the list and keeps the selection.
    view.render(&update(&["a", "b"], "q", Some("a"), false));
    view.go_down(); // "b"
    view.render(&update(&["c", "d"], "q", None, true));
    assert_eq!(view.widget_count(), 4);
    assert_eq!(view.active_result().unwrap().name, "b");

    // The default selection is applied without marking the user as navigated.
    // The query changes first: otherwise the preserved pick wins, as it should.
    view.render(&update(
        &["a", "keep", "b"],
        "q-default",
        Some("keep"),
        false,
    ));
    assert_eq!(view.selected_index(), 1);
    assert!(!view.user_selected());

    // Append without a user pick re-evaluates the default name.
    view.render(&update(&["a"], "q-append", Some("a"), false));
    view.render(&update(&["b"], "q-append", Some("b"), true));
    assert_eq!(view.active_result().unwrap().name, "b");

    // A new query resets the user's selection.
    view.render(&update(&["a", "b"], "q1", Some("a"), false));
    view.go_down();
    view.render(&update(&["a", "b"], "q2", Some("a"), false));
    assert!(!view.user_selected());
    assert_eq!(view.selected_index(), 0);

    // `searchable` is required for a name to be the default pick.
    let mut searchable = Result::new("pick");
    searchable.searchable = true;
    view.render(&ResultsUpdate::new(
        vec![Result::new("first"), searchable],
        Query::from_strs(None, Some("q")),
        Some("pick".to_string()),
        false,
    ));
    assert_eq!(view.selected_index(), 1);

    // An empty batch hides the list and clears the pick.
    view.render(&update(&[], "q", None, false));
    assert!(!view.has_results());
    assert!(view.active_result().is_none());

    // The list caps the number of rows at the jump-key count (5 here).
    view.render(&update(
        &["a", "b", "c", "d", "e", "f", "g"],
        "q",
        None,
        false,
    ));
    assert_eq!(view.widget_count(), 5);
    view.render(&update(&["f", "g"], "q", None, true));
    assert_eq!(view.widget_count(), 5, "append cannot exceed the limit");

    let _ = activated.borrow();
}
