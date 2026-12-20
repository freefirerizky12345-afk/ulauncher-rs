//! One result row, mirroring `ulauncher/ui/result_widget.py`.
//!
//! The widget owns no Rust state beyond the result it renders: selection and
//! activation travel through the callbacks the results view installs, the same
//! way the Python widget holds bound methods of its parent.

use std::rc::Rc;

use gtk::pango;
use gtk::prelude::*;

use crate::internals::{Query, Result};
use crate::ui::helpers::monitor::get_text_scaling_factor;
use crate::ui::helpers::text_highlighter::highlight_text;
use crate::ui::load_icon_surface::load_result_icon;

/// Below this length a highlighted run is not ellipsized.
const ELLIPSIZE_MIN_LENGTH: usize = 6;
/// Above this length even a highlighted run is ellipsized.
const ELLIPSIZE_FORCE_AT_LENGTH: usize = 20;

/// The callbacks a row uses to report back to its list.
#[derive(Clone)]
pub struct ResultWidgetCallbacks {
    pub on_select: Rc<dyn Fn(usize)>,
    pub on_activate: Rc<dyn Fn(usize, bool)>,
}

pub struct ResultWidget {
    root: gtk::EventBox,
    item_box: gtk::EventBox,
    title_box: gtk::Box,
    text_container: gtk::Box,
    shortcut_label: gtk::Label,
    index: std::cell::Cell<usize>,
    jump_keys: Vec<String>,
    result: Result,
    query: Query,
    callbacks: ResultWidgetCallbacks,
}

impl ResultWidget {
    pub fn new(
        result: Result,
        index: usize,
        query: Query,
        callbacks: ResultWidgetCallbacks,
        jump_keys: &[String],
    ) -> Rc<Self> {
        let text_scaling_factor = get_text_scaling_factor();
        let icon_size = if result.compact { 25 } else { 40 };
        let icon_box = if result.compact { 25 } else { 50 };
        let inner_margin_x = (5.0 * text_scaling_factor) as i32;
        let outer_margin_x =
            ((if result.compact { 23.0 } else { 20.0 }) * text_scaling_factor) as i32;
        let margin_y = ((if result.compact { 2 } else { 3 }) as f64 * text_scaling_factor) as i32;

        let root = gtk::EventBox::new();
        root.style_context().add_class("item-frame");

        let item_box = gtk::EventBox::new();
        item_box.style_context().add_class("item-box");
        root.add(&item_box);

        let item_container = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        item_container.style_context().add_class("item-container");
        item_box.add(&item_container);

        let scale_factor = root.scale_factor();
        let icon = gtk::Image::new();
        if let Ok(surface) = load_result_icon(Some(result.icon.as_str()), icon_size, scale_factor) {
            icon.set_from_surface(Some(&surface));
        }
        icon.set_size_request(icon_box, icon_box);
        icon.style_context().add_class("item-icon");
        item_container.pack_start(&icon, false, true, 0);

        let text_container = gtk::Box::new(gtk::Orientation::Vertical, 0);
        text_container.set_width_request((350.0 * text_scaling_factor) as i32);
        text_container.set_margin_start(inner_margin_x);
        text_container.set_margin_end(inner_margin_x);
        text_container.set_valign(gtk::Align::Center);
        item_container.pack_start(&text_container, true, true, 0);

        let shortcut_label = gtk::Label::new(None);
        shortcut_label.set_justify(gtk::Justification::Right);
        shortcut_label.set_width_request(44);
        shortcut_label.style_context().add_class("item-shortcut");
        shortcut_label.style_context().add_class("item-text");
        item_container.pack_end(&shortcut_label, false, true, 0);

        item_container
            .style_context()
            .add_class("small-result-item");

        let title_box = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        title_box.style_context().add_class("item-name");
        title_box.style_context().add_class("item-text");

        // The title fills the vertical space when there is no description.
        let should_expand = !result.compact && result.description.is_empty();
        text_container.pack_start(&title_box, should_expand, true, 0);

        item_container.set_margin_start(outer_margin_x);
        item_container.set_margin_end(outer_margin_x);
        item_container.set_margin_top(margin_y);
        item_container.set_margin_bottom(margin_y);

        let widget = Rc::new(Self {
            root,
            item_box,
            title_box,
            text_container,
            shortcut_label,
            index: std::cell::Cell::new(index),
            jump_keys: jump_keys.to_vec(),
            result,
            query,
            callbacks,
        });

        widget.install_signals();
        widget.set_index(index);
        widget.render_description();
        widget.highlight_name();
        widget
    }

    fn install_signals(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        self.root
            .connect_button_release_event(move |_widget, event| {
                if let Some(this) = weak.upgrade() {
                    // A button other than the left one is the "run with argument"
                    // gesture.
                    let alt = event.button() != 1;
                    (this.callbacks.on_activate)(this.index.get(), alt);
                }
                glib::Propagation::Proceed
            });

        let weak = Rc::downgrade(self);
        self.root.connect_enter_notify_event(move |_widget, event| {
            if let Some(this) = weak.upgrade() {
                // A zero time means the pointer did not move; the window scrolled
                // behind it, so the selection must not follow.
                if event.time() != 0 {
                    (this.callbacks.on_select)(this.index.get());
                }
            }
            glib::Propagation::Proceed
        });
    }

