//! Extensions page, mirroring `ulauncher/ui/preferences/views/extensions.py`.

use std::cell::RefCell;
use std::rc::{Rc, Weak};

use indexmap::IndexMap;

use gtk::prelude::*;

use crate::data::{py_int, py_str, py_truthy};
use crate::extension_record::{ExtensionRecord, Preference};
use crate::extension_service::ext_service;
use crate::json::Json;
use crate::launch_detached::open_detached;
use crate::scheduling;
use crate::ui::preferences::utils::ext_handlers::ExtensionHandlers;
use crate::ui::preferences::utils::ext_utils::{
    autofmt_pango_code_block, get_error_message, get_status_str, ExtStatus,
};
use crate::ui::preferences::utils::sidebar_layout::{FooterAction, SidebarItem, SidebarLayout};
use crate::ui::preferences::views::{
    file_uri, format_local_date, get_window_for_widget, icon_image, start_spinner_button_animation,
    styled, BaseView, TextArea, ICON_SIZE_L, ICON_SIZE_M,
};

const REFRESH_INTERVAL: f64 = 1.0;

/// The widget a manifest preference is edited with.
enum PrefWidget {
    Checkbox(gtk::CheckButton),
    Spin(gtk::SpinButton),
    Combo(gtk::ComboBoxText),
    Entry(gtk::Entry),
    Text(TextArea),
}

/// `ExtensionsView`: extension list, details and preferences.
pub struct ExtensionsView {
    root: gtk::Box,
    layout: SidebarLayout,
    handlers: ExtensionHandlers,
    this: Weak<ExtensionsView>,
    extension_cache: RefCell<IndexMap<String, (String, ExtStatus, String)>>,
    active_ext: RefCell<Option<ExtensionRecord>>,
    keyword_inputs: RefCell<IndexMap<String, gtk::Entry>>,
    pref_widgets: RefCell<IndexMap<String, PrefWidget>>,
    save_button: RefCell<Option<gtk::Button>>,
    reload_loop: Rc<RefCell<Option<scheduling::Context>>>,
}

impl ExtensionsView {
    pub fn new() -> Rc<Self> {
        Rc::new_cyclic(|this: &Weak<ExtensionsView>| {
            let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
            root.set_hexpand(true);
            root.set_halign(gtk::Align::Fill);

            let handlers = ExtensionHandlers::new(&root);
            let layout = SidebarLayout::new(Some(vec![
                FooterAction::new("Add extension", "list-add-symbolic", {
                    let this = this.clone();
                    Rc::new(move |_widget: &gtk::Widget| {
                        if let Some(view) = this.upgrade() {
                            view.on_add_extension();
                        }
                    }) as Rc<dyn Fn(&gtk::Widget)>
                }),
                FooterAction::new(
                    "Discover extensions",
                    "system-search-symbolic",
                    Rc::new(|_widget: &gtk::Widget| {
                        open_detached("https://ext.ulauncher.io/?versions=2%2C3")
                    }),
                ),
                FooterAction::new(
                    "Develop your own",
                    "text-x-generic-symbolic",
                    Rc::new(|_widget: &gtk::Widget| open_detached("https://docs.ulauncher.io")),
                ),
            ]));
            root.pack_start(layout.widget(), true, true, 0);

            let view = Self {
                root,
                layout,
                handlers,
                this: this.clone(),
                extension_cache: RefCell::new(IndexMap::new()),
                active_ext: RefCell::new(None),
                keyword_inputs: RefCell::new(IndexMap::new()),
                pref_widgets: RefCell::new(IndexMap::new()),
                save_button: RefCell::new(None),
                reload_loop: Rc::new(RefCell::new(None)),
            };

            view.load_extension_list();
            view.show_placeholder();
            view.start_reload_loop();
            view
        })
    }

    fn scale_factor(&self) -> i32 {
        self.root.scale_factor()
    }

    /// The refresh loop stops once the view or its toplevel window is gone.
    fn start_reload_loop(&self) {
        let weak = self.this.clone();
        let reload_loop = Rc::clone(&self.reload_loop);
        let context = scheduling::interval(REFRESH_INTERVAL, move || {
            let Some(view) = weak.upgrade() else {
                return;
            };
            let toplevel = get_window_for_widget(&view.root);
            let has_window = toplevel
                .as_ref()
                .and_then(|window| window.window())
                .is_some();
            if !has_window {
                let context = reload_loop.borrow_mut().take();
                if let Some(context) = context {
                    context.cancel();
                }
                return;
            }
            view.load_extension_list();
        });
        *self.reload_loop.borrow_mut() = Some(context);
    }

