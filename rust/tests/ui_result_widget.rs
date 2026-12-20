//! One result row, mirroring the behavior `tests/ui/test_result_widget.py` pins.
//!
//! GTK binds to the thread that initializes it, so this binary holds one test.

use std::rc::Rc;

use gtk::pango;
use gtk::prelude::*;
use ulauncher_rs::internals::{Query, Result};
use ulauncher_rs::ui::result_widget::{ResultWidget, ResultWidgetCallbacks};

fn callbacks() -> ResultWidgetCallbacks {
    ResultWidgetCallbacks {
        on_select: Rc::new(|_| {}),
        on_activate: Rc::new(|_, _| {}),
    }
}

fn jump_keys() -> Vec<String> {
    ["1", "2", "3", "4", "5"]
        .iter()
        .map(|key| key.to_string())
        .collect()
}

fn label(widget: gtk::Widget) -> gtk::Label {
    widget.downcast::<gtk::Label>().unwrap()
}

#[test]
fn result_widget_matches_the_python_suite() {
    if let Err(error) = gtk::init() {
        eprintln!("no display, skipping: {error}");
        return;
    }

    // A plain result only has the name label.
    let widget = ResultWidget::new(
        Result::new(""),
        0,
        Query::from_strs(None, None),
        callbacks(),
        &jump_keys(),
    );
    assert_eq!(widget.text_children().len(), 1);

    let mut described = Result::new("");
    described.description = "descr".to_string();
    let widget = ResultWidget::new(
        described,
        0,
        Query::from_strs(None, None),
        callbacks(),
        &jump_keys(),
    );
    assert_eq!(widget.text_children().len(), 2);

    // Compact results drop the description entirely.
    let mut compact = Result::new("");
    compact.description = "descr".to_string();
    compact.compact = true;
    let widget = ResultWidget::new(
        compact,
        0,
        Query::from_strs(None, None),
        callbacks(),
        &jump_keys(),
    );
    assert_eq!(widget.text_children().len(), 1);

    // Selection toggles the `selected` class on the item box.
    let widget = ResultWidget::new(
        Result::new(""),
        0,
        Query::from_strs(None, Some("query")),
        callbacks(),
        &jump_keys(),
    );
    let selected = || {
        widget
            .item_box()
            .style_context()
            .list_classes()
            .iter()
            .any(|class| class == "selected")
    };
    assert!(!selected());
    widget.select();
    assert!(selected());
    widget.deselect();
    assert!(!selected());

    // The shortcut label follows the index.
    let widget = ResultWidget::new(
        Result::new(""),
        0,
        Query::from_strs(None, Some("query")),
        callbacks(),
        &jump_keys(),
    );
    assert_eq!(widget.shortcut_text(), "Alt+1");
    widget.set_index(2);
    assert_eq!(widget.shortcut_text(), "Alt+3");
    // Past the last jump key the label keeps its last value.
    widget.set_index(9);
    assert_eq!(widget.shortcut_text(), "Alt+3");

    // `wrap` reflows instead of ellipsizing.
    let mut wrapped = Result::new("long name");
    wrapped.description = "long descr".to_string();
    wrapped.wrap = true;
    let widget = ResultWidget::new(
        wrapped,
        0,
        Query::from_strs(None, None),
        callbacks(),
        &jump_keys(),
    );
    let name_label = label(widget.title_children()[0].clone());
    let descr_label = label(widget.text_children()[1].clone());
    for label in [name_label, descr_label] {
        assert!(label.wraps(), "should wrap");
        assert_eq!(label.ellipsize(), pango::EllipsizeMode::None);
    }

    // Without `wrap` both labels stay on one middle-ellipsized line.
    let mut single = Result::new("long name");
    single.description = "long descr".to_string();
    let widget = ResultWidget::new(
        single,
        0,
        Query::from_strs(None, None),
        callbacks(),
        &jump_keys(),
    );
    let name_label = label(widget.title_children()[0].clone());
    let descr_label = label(widget.text_children()[1].clone());
    for label in [name_label, descr_label] {
        assert!(!label.wraps(), "should not wrap");
        assert_eq!(label.ellipsize(), pango::EllipsizeMode::Middle);
    }

    // Wrapping skips highlighting: it would split the name into separate labels.
    let mut wrapped = Result::new("wrapped name");
    wrapped.wrap = true;
    wrapped.highlightable = true;
    let widget = ResultWidget::new(
        wrapped,
        0,
        Query::from_strs(None, Some("wrap")),
        callbacks(),
        &jump_keys(),
    );
    let children = widget.title_children();
    assert_eq!(children.len(), 1);
    assert_eq!(label(children[0].clone()).text(), "wrapped name");
    assert!(children.iter().all(|child| !child
        .style_context()
        .list_classes()
        .iter()
        .any(|class| class == "item-highlight")));

    // A searchable result highlights the matching runs of its name.
    let mut searchable = Result::new("Firefox");
    searchable.searchable = true;
    let widget = ResultWidget::new(
        searchable,
        0,
        Query::from_strs(None, Some("fifox")),
        callbacks(),
        &jump_keys(),
    );
    let children = widget.title_children();
    let texts: Vec<String> = children
        .iter()
        .map(|child| label(child.clone()).text().to_string())
        .collect();
    assert_eq!(texts, vec!["Fi", "re", "fox"]);
    let highlighted: Vec<bool> = children
        .iter()
        .map(|child| {
            child
                .style_context()
                .list_classes()
                .iter()
                .any(|class| class == "item-highlight")
        })
        .collect();
    assert_eq!(highlighted, vec![true, false, true]);

    // Without `searchable`/`highlightable` the name is a single label.
    let widget = ResultWidget::new(
        Result::new("Firefox"),
        0,
        Query::from_strs(None, Some("fifox")),
        callbacks(),
        &jump_keys(),
    );
    assert_eq!(widget.title_children().len(), 1);
}
