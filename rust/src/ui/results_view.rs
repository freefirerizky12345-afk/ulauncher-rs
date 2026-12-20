//! The scrollable list of results, mirroring `ulauncher/ui/results_view.py`.
//!
//! The view owns the row widgets and the selection among them. Selection state
//! lives in plain fields because it must survive a streamed replace: a later
//! batch of the same query keeps the user's pick when the name is still present.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use gtk::prelude::*;

use crate::internals::{Query, Result, ResultsUpdate};
use crate::settings::Settings;
use crate::ui::result_widget::{ResultWidget, ResultWidgetCallbacks};

/// Style tweaks the launcher applies to a subtree, mirroring `apply_css`.
pub type ApplyCss = Rc<dyn Fn(&gtk::Widget)>;

/// The height a wrapped list asks for, or `None` to leave it alone.
///
/// Split out from [`ResultsView::fit_results_height`] so the decision can be
/// tested without driving GTK's allocation machinery.
pub fn height_request(
    has_wrapped_results: bool,
    width: i32,
    current_min: i32,
    max_content_height: i32,
    needed: i32,
) -> Option<i32> {
    if width <= 0 {
        // Nothing to fit, or an early allocation pass with no usable width yet.
        return None;
    }
    if !has_wrapped_results {
        return None;
    }
    let needed = if max_content_height > 0 {
        needed.min(max_content_height)
    } else {
        needed
    };
    // Tolerance: a scrollbar can shift the width by ~1px.
    if (needed - current_min).abs() > 1 {
        Some(needed)
    } else {
        None
    }
}

pub struct ResultsView {
    root: gtk::ScrolledWindow,
    box_: gtk::Box,
    settings: Settings,
    apply_css: ApplyCss,
    activate_result: Rc<dyn Fn(bool)>,
    self_ref: RefCell<Weak<Self>>,
    widgets: RefCell<Vec<Rc<ResultWidget>>>,
    index: Cell<usize>,
    user_selected: Cell<bool>,
    query: RefCell<String>,
    has_wrapped_results: Cell<bool>,
}

impl ResultsView {
    pub fn new(
        settings: Settings,
        apply_css: ApplyCss,
        activate_result: Rc<dyn Fn(bool)>,
    ) -> Rc<Self> {
        let root = gtk::ScrolledWindow::new(None::<&gtk::Adjustment>, None::<&gtk::Adjustment>);
        root.set_can_focus(false);
        root.set_hscrollbar_policy(gtk::PolicyType::Never);
        root.set_propagate_natural_height(true);
        root.set_shadow_type(gtk::ShadowType::In);

        let box_ = gtk::Box::new(gtk::Orientation::Vertical, 0);
        box_.style_context().add_class("result-box");
        root.add(&box_);

        let view = Rc::new(Self {
            root,
            box_,
            settings,
            apply_css,
            activate_result,
            self_ref: RefCell::new(Weak::new()),
            widgets: RefCell::new(Vec::new()),
            index: Cell::new(0),
            user_selected: Cell::new(false),
            query: RefCell::new(String::new()),
            has_wrapped_results: Cell::new(false),
        });
        *view.self_ref.borrow_mut() = Rc::downgrade(&view);

        let weak = Rc::downgrade(&view);
        view.box_.connect_size_allocate(move |box_, allocation| {
            if let Some(this) = weak.upgrade() {
                this.fit_results_height(box_, allocation.width());
            }
        });

        view
    }

    pub fn widget(&self) -> &gtk::ScrolledWindow {
        &self.root
    }

    pub fn has_results(&self) -> bool {
        !self.widgets.borrow().is_empty()
    }

    pub fn widget_count(&self) -> usize {
        self.widgets.borrow().len()
    }

    pub fn user_selected(&self) -> bool {
        self.user_selected.get()
    }

    pub fn selected_index(&self) -> usize {
        self.index.get()
    }

    pub fn set_max_height(&self, height: i32) {
        self.root.set_max_content_height(height);
    }

    /// Render one batch from the core.
    pub fn render(&self, update: &ResultsUpdate) {
        // A new query resets navigation; streamed batches of the same query keep
        // the user's pick.
        let query_text = update.query.to_string();
        if query_text != *self.query.borrow() {
            *self.query.borrow_mut() = query_text;
            self.user_selected.set(false);
        }

        if update.append && !self.widgets.borrow().is_empty() {
            self.append_results(update);
        } else {
            self.replace_results(update);
        }
    }

    pub fn active_result(&self) -> Option<Result> {
        let index = self.index.get();
        let widgets = self.widgets.borrow();
        widgets.get(index).map(|widget| widget.result().clone())
    }

    pub fn select(&self, index: usize) {
        self.select_internal(index);
        self.user_selected.set(true);
    }

    pub fn go_up(&self) {
        let count = self.widgets.borrow().len();
        if count == 0 {
            return;
        }
        let current = self.index.get();
        // From the first row, going up wraps to the last one.
        let from = if current == 0 { count } else { current };
        self.select(from - 1);
    }

    pub fn go_down(&self) {
        let count = self.widgets.borrow().len();
        let next_index = self.index.get() + 1;
        self.select(if next_index < count { next_index } else { 0 });
    }