    /// `_list_has_changes`: refresh the cache, reporting whether it changed.
    fn list_has_changes(&self) -> bool {
        let service = ext_service();
        let registry = service.registry();
        let mut extension_cache: IndexMap<String, (String, ExtStatus, String)> = IndexMap::new();
        for ext in registry.iterate(true) {
            let status = get_status_str(
                ext.has_error(),
                ext.is_enabled(),
                service.is_running(&ext),
                ext.is_preview(),
            );
            extension_cache.insert(
                ext.id.clone(),
                (
                    ext.display_manifest().name(),
                    status,
                    ext.get_icon_value(None),
                ),
            );
        }

        if *self.extension_cache.borrow() == extension_cache {
            return false;
        }
        *self.extension_cache.borrow_mut() = extension_cache;
        true
    }

    /// `_load_extension_list`.
    fn load_extension_list(&self) {
        if !self.list_has_changes() {
            return;
        }

        let extension_cache = self.extension_cache.borrow().clone();
        let mut items = Vec::new();
        for (ext_id, (name, status, icon_path)) in &extension_cache {
            let icon = icon_image(icon_path, ICON_SIZE_M, self.scale_factor());

            // Only show status badge if not "on" (enabled extensions don't need a badge)
            let display_status = (*status != ExtStatus::On).then(|| status.as_str());
            let status_classes: Vec<&str> = if display_status.is_some() {
                vec![status.as_str()]
            } else {
                Vec::new()
            };

            let this = self.this.clone();
            items.push(
                SidebarItem::new(ext_id, &icon, name)
                    .with_optional_label(display_status)
                    .with_label_style_classes(&status_classes)
                    .with_on_activate(Rc::new(move |item: &SidebarItem| {
                        if let Some(view) = this.upgrade() {
                            view.on_extension_item_activated(item);
                        }
                    })),
            );
        }

        self.layout.set_empty_placeholder_builder(Some(Rc::new(|| {
            let label = styled(
                gtk::Label::new(Some("No extensions installed")),
                &["caption", "dim-label"],
            );
            label.set_margin_top(30);
            label.set_margin_bottom(30);
            label.upcast()
        })));

        let active_ext_id = self.active_ext.borrow().as_ref().map(|ext| ext.id.clone());
        self.layout.set_items(items, active_ext_id.as_deref());
    }

    /// `_on_extension_item_activated`.
    fn on_extension_item_activated(&self, item: &SidebarItem) {
        let active_ext_id = self.active_ext.borrow().as_ref().map(|ext| ext.id.clone());
        if active_ext_id.as_deref() == Some(item.id.as_str()) {
            return;
        }

        let ext = ext_service().registry().get(&item.id);
        match ext {
            Some(ext) => {
                *self.active_ext.borrow_mut() = Some(ext.clone());
                self.show_extension_details(&ext);
            }
            None => {
                *self.active_ext.borrow_mut() = None;
                self.show_placeholder();
            }
        }
    }

    /// `_show_placeholder`.
    fn show_placeholder(&self) {
        *self.save_button.borrow_mut() = None;

        let has_extensions = !self.extension_cache.borrow().is_empty();
        let (heading, hint) = if has_extensions {
            (
                "Select an extension to view details",
                "Choose an extension from the list to configure it.",
            )
        } else {
            (
                "Install your first extension",
                "Click the Add Extension button in the sidebar to install an extension.",
            )
        };

        let placeholder_box = gtk::Box::new(gtk::Orientation::Vertical, 10);
        placeholder_box.set_valign(gtk::Align::Center);
        placeholder_box.set_halign(gtk::Align::Center);
        placeholder_box.set_margin(30);

        let heading_label = styled(gtk::Label::new(Some(heading)), &["title-3"]);
        heading_label.set_halign(gtk::Align::Center);
        let hint_label = styled(gtk::Label::new(Some(hint)), &["body", "dim-label"]);
        hint_label.set_halign(gtk::Align::Center);
        hint_label.set_line_wrap(true);

        placeholder_box.pack_start(&heading_label, false, false, 0);
        placeholder_box.pack_start(&hint_label, false, false, 0);

        self.layout.set_content(&placeholder_box);
    }

