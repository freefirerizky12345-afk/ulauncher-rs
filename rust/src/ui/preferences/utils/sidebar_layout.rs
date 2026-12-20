//! Sidebar navigation with a content area, mirroring
//! `ulauncher/ui/preferences/utils/sidebar_layout.py`.
//!
//! Python hangs the `SidebarItem` and the footer callback off the row widgets
//! as attributes. Rows are plain GTK objects here, so the payloads live in a
//! thread-local registry keyed by (layout id, row pointer) instead.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use glib::object::ObjectType;
use gtk::prelude::*;

use crate::ui::preferences::views::{styled, DataListBoxRow, SIDEBAR_WIDTH};

/// `SidebarItem`: one navigation entry.
pub struct SidebarItem {
    pub id: String,
    pub icon: gtk::Widget,
    pub name: String,
    pub on_activate: Option<Rc<dyn Fn(&SidebarItem)>>,
    pub description: Option<String>,
    pub label: Option<String>,
    pub label_style_classes: Vec<String>,
    pub selectable: bool,
}

impl SidebarItem {
    pub fn new(id: &str, icon: &impl IsA<gtk::Widget>, name: &str) -> Self {
        Self {
            id: id.to_string(),
            icon: icon.clone().upcast(),
            name: name.to_string(),
            on_activate: None,
            description: None,
            label: None,
            label_style_classes: Vec::new(),
            selectable: true,
        }
    }

    pub fn with_description(mut self, description: &str) -> Self {
        self.description = Some(description.to_string());
        self
    }

    pub fn with_label(mut self, label: &str) -> Self {
        self.label = Some(label.to_string());
        self
    }

    pub fn with_optional_label(mut self, label: Option<&str>) -> Self {
        self.label = label.map(str::to_string);
        self
    }

    pub fn with_label_style_classes(mut self, class_names: &[&str]) -> Self {
        self.label_style_classes = class_names.iter().map(|name| name.to_string()).collect();
        self
    }

    pub fn with_on_activate(mut self, callback: Rc<dyn Fn(&SidebarItem)>) -> Self {
        self.on_activate = Some(callback);
        self
    }

    pub fn with_selectable(mut self, selectable: bool) -> Self {
        self.selectable = selectable;
        self
    }
}

/// A footer row: label, icon name and the callback run when it is activated.
pub struct FooterAction {
    pub label: String,
    pub icon_name: String,
    pub callback: Rc<dyn Fn(&gtk::Widget)>,
}

impl FooterAction {
    pub fn new(label: &str, icon_name: &str, callback: Rc<dyn Fn(&gtk::Widget)>) -> Self {
        Self {
            label: label.to_string(),
            icon_name: icon_name.to_string(),
            callback,
        }
    }
}

static NEXT_LAYOUT_ID: AtomicU64 = AtomicU64::new(1);

thread_local! {
    static ROW_ITEMS: RefCell<HashMap<(u64, usize), Rc<SidebarItem>>> =
        RefCell::new(HashMap::new());
    static FOOTER_ACTIONS: RefCell<HashMap<(u64, usize), Rc<dyn Fn(&gtk::Widget)>>> =
        RefCell::new(HashMap::new());
}

fn row_key(row: &gtk::ListBoxRow) -> usize {
    row.as_ptr() as usize
}

/// `SidebarLayout`: left navigation, right content area.
pub struct SidebarLayout {
    id: u64,
    root: gtk::Box,
    listbox: gtk::ListBox,
    content_view: gtk::Box,
    rows_by_id: RefCell<HashMap<String, gtk::ListBoxRow>>,
    empty_placeholder_builder: RefCell<Option<Rc<dyn Fn() -> gtk::Widget>>>,
}