    fn replace_results(&self, update: &ResultsUpdate) {
        let previous_pick = if self.user_selected.get() {
            self.active_result()
        } else {
            None
        };
        for child in self.box_.children() {
            // `Gtk.Container.foreach` is used only to destroy here; a destroyed
            // widget must not stay in the list either way.
            unsafe { child.destroy() };
        }
        self.widgets.borrow_mut().clear();
        self.index.set(0);

        let limit = self.limit();
        let result_list: Vec<Result> = update.results.iter().take(limit).cloned().collect();
        // Stock sizing works for single-line results; only wrapped ones need
        // `fit_results_height`.
        let has_wrapped = result_list.iter().any(|result| result.wrap);
        self.has_wrapped_results.set(has_wrapped);
        if !has_wrapped {
            // Restore stock sizing.
            self.root.set_min_content_height(-1);
        }

        if result_list.is_empty() {
            // Hide the scroll container when there are no results since it
            // normally takes up a minimum amount of space even if it is empty.
            self.user_selected.set(false);
            self.root.hide();
            log::debug!("Hiding results container, no results found");
            return;
        }

        self.add_widgets(&result_list, &update.query, 0);
        self.apply_selection(update.selected_name.as_deref(), previous_pick.as_ref());
        self.box_.set_margin_bottom(10);
        self.box_.set_margin_top(3);
        (self.apply_css)(self.box_.upcast_ref());
        self.root.show_all();
        log::debug!("Render {} results", self.widgets.borrow().len());
    }

    fn append_results(&self, update: &ResultsUpdate) {
        let existing = self.widgets.borrow().len();
        let room = self.limit().saturating_sub(existing);
        let new_results: Vec<Result> = update.results.iter().take(room).cloned().collect();
        if new_results.is_empty() {
            return;
        }
        if new_results.iter().any(|result| result.wrap) {
            self.has_wrapped_results.set(true);
        }
        self.add_widgets(&new_results, &update.query, existing);
        // Keep the user's pick; only (re)evaluate the default when they have not
        // navigated.
        if !self.user_selected.get() {
            self.apply_selection(update.selected_name.as_deref(), None);
        }
        (self.apply_css)(self.box_.upcast_ref());
        self.root.show_all();
    }

    fn add_widgets(&self, results: &[Result], query: &Query, start_index: usize) {
        let jump_keys = self.settings.get_jump_keys();
        for (offset, result) in results.iter().enumerate() {
            let weak = self.self_ref.borrow().clone();
            let select_weak = weak.clone();
            let activate_weak = weak;
            let callbacks = ResultWidgetCallbacks {
                on_select: Rc::new(move |index| {
                    if let Some(this) = select_weak.upgrade() {
                        this.select(index);
                    }
                }),
                on_activate: Rc::new(move |index, alt| {
                    if let Some(this) = activate_weak.upgrade() {
                        this.select_and_activate(index, alt);
                    }
                }),
            };
            let widget = ResultWidget::new(
                result.clone(),
                start_index + offset,
                query.clone(),
                callbacks,
                &jump_keys,
            );
            self.box_.add(widget.widget());
            self.widgets.borrow_mut().push(widget);
        }
    }

    fn select_and_activate(&self, index: usize, alt: bool) {
        self.select(index);
        (self.activate_result)(alt);
    }

    fn apply_selection(&self, selected_name: Option<&str>, previous_pick: Option<&Result>) {
        // Keep the user's pick across a streaming replace if it is still present.
        if let Some(previous) = previous_pick {
            let index = self
                .widgets
                .borrow()
                .iter()
                .position(|widget| widget.result().name == previous.name);
            if let Some(index) = index {
                self.select(index);
                return;
            }
            self.user_selected.set(false);
        }
        self.select_internal(self.index_for_name(selected_name));
    }

    fn select_internal(&self, index: usize) {
        let count = self.widgets.borrow().len();
        if count == 0 {
            return;
        }
        let index = if index < count { index } else { 0 };
        if let Some(previous) = self.widgets.borrow().get(self.index.get()) {
            previous.deselect();
        }
        self.index.set(index);
        if let Some(widget) = self.widgets.borrow().get(index) {
            widget.select();
        }
    }

    fn limit(&self) -> usize {
        let count = self.settings.get_jump_keys().len();
        if count == 0 {
            25
        } else {
            count
        }
    }

    /// Index of the first searchable result with this name, or 0 if none matches.
    fn index_for_name(&self, name: Option<&str>) -> usize {
        let Some(name) = name else {
            return 0;
        };
        self.widgets
            .borrow()
            .iter()
            .position(|widget| widget.result().searchable && widget.result().name == name)
            .unwrap_or(0)
    }

    /// `GtkScrolledWindow` measures its natural height without height-for-width,
    /// clipping wrapped labels, so request the real height instead.
    fn fit_results_height(&self, box_: &gtk::Box, width: i32) {
        let request = height_request(
            self.has_wrapped_results.get(),
            width,
            self.root.min_content_height(),
            self.root.max_content_height(),
            box_.preferred_height_for_width(width).1,
        );
        let Some(needed_height) = request else {
            return;
        };
        self.root.set_min_content_height(needed_height);
        // The in-progress allocation pass ignores the new request.
        let root = self.root.clone();
        crate::scheduling::run_when_idle(move || root.queue_resize());
    }
}

#[cfg(test)]
mod tests {
    use super::height_request;

    /// The cases from `tests/ui/test_results_view.py::test_fit_results_height`.
    #[test]
    fn fit_results_height_matches_the_python_table() {
        // (has_wrapped, width, current_min, needed, expected_min)
        let cases = [
            (true, 500, 46, 180, Some(180)),
            // Clamped to max-content-height 600.
            (true, 500, 46, 2000, Some(600)),
            // No-op when the height is unchanged.
            (true, 500, 180, 180, None),
            // One-pixel oscillation is tolerated.
            (true, 500, 180, 181, None),
            // Early allocation passes with no usable width are skipped.
            (true, 0, 46, 180, None),
            (false, 500, 180, 180, None),
        ];
        for (has_wrapped, width, current_min, needed, expected) in cases {
            assert_eq!(
                height_request(has_wrapped, width, current_min, 600, needed),
                expected,
                "has_wrapped={has_wrapped} width={width} current_min={current_min} needed={needed}"
            );
        }
    }
}