    /// `_show_extension_details`.
    fn show_extension_details(&self, ext: &ExtensionRecord) {
        *self.save_button.borrow_mut() = None;

        // Container for fixed header and scrollable content
        let container = gtk::Box::new(gtk::Orientation::Vertical, 0);

        let header_box = gtk::Box::new(gtk::Orientation::Vertical, 15);
        header_box.set_margin(20);
        header_box.set_margin_bottom(0);
        header_box.pack_start(&self.create_extension_header(ext), false, false, 0);
        header_box.pack_start(
            &gtk::Separator::new(gtk::Orientation::Horizontal),
            false,
            false,
            0,
        );
        container.pack_start(&header_box, false, false, 0);

        let scrolled = gtk::ScrolledWindow::new(None::<&gtk::Adjustment>, None::<&gtk::Adjustment>);
        scrolled.set_hscrollbar_policy(gtk::PolicyType::Never);
        let details_box = gtk::Box::new(gtk::Orientation::Vertical, 15);
        details_box.set_margin(20);
        details_box.set_margin_top(15);

        details_box.pack_start(&self.create_extension_status_info(ext), false, false, 0);
        details_box.pack_start(&self.create_error_section(ext), false, false, 0);
        details_box.pack_start(
            &self.create_installation_instructions_section(ext),
            false,
            false,
            0,
        );
        details_box.pack_start(&self.create_triggers_section(ext), false, false, 0);
        details_box.pack_start(&self.create_preferences_section(ext), false, false, 0);

        scrolled.add(&details_box);
        container.pack_start(&scrolled, true, true, 0);

        self.layout.set_content(&container);
    }

    /// `_create_extension_header`.
    fn create_extension_header(&self, ext: &ExtensionRecord) -> gtk::Box {
        let header_box = gtk::Box::new(gtk::Orientation::Horizontal, 20);

        let left_box = gtk::Box::new(gtk::Orientation::Horizontal, 20);
        let icon_image = icon_image(&ext.get_icon_value(None), ICON_SIZE_L, self.scale_factor());
        left_box.pack_start(&icon_image, false, false, 0);

        let info_box = gtk::Box::new(gtk::Orientation::Vertical, 5);
        let (name_box, secondary_info_box) = self.create_name_toggle_column(ext);
        info_box.pack_start(&name_box, false, false, 0);
        if let Some(secondary_info_box) = secondary_info_box {
            info_box.pack_start(&secondary_info_box, false, false, 0);
        }
        left_box.pack_start(&info_box, true, true, 0);

        header_box.pack_start(&left_box, true, true, 0);
        header_box.pack_end(&self.create_header_buttons(ext), false, false, 0);

        header_box
    }

    /// `_create_name_toggle_column`.
    fn create_name_toggle_column(&self, ext: &ExtensionRecord) -> (gtk::Box, Option<gtk::Box>) {
        let manifest = ext.display_manifest();

        let name_box = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        let name_label = styled(gtk::Label::new(Some(&manifest.name())), &["title"]);
        name_label.set_halign(gtk::Align::Start);
        name_box.pack_start(&name_label, false, false, 0);

        let secondary_info_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
        secondary_info_box.set_valign(gtk::Align::End);

        let authors = manifest.authors();
        if !authors.is_empty() {
            let authors_label = styled(
                gtk::Label::new(Some(&format!("by {authors}"))),
                &["caption", "dim-label"],
            );
            authors_label.set_halign(gtk::Align::Start);
            secondary_info_box.pack_start(&authors_label, false, false, 0);
        }

        // Add updated date (commit time)
        let commit_time = ext.state().get_str_or("commit_time", "");
        if !commit_time.is_empty() {
            // astimezone() reads pre-6.0 records too - those were stored naive in local time
            if let Some(updated_date) = format_local_date(&commit_time) {
                let updated_row = styled(
                    gtk::Label::new(Some(&format!("updated on {updated_date}"))),
                    &["caption", "dim-label"],
                );
                updated_row.set_halign(gtk::Align::Start);
                secondary_info_box.pack_start(&updated_row, false, false, 0);
            }
        }

        let has_secondary_info = !secondary_info_box.children().is_empty();
        (name_box, has_secondary_info.then_some(secondary_info_box))
    }