impl SidebarLayout {
    pub fn new(footer_actions: Option<Vec<FooterAction>>) -> Self {
        let id = NEXT_LAYOUT_ID.fetch_add(1, Ordering::Relaxed);

        let root = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        root.set_hexpand(true);
        root.set_halign(gtk::Align::Fill);

        let sidebar = styled(
            {
                let sidebar = gtk::Box::new(gtk::Orientation::Vertical, 0);
                sidebar.set_hexpand(false);
                sidebar.set_halign(gtk::Align::Start);
                sidebar.set_size_request(SIDEBAR_WIDTH, -1);
                sidebar
            },
            &["sidebar"],
        );

        let scrolled = gtk::ScrolledWindow::new(None::<&gtk::Adjustment>, None::<&gtk::Adjustment>);
        scrolled.set_hscrollbar_policy(gtk::PolicyType::Never);
        let listbox = gtk::ListBox::new();
        listbox.set_selection_mode(gtk::SelectionMode::Single);
        listbox.set_activate_on_single_click(true);
        listbox.connect_row_selected(move |_, row| {
            let Some(row) = row else {
                return;
            };
            let item = ROW_ITEMS.with(|items| items.borrow().get(&(id, row_key(row))).cloned());
            if let Some(item) = item {
                if let Some(on_activate) = &item.on_activate {
                    if item.selectable {
                        on_activate(&item);
                    }
                }
            }
        });
        scrolled.add(&listbox);
        sidebar.pack_start(&scrolled, true, true, 0);

        let layout = Self {
            id,
            root,
            listbox,
            content_view: gtk::Box::new(gtk::Orientation::Vertical, 0),
            rows_by_id: RefCell::new(HashMap::new()),
            empty_placeholder_builder: RefCell::new(None),
        };

        if let Some(actions) = footer_actions.filter(|actions| !actions.is_empty()) {
            let divider = gtk::Separator::new(gtk::Orientation::Horizontal);
            sidebar.pack_start(&divider, false, false, 0);
            let footer = layout.create_footer_actions(actions);
            sidebar.pack_start(&footer, false, false, 0);
        }

        layout.root.pack_start(&sidebar, false, false, 0);

        let separator = gtk::Separator::new(gtk::Orientation::Vertical);
        layout.root.pack_start(&separator, false, false, 0);

        layout.content_view.set_hexpand(true);
        layout.content_view.set_halign(gtk::Align::Fill);
        layout.root.pack_start(&layout.content_view, true, true, 0);

        layout
    }

    pub fn widget(&self) -> &gtk::Box {
        &self.root
    }

    /// `set_items`: render the sidebar entries, optionally selecting one.
    pub fn set_items(&self, items: Vec<SidebarItem>, active_item_id: Option<&str>) {
        for child in self.listbox.children() {
            self.listbox.remove(&child);
        }
        self.rows_by_id.borrow_mut().clear();
        let id = self.id;
        ROW_ITEMS.with(|rows| {
            rows.borrow_mut()
                .retain(|(layout_id, _), _| *layout_id != id)
        });

        let mut has_items = false;
        for item in items {
            let (item_id, row) = self.create_sidebar_item_row(item);
            self.listbox.add(&row);
            self.rows_by_id.borrow_mut().insert(item_id, row);
            has_items = true;
        }

        if !has_items {
            let builder = self.empty_placeholder_builder.borrow().clone();
            if let Some(builder) = builder {
                let placeholder = self.create_placeholder_row(builder);
                self.listbox.add(&placeholder);
            }
        }

        self.listbox.show_all();

        // An empty id is falsy in Python, so it clears the selection instead of
        // looking up a row that cannot exist.
        match active_item_id.filter(|item_id| !item_id.is_empty()) {
            Some(active_item_id) => self.select_item(Some(active_item_id)),
            None => self.listbox.unselect_all(),
        }
    }

    /// `select_item`: select a sidebar item by id, or clear the selection.
    pub fn select_item(&self, item_id: Option<&str>) {
        let Some(item_id) = item_id else {
            self.listbox.unselect_all();
            return;
        };
        let row = self.rows_by_id.borrow().get(item_id).cloned();
        if let Some(row) = row {
            self.listbox.select_row(Some(&row));
        }
    }

    /// `set_empty_placeholder_builder`: factory for the empty-list row.
    pub fn set_empty_placeholder_builder(&self, builder: Option<Rc<dyn Fn() -> gtk::Widget>>) {
        *self.empty_placeholder_builder.borrow_mut() = builder;
    }

    /// `clear_content`: drop everything from the content view.
    pub fn clear_content(&self) {
        for child in self.content_view.children() {
            self.content_view.remove(&child);
        }
    }

    /// `set_content`: show `widget` in the content area.
    pub fn set_content(&self, widget: &impl IsA<gtk::Widget>) {
        self.clear_content();
        self.content_view.pack_start(widget, true, true, 0);
        self.content_view.show_all();
    }

    fn create_footer_actions(&self, actions: Vec<FooterAction>) -> gtk::ListBox {
        let footer_listbox = gtk::ListBox::new();
        footer_listbox.set_selection_mode(gtk::SelectionMode::None);
        footer_listbox.set_activate_on_single_click(true);
        footer_listbox.set_margin_top(6);
        footer_listbox.set_margin_bottom(6);

        for action in actions {
            let row = create_action_row(&action.label, &action.icon_name);
            FOOTER_ACTIONS.with(|callbacks| {
                callbacks
                    .borrow_mut()
                    .insert((self.id, row_key(&row.row)), Rc::clone(&action.callback));
            });
            footer_listbox.add(&row.row);
        }

        let id = self.id;
        footer_listbox.connect_row_activated(move |_, row| {
            let callback = FOOTER_ACTIONS
                .with(|callbacks| callbacks.borrow().get(&(id, row_key(row))).cloned());
            if let Some(callback) = callback {
                let widget: gtk::Widget = row.clone().upcast();
                callback(&widget);
            }
        });
        footer_listbox.show_all();

        footer_listbox
    }