    fn render_description(&self) {
        if self.result.description.is_empty() || self.result.compact {
            return;
        }
        let descr_label = self.make_text_label(&self.result.description);
        descr_label.style_context().add_class("item-descr");
        descr_label.style_context().add_class("item-text");
        self.text_container.pack_start(&descr_label, false, true, 0);
    }

    /// A label that either reflows (`wrap`) or ellipsizes in the middle.
    fn make_text_label(&self, text: &str) -> gtk::Label {
        if self.result.wrap {
            let label = gtk::Label::new(Some(text));
            label.set_hexpand(true);
            label.set_xalign(0.0);
            label.set_line_wrap(true);
            label.set_line_wrap_mode(pango::WrapMode::WordChar);
            return label;
        }
        // `max_width_chars = 1` lets the label shrink below its natural size so
        // ellipsizing kicks in.
        let label = gtk::Label::new(Some(text));
        label.set_hexpand(true);
        label.set_max_width_chars(1);
        label.set_xalign(0.0);
        label.set_ellipsize(pango::EllipsizeMode::Middle);
        label
    }

    /// Set the index and assign the jump-key shortcut.
    pub fn set_index(&self, index: usize) {
        self.index.set(index);
        if let Some(key) = self.jump_keys.get(index) {
            self.shortcut_label.set_text(&format!("Alt+{key}"));
        }
    }

    pub fn index(&self) -> usize {
        self.index.get()
    }

    pub fn select(&self) {
        self.item_box.style_context().add_class("selected");
        self.scroll_to_focus();
    }

    pub fn deselect(&self) {
        self.item_box.style_context().remove_class("selected");
    }

    fn scroll_to_focus(&self) {
        let Some(viewport) = self
            .root
            .ancestor(gtk::Viewport::static_type())
            .and_then(|widget| widget.downcast::<gtk::Viewport>().ok())
        else {
            return;
        };
        let viewport_height = viewport.allocation().height();
        let adjustment = match viewport.vadjustment() {
            Some(adjustment) => adjustment,
            None => return,
        };
        let scroll_y = adjustment.value();
        let allocation = self.root.allocation();
        let bottom = allocation.y() + allocation.height();
        if scroll_y > f64::from(allocation.y()) {
            // The row is above the visible area.
            adjustment.set_value(f64::from(allocation.y()));
        } else if f64::from(viewport_height) + scroll_y < f64::from(bottom) {
            // The row is below the visible area.
            adjustment.set_value(f64::from(bottom - viewport_height));
        }
    }

    fn highlight_name(&self) {
        let labels: Vec<gtk::Label> = if self.result.wrap {
            // Highlighting splits the name into labels that cannot reflow as one
            // paragraph.
            vec![self.make_text_label(&self.result.name)]
        } else {
            let highlightable_input = self.result.get_highlightable_input(&self.query.to_string());
            if !highlightable_input.is_empty()
                && (self.result.searchable || self.result.highlightable)
            {
                let mut labels = Vec::new();
                for (label_text, is_highlight) in
                    highlight_text(&highlightable_input, &self.result.name)
                {
                    let ellipsize_min = if is_highlight {
                        ELLIPSIZE_FORCE_AT_LENGTH
                    } else {
                        ELLIPSIZE_MIN_LENGTH
                    };
                    let ellipsize = if label_text.chars().count() > ellipsize_min {
                        pango::EllipsizeMode::Middle
                    } else {
                        pango::EllipsizeMode::None
                    };
                    let label = gtk::Label::new(Some(&label_text));
                    label.set_ellipsize(ellipsize);
                    if is_highlight {
                        label.style_context().add_class("item-highlight");
                    }
                    labels.push(label);
                }
                labels
            } else {
                let label = gtk::Label::new(Some(&self.result.name));
                label.set_ellipsize(pango::EllipsizeMode::Middle);
                vec![label]
            }
        };

        // A wrapped label must fill the row so it has a width to reflow against.
        let expand = self.result.wrap;
        for label in labels {
            self.title_box.pack_start(&label, expand, expand, 0);
        }
    }

    /// The widget as it is added to the list.
    pub fn widget(&self) -> &gtk::EventBox {
        &self.root
    }

    pub fn result(&self) -> &Result {
        &self.result
    }

    pub fn title_children(&self) -> Vec<gtk::Widget> {
        self.title_box.children()
    }

    pub fn text_children(&self) -> Vec<gtk::Widget> {
        self.text_container.children()
    }

    pub fn shortcut_text(&self) -> String {
        self.shortcut_label.text().to_string()
    }

    pub fn item_box(&self) -> &gtk::EventBox {
        &self.item_box
    }
}