    /// `_create_extension_status_info`.
    fn create_extension_status_info(&self, ext: &ExtensionRecord) -> gtk::Box {
        let container = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        container.set_halign(gtk::Align::Center);

        let mut parts: Vec<gtk::Widget> = Vec::new();

        // Repository URL (if available)
        let website_url = ext.website_url();
        if !website_url.is_empty() {
            let display_url = website_url.replace("https://", "").replace("http://", "");
            let repo_link = gtk::LinkButton::with_label(&website_url, &display_url);
            repo_link.set_halign(gtk::Align::Center);
            // Enable ellipsis on the internal label to handle long URLs
            if let Some(label) = repo_link
                .child()
                .and_then(|child| child.downcast::<gtk::Label>().ok())
            {
                label.set_ellipsize(gtk::pango::EllipsizeMode::End);
            }
            parts.push(repo_link.upcast());
        }

        // Labelled rather than spelled out, so it doesn't crowd the repository URL
        let issues_url = ext.issues_url();
        if !issues_url.is_empty() {
            let issues_link = gtk::LinkButton::with_label(&issues_url, "issue tracker");
            issues_link.set_halign(gtk::Align::Center);
            parts.push(issues_link.upcast());
        }

        // Installation status
        let status_text = if ext.is_manageable() {
            "user installed"
        } else {
            "externally managed"
        };
        parts.push(
            styled(
                gtk::Label::new(Some(status_text)),
                &["caption", "dim-label"],
            )
            .upcast(),
        );

        // Open source location link
        let folder_link =
            gtk::LinkButton::with_label(&file_uri(&ext.path), "installation location");
        folder_link.set_halign(gtk::Align::Center);
        let folder_box = gtk::Box::new(gtk::Orientation::Horizontal, 3);
        let folder_icon = styled(gtk::Label::new(Some("📁")), &["caption"]);
        folder_box.pack_start(&folder_icon, false, false, 0);
        folder_box.pack_start(&folder_link, false, false, 0);
        folder_box.set_halign(gtk::Align::Center);
        parts.push(folder_box.upcast());

        // Add parts with bullet separators
        for (index, part) in parts.iter().enumerate() {
            if index > 0 {
                let bullet = styled(gtk::Label::new(Some(" • ")), &["caption", "dim-label"]);
                container.pack_start(&bullet, false, false, 0);
            }
            container.pack_start(part, false, false, 0);
        }

        container
    }

    /// `_create_header_buttons`.
    fn create_header_buttons(&self, ext: &ExtensionRecord) -> gtk::Box {
        let button_box = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        button_box.set_valign(gtk::Align::Center);

        let is_enabled = ext.is_enabled();
        let toggle_switch = styled(gtk::Switch::new(), &["small-switch"]);
        toggle_switch.set_vexpand(false);
        toggle_switch.set_valign(gtk::Align::Center);
        toggle_switch.set_tooltip_text(Some(if is_enabled { "Disable" } else { "Enable" }));
        toggle_switch.set_active(is_enabled);
        {
            let this = self.this.clone();
            let ext = ext.clone();
            toggle_switch.connect_state_set(move |_switch, state| {
                if let Some(view) = this.upgrade() {
                    view.handlers.toggle_extension(state, &ext);
                }
                glib::Propagation::Proceed
            });
        }
        button_box.pack_start(&toggle_switch, false, false, 0);

        let save_button = styled(gtk::Button::with_label("Save"), &["suggested-action"]);
        save_button.set_sensitive(false);
        {
            let this = self.this.clone();
            save_button.connect_clicked(move |_| {
                if let Some(view) = this.upgrade() {
                    view.save_changes();
                }
            });
        }
        *self.save_button.borrow_mut() = Some(save_button.clone());
        button_box.pack_start(&save_button, false, false, 0);

        if ext.is_manageable() && !ext.update_url().is_empty() {
            let update_button = gtk::Button::with_label("Check Updates");
            {
                let this = self.this.clone();
                let ext = ext.clone();
                update_button.connect_clicked(move |button| {
                    if let Some(view) = this.upgrade() {
                        view.on_check_updates(button, &ext);
                    }
                });
            }
            button_box.pack_start(&update_button, false, false, 0);
        }

        if ext.is_manageable() {
            let remove_button = styled(gtk::Button::with_label("Remove"), &["destructive-action"]);
            {
                let this = self.this.clone();
                let ext = ext.clone();
                remove_button.connect_clicked(move |_| {
                    if let Some(view) = this.upgrade() {
                        view.on_remove_extension(&ext);
                    }
                });
            }
            button_box.pack_start(&remove_button, false, false, 0);
        }

        button_box
    }