    fn create_sidebar_item_row(&self, item: SidebarItem) -> (String, gtk::ListBoxRow) {
        let item = Rc::new(item);
        let item_id = item.id.clone();
        let row = DataListBoxRow::new(&item_id);
        row.row.set_selectable(item.selectable);
        row.row.set_activatable(item.selectable);
        row.row.set_can_focus(item.selectable);

        let content = build_sidebar_item_content(&item);
        row.row.add(&content);

        ROW_ITEMS.with(|rows| {
            rows.borrow_mut()
                .insert((self.id, row_key(&row.row)), Rc::clone(&item));
        });
        (item_id, row.row)
    }

    fn create_placeholder_row(&self, builder: Rc<dyn Fn() -> gtk::Widget>) -> gtk::ListBoxRow {
        let row = gtk::ListBoxRow::new();
        row.set_selectable(false);
        row.set_can_focus(false);
        row.set_activatable(false);
        row.add(&builder());
        row
    }
}

fn create_action_row(label: &str, icon_name: &str) -> DataListBoxRow {
    let row = DataListBoxRow::new(&format!(
        "action-{}",
        label.to_lowercase().replace(' ', "-")
    ));
    row.row.set_selectable(false);
    row.row.set_can_focus(true);
    row.row.set_activatable(true);
    row.row.set_tooltip_text(Some(label));

    let action_box = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    action_box.set_margin_top(2);
    action_box.set_margin_bottom(2);
    action_box.set_margin_start(8);
    action_box.set_margin_end(8);

    let icon = gtk::Image::from_icon_name(Some(icon_name), gtk::IconSize::Menu);
    icon.set_pixel_size(18);
    action_box.pack_start(&icon, false, false, 0);

    let label_widget = styled(
        {
            let label_widget = gtk::Label::new(Some(label));
            label_widget.set_halign(gtk::Align::Start);
            label_widget
        },
        &["sidebar-item-name"],
    );
    action_box.pack_start(&label_widget, true, true, 0);

    row.row.add(&action_box);
    row.row.set_margin_bottom(2);
    row.row.set_margin_top(2);
    row
}

fn build_sidebar_item_content(item: &SidebarItem) -> gtk::Widget {
    let content = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    content.set_margin(8);
    item.icon.set_valign(gtk::Align::Center);
    item.icon.set_halign(gtk::Align::Center);
    content.pack_start(&item.icon, false, false, 0);

    let text_box = gtk::Box::new(gtk::Orientation::Vertical, 2);
    text_box.set_hexpand(true);

    let name_label = styled(
        {
            let name_label = gtk::Label::new(Some(&item.name));
            name_label.set_halign(gtk::Align::Start);
            name_label.set_ellipsize(gtk::pango::EllipsizeMode::End);
            name_label
        },
        &["sidebar-item-name"],
    );
    text_box.pack_start(&name_label, false, false, 0);

    // Empty strings are falsy in Python, so they mean "no description"/"no badge".
    if let Some(description) = item.description.as_deref().filter(|text| !text.is_empty()) {
        let description_label = styled(
            {
                let description_label = gtk::Label::new(Some(description));
                description_label.set_halign(gtk::Align::Start);
                description_label.set_ellipsize(gtk::pango::EllipsizeMode::End);
                description_label
            },
            &["dim-label", "sidebar-item-description"],
        );
        text_box.pack_start(&description_label, false, false, 0);
        text_box.set_valign(gtk::Align::Start);
        name_label.set_valign(gtk::Align::Start);
    } else {
        text_box.set_valign(gtk::Align::Center);
        name_label.set_valign(gtk::Align::Center);
    }

    content.pack_start(&text_box, true, true, 0);

    if let Some(label) = item.label.as_deref().filter(|text| !text.is_empty()) {
        let label_widget = gtk::Label::new(Some(label));
        label_widget.set_halign(gtk::Align::Center);
        label_widget.set_valign(gtk::Align::Center);
        let mut class_names = vec!["status-badge".to_string()];
        if item.label_style_classes.is_empty() {
            class_names.push(label.to_string());
        } else {
            class_names.extend(item.label_style_classes.iter().cloned());
        }
        let class_names: Vec<&str> = class_names.iter().map(String::as_str).collect();
        styled(label_widget.clone(), &class_names);
        content.pack_start(&label_widget, false, false, 0);
    }

    content.upcast()
}