    /// `_create_installation_instructions_section`.
    fn create_installation_instructions_section(&self, ext: &ExtensionRecord) -> gtk::Box {
        let container = gtk::Box::new(gtk::Orientation::Vertical, 0);

        let instructions = ext.display_manifest().instructions();
        if !instructions.trim().is_empty() {
            let instructions_container = styled(
                gtk::Box::new(gtk::Orientation::Vertical, 0),
                &["ext-installation-instructions"],
            );

            // Auto-expand if there's an error
            let instructions_expander = gtk::Expander::new(Some("Installation instructions"));
            instructions_expander.set_expanded(ext.has_error());

            let instructions_label =
                gtk::Label::new(Some(&autofmt_pango_code_block(&instructions)));
            instructions_label.set_use_markup(true);
            instructions_label.set_selectable(true);
            instructions_label.set_margin(10);
            instructions_label.set_halign(gtk::Align::Start);
            instructions_label.set_line_wrap(true);

            instructions_expander.add(&instructions_label);
            instructions_container.add(&instructions_expander);
            container.pack_start(&instructions_container, false, false, 0);
        }

        container
    }

    /// `_create_triggers_section`.
    fn create_triggers_section(&self, ext: &ExtensionRecord) -> gtk::Box {
        let container = gtk::Box::new(gtk::Orientation::Vertical, 0);

        // Reset widgets for this extension
        *self.keyword_inputs.borrow_mut() = IndexMap::new();

        for (trigger_id, trigger) in ext.triggers() {
            let keyword = trigger.get_str_or("keyword", "");
            if keyword.is_empty() {
                continue;
            }

            let trigger_box = gtk::Box::new(gtk::Orientation::Vertical, 5);

            let keyword_label = styled(
                gtk::Label::new(Some(&format!("{} keyword", trigger.get_str_or("name", "")))),
                &["body"],
            );
            keyword_label.set_halign(gtk::Align::Start);
            trigger_box.pack_start(&keyword_label, false, false, 0);

            let keyword_entry = gtk::Entry::new();
            keyword_entry.set_text(&keyword);
            keyword_entry.set_placeholder_text(Some("Enter keyword..."));
            keyword_entry.set_width_chars(20);
            connect_setting_change(&self.this, &keyword_entry);
            trigger_box.pack_start(&keyword_entry, false, false, 0);

            let description = trigger.get_str_or("description", "");
            if !description.is_empty() {
                let footnotes_label = styled(
                    gtk::Label::new(Some(&autofmt_pango_code_block(&description))),
                    &["caption", "dim-label"],
                );
                footnotes_label.set_use_markup(true);
                footnotes_label.set_halign(gtk::Align::Start);
                trigger_box.pack_start(&footnotes_label, false, false, 0);
            }

            self.keyword_inputs
                .borrow_mut()
                .insert(trigger_id, keyword_entry);
            container.pack_start(&trigger_box, false, false, 0);
        }

        container
    }

    /// `_create_preferences_section`.
    fn create_preferences_section(&self, ext: &ExtensionRecord) -> gtk::Box {
        let container = gtk::Box::new(gtk::Orientation::Vertical, 0);

        // Reset widgets for this extension
        *self.pref_widgets.borrow_mut() = IndexMap::new();

        for (pref_id, pref) in ext.preferences() {
            let pref_box = styled(
                gtk::Box::new(gtk::Orientation::Vertical, 5),
                &["ext-pref-box"],
            );

            let pref_name = label_text(pref.get("name"), &pref_id);
            let pref_type = match pref.get("type") {
                Some(value) => py_str(value),
                None => "input".to_string(),
            };

            if pref_type == "checkbox" {
                let checkbox = gtk::CheckButton::new();
                checkbox.set_label(&pref_name);
                checkbox.set_active(pref.get("value").map(py_truthy).unwrap_or(false));
                connect_setting_change_toggled(&self.this, &checkbox);
                self.pref_widgets
                    .borrow_mut()
                    .insert(pref_id, PrefWidget::Checkbox(checkbox.clone()));
                pref_box.pack_start(&checkbox, false, false, 0);
            } else {
                let label = styled(gtk::Label::new(Some(&pref_name)), &["body"]);
                label.set_halign(gtk::Align::Start);
                pref_box.pack_start(&label, false, false, 0);

                let description = label_text(pref.get("description"), "");
                if !description.is_empty() {
                    let desc_label = styled(
                        gtk::Label::new(Some(&autofmt_pango_code_block(&description))),
                        &["caption", "dim-label"],
                    );
                    desc_label.set_halign(gtk::Align::Start);
                    desc_label.set_line_wrap(true);
                    desc_label.set_use_markup(true);
                    pref_box.pack_start(&desc_label, false, false, 0);
                }

                if let Some(widget) = self.create_preference_widget(&pref_id, &pref, &pref_type) {
                    pref_box.pack_start(&widget, false, false, 0);
                }
            }

            container.pack_start(&pref_box, false, false, 0);
        }

        container
    }

    /// `_create_preference_widget`.
    fn create_preference_widget(
        &self,
        pref_id: &str,
        pref: &Preference,
        pref_type: &str,
    ) -> Option<gtk::Widget> {
        match pref_type {
            "number" => {
                let value = py_number(pref.get("value"), true);
                let lower = py_number(pref.get("min"), false);
                let upper = match pref.get("max") {
                    Some(Json::Null) | None => i32::MAX as f64,
                    Some(value) => py_number(Some(value), false),
                };
                let adjustment = gtk::Adjustment::new(value, lower, upper, 1.0, 0.0, 0.0);
                let spin = gtk::SpinButton::new(Some(&adjustment), 1.0, 0);
                {
                    let this = self.this.clone();
                    spin.connect_value_changed(move |_| {
                        if let Some(view) = this.upgrade() {
                            view.on_setting_change();
                        }
                    });
                }
                self.pref_widgets
                    .borrow_mut()
                    .insert(pref_id.to_string(), PrefWidget::Spin(spin.clone()));
                Some(spin.upcast())
            }
            "select" => Some(self.create_select_widget(pref_id, pref).upcast()),
            "text" => Some(self.create_text_widget(pref_id, pref)),
            "input" => {
                let entry = gtk::Entry::new();
                entry.set_text(&value_text(pref.get("value")));
                connect_setting_change(&self.this, &entry);
                self.pref_widgets
                    .borrow_mut()
                    .insert(pref_id.to_string(), PrefWidget::Entry(entry.clone()));
                Some(entry.upcast())
            }
            _ => {
                log::warn!("Unknown preference type: {pref_type}");
                None
            }
        }
    }

    /// `_create_select_widget`.
    fn create_select_widget(&self, pref_id: &str, pref: &Preference) -> gtk::ComboBoxText {
        let options = pref
            .get("options")
            .and_then(Json::as_array)
            .cloned()
            .unwrap_or_default();
        let current_value = value_text(pref.get("value"));
        let mut active_index: Option<u32> = None;
        let combo = gtk::ComboBoxText::new();
        combo.set_wrap_width(1);

        for (index, option) in options.iter().enumerate() {
            match option {
                // Handle object with "text" and "value" keys
                Json::Object(option) => {
                    let value = match option.get("value") {
                        Some(value) => py_str(value),
                        None => String::new(),
                    };
                    let text = match option.get("text") {
                        Some(text) => py_str(text),
                        None => value.clone(),
                    };
                    combo.append(Some(&value), &text);
                    if value == current_value {
                        active_index = Some(index as u32);
                    }
                }
                // Handle simple string options
                other => {
                    let option_str = py_str(other);
                    combo.append_text(&option_str);
                    if option_str == current_value {
                        active_index = Some(index as u32);
                    }
                }
            }
        }

        if let Some(active_index) = active_index {
            combo.set_active(Some(active_index));
        }
        {
            let this = self.this.clone();
            combo.connect_changed(move |_| {
                if let Some(view) = this.upgrade() {
                    view.on_setting_change();
                }
            });
        }
        self.pref_widgets
            .borrow_mut()
            .insert(pref_id.to_string(), PrefWidget::Combo(combo.clone()));
        combo
    }

    /// `_create_text_widget`.
    fn create_text_widget(&self, pref_id: &str, pref: &Preference) -> gtk::Widget {
        let scroll_container =
            gtk::ScrolledWindow::new(None::<&gtk::Adjustment>, None::<&gtk::Adjustment>);
        scroll_container.set_hscrollbar_policy(gtk::PolicyType::Never);

        let textview = TextArea::new();
        {
            let view = textview.widget();
            view.set_top_margin(10);
            view.set_bottom_margin(10);
            view.set_left_margin(10);
            view.set_right_margin(10);
            view.set_wrap_mode(gtk::WrapMode::Word);
        }
        textview.set_text(&value_text(pref.get("value")));
        scroll_container.add(textview.widget());
        {
            let this = self.this.clone();
            textview.buffer().connect_changed(move |_| {
                if let Some(view) = this.upgrade() {
                    view.on_setting_change();
                }
            });
        }
        self.pref_widgets
            .borrow_mut()
            .insert(pref_id.to_string(), PrefWidget::Text(textview));
        scroll_container.upcast()
    }

    /// `_create_error_section`.
    fn create_error_section(&self, ext: &ExtensionRecord) -> gtk::Box {
        let container = gtk::Box::new(gtk::Orientation::Vertical, 0);

        if let Some(error) = ext.get_error() {
            let error_box = gtk::Box::new(gtk::Orientation::Vertical, 10);
            error_box.set_margin(10);
            // Create appropriate error message based on type
            let message_text = get_error_message(&error, &ext.website_url(), &ext.issues_url());

            // Create warning-style container
            let warning_frame = styled(
                gtk::Box::new(gtk::Orientation::Vertical, 0),
                &["ext-error-box"],
            );

            let error_label = gtk::Label::new(Some(&message_text));
            error_label.set_use_markup(true);
            error_label.set_halign(gtk::Align::Start);
            error_label.set_line_wrap(true);
            error_label.set_selectable(true);
            error_label.set_max_width_chars(80);
            error_label.connect_activate_link(|_label, uri| {
                open_detached(uri);
                glib::Propagation::Stop
            });

            warning_frame.pack_start(&error_label, false, false, 0);
            error_box.pack_start(&warning_frame, false, false, 0);
            container.pack_start(&error_box, false, false, 0);
        }

        container
    }

    /// `_on_setting_change`.
    fn on_setting_change(&self) {
        let save_button = self.save_button.borrow().clone();
        if let Some(save_button) = save_button {
            save_button.set_sensitive(true);
        }
    }

    /// `_on_add_extension`.
    fn on_add_extension(&self) {
        let this = self.this.clone();
        let after_add_extension: Rc<dyn Fn(&ExtensionRecord)> = Rc::new(move |ext| {
            if let Some(view) = this.upgrade() {
                {
                    let mut active_ext = view.active_ext.borrow_mut();
                    *active_ext = Some(ext.clone());
                }
                view.load_extension_list();
                view.show_extension_details(ext);
            }
        });

        self.layout.select_item(None);
        self.handlers.add_extension(after_add_extension);
    }

    /// `_on_check_updates`.
    fn on_check_updates(&self, button: &gtk::Button, ext: &ExtensionRecord) {
        let stop_spinner_button_animation = start_spinner_button_animation(button);
        self.handlers
            .check_updates(ext, stop_spinner_button_animation);
    }

    /// `on_remove_extension`.
    fn on_remove_extension(&self, ext: &ExtensionRecord) {
        let this = self.this.clone();
        let after_remove_extension: Rc<dyn Fn()> = Rc::new(move || {
            if let Some(view) = this.upgrade() {
                {
                    let mut active_ext = view.active_ext.borrow_mut();
                    *active_ext = None;
                }
                view.load_extension_list();
                view.show_placeholder();
            }
        });

        self.handlers.remove_extension(ext, after_remove_extension);
    }

    /// `_get_preferences_from_form`.
    fn get_preferences_from_form(&self) -> Option<Json> {
        let keyword_inputs = self.keyword_inputs.borrow().clone();
        let pref_widgets = self.pref_widgets.borrow();

        let mut keyword_data: IndexMap<String, Json> = IndexMap::new();
        for (trigger_id, entry) in &keyword_inputs {
            let new_keyword = entry.text().trim().to_string();
            if !new_keyword.is_empty() {
                keyword_data.insert(
                    trigger_id.clone(),
                    Json::Object(
                        [("keyword".to_string(), Json::Str(new_keyword))]
                            .into_iter()
                            .collect(),
                    ),
                );
            }
        }

        let mut pref_data: IndexMap<String, Json> = IndexMap::new();
        for (pref_id, widget) in pref_widgets.iter() {
            let value = match widget {
                PrefWidget::Checkbox(checkbox) => Json::Bool(checkbox.is_active()),
                PrefWidget::Spin(spin) => Json::Int(spin.value_as_int() as i128),
                // For select type - get the active ID (value) or text if no ID set
                PrefWidget::Combo(combo) => Json::Str(match combo.active_id() {
                    Some(active_id) => active_id.to_string(),
                    None => combo
                        .active_text()
                        .map(|text| text.to_string())
                        .unwrap_or_default(),
                }),
                PrefWidget::Entry(entry) => Json::Str(entry.text().to_string()),
                PrefWidget::Text(text_area) => Json::Str(text_area.get_text()),
            };
            pref_data.insert(pref_id.clone(), value);
        }

        let mut data: IndexMap<String, Json> = IndexMap::new();
        data.insert("triggers".to_string(), Json::Object(keyword_data));
        data.insert("preferences".to_string(), Json::Object(pref_data));
        Some(Json::Object(data))
    }
}

impl BaseView for ExtensionsView {
    fn root(&self) -> &gtk::Box {
        &self.root
    }

    fn save_changes(&self) -> bool {
        let active_ext = self.active_ext.borrow().clone();
        let save_button = self.save_button.borrow().clone();
        let (Some(active_ext), Some(save_button)) = (active_ext, save_button) else {
            return false;
        };
        if !save_button.is_sensitive() {
            return false;
        }

        let Some(user_prefs) = self.get_preferences_from_form() else {
            return false;
        };
        ext_service().save_user_preferences(&active_ext, &user_prefs);
        save_button.set_sensitive(false);
        true
    }
}

fn connect_setting_change(this: &Weak<ExtensionsView>, entry: &gtk::Entry) {
    let this = this.clone();
    entry.connect_changed(move |_| {
        if let Some(view) = this.upgrade() {
            view.on_setting_change();
        }
    });
}

fn connect_setting_change_toggled(this: &Weak<ExtensionsView>, checkbox: &gtk::CheckButton) {
    let this = this.clone();
    checkbox.connect_toggled(move |_| {
        if let Some(view) = this.upgrade() {
            view.on_setting_change();
        }
    });
}

/// `str(pref.get("value", ""))`.
fn value_text(value: Option<&Json>) -> String {
    match value {
        None => String::new(),
        Some(value) => py_str(value),
    }
}

/// A manifest value rendered as a label: `None` falls back to the default,
/// `null` means "no label", like passing `None` to `Gtk.Label(label=...)`.
fn label_text(value: Option<&Json>, default: &str) -> String {
    match value {
        None => default.to_string(),
        Some(Json::Null) => String::new(),
        Some(value) => py_str(value),
    }
}

/// `x or 0` for the number widget's bounds, and `int(x or 0)` for its value.
/// An unparsable string yields 0 instead of raising out of the view.
fn py_number(value: Option<&Json>, as_int: bool) -> f64 {
    let Some(value) = value.filter(|value| py_truthy(value)) else {
        return 0.0;
    };
    if as_int {
        return py_int(value).map(|number| number as f64).unwrap_or(0.0);
    }
    match value {
        Json::Bool(value) => {
            if *value {
                1.0
            } else {
                0.0
            }
        }
        Json::Int(number) => *number as f64,
        Json::Float(number) => *number,
        Json::Str(text) => text.trim().parse::<f64>().unwrap_or(0.0),
        _ => 0.0,
    }
}
