//! Shortcuts page, mirroring `ulauncher/ui/preferences/views/shortcuts.py`.

use std::cell::RefCell;
use std::rc::{Rc, Weak};

use gtk::prelude::*;

use crate::shortcuts::{load_shortcuts, Shortcut, Shortcuts};
use crate::ui::preferences::utils::ext_utils::autofmt_pango_code_block;
use crate::ui::preferences::utils::sidebar_layout::{FooterAction, SidebarItem, SidebarLayout};
use crate::ui::preferences::views::{
    get_window_for_widget, icon_image, styled, uuid4, BaseView, DialogLauncher, TextArea,
    ICON_SIZE_L, ICON_SIZE_M,
};

const CMD_HELP: &str = concat!(
    "Use <code>%s</code> as the argument placeholder. ",
    "For scripts you can also use: <code>$*</code> or <code>$@</code>.\n\n",
    "<b>URL shortcut example</b> (google search)\n",
    "<code>https://www.google.com/search?q=%s</code>\n\n",
    "<b>Script shortcut example</b> (send notification)\n",
    "<code>#!/bin/bash\nnotify-send \"Notification\" \"$*\"</code>\n\n",
    "*1 Note that scripts must start with a shebang (<code>#!</code>)\n",
    "*2 Run <code>ulauncher start --verbose</code> to see any output from scripts"
);

/// The widgets of the shortcut edit form, rebuilt for every selection.
struct ShortcutForm {
    icon_button: gtk::Button,
    name_entry: gtk::Entry,
    keyword_entry: gtk::Entry,
    cmd_textview: TextArea,
    run_without_argument_check: gtk::Switch,
    is_default_search_check: gtk::Switch,
    selected_icon_path: RefCell<String>,
}

/// `ShortcutsView`: shortcut list plus the edit form.
pub struct ShortcutsView {
    root: gtk::Box,
    layout: SidebarLayout,
    this: Weak<ShortcutsView>,
    shortcuts: RefCell<Shortcuts>,
    active_shortcut_id: RefCell<Option<String>>,
    save_button: RefCell<Option<gtk::Button>>,
    form: RefCell<Option<Rc<ShortcutForm>>>,
}

impl ShortcutsView {
    pub fn new() -> Rc<Self> {
        Rc::new_cyclic(|this: &Weak<ShortcutsView>| {
            let layout = SidebarLayout::new(Some(vec![FooterAction::new(
                "Add Shortcut",
                "list-add-symbolic",
                {
                    let this = this.clone();
                    Rc::new(move |_widget: &gtk::Widget| {
                        if let Some(view) = this.upgrade() {
                            view.on_add_shortcut();
                        }
                    }) as Rc<dyn Fn(&gtk::Widget)>
                },
            )]));

            let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
            root.set_hexpand(true);
            root.set_halign(gtk::Align::Fill);
            root.pack_start(layout.widget(), true, true, 0);

            let view = Self {
                root,
                layout,
                this: this.clone(),
                shortcuts: RefCell::new(load_shortcuts()),
                active_shortcut_id: RefCell::new(None),
                save_button: RefCell::new(None),
                form: RefCell::new(None),
            };

            view.load_shortcut_list();
            view.show_placeholder();
            view
        })
    }

    fn scale_factor(&self) -> i32 {
        self.root.scale_factor()
    }

    /// `_load_shortcut_list`: reload the config and rebuild the sidebar.
    fn load_shortcut_list(&self) {
        let shortcuts = load_shortcuts();
        *self.shortcuts.borrow_mut() = shortcuts.clone();

        let mut items = Vec::new();
        for (shortcut_id, shortcut) in shortcuts.iter() {
            let icon = icon_image(&shortcut.icon(), ICON_SIZE_M, self.scale_factor());
            let name = if shortcut.name().is_empty() {
                "Unnamed".to_string()
            } else {
                shortcut.name()
            };
            let this = self.this.clone();
            items.push(
                SidebarItem::new(&shortcut_id, &icon, &name)
                    .with_description(&shortcut.keyword())
                    .with_on_activate(Rc::new(move |item: &SidebarItem| {
                        if let Some(view) = this.upgrade() {
                            view.on_shortcut_item_activated(item);
                        }
                    })),
            );
        }

        let active_shortcut_id = self.active_shortcut_id.borrow().clone();
        self.layout.set_items(items, active_shortcut_id.as_deref());
    }

    /// `_on_shortcut_item_activated`.
    fn on_shortcut_item_activated(&self, item: &SidebarItem) {
        let shortcut = self.shortcuts.borrow().get(&item.id);
        match shortcut {
            Some(shortcut) => {
                *self.active_shortcut_id.borrow_mut() = Some(item.id.clone());
                self.show_edit_form(&shortcut);
            }
            None => {
                *self.active_shortcut_id.borrow_mut() = None;
                self.show_placeholder();
            }
        }
    }

    /// `_on_add_shortcut`.
    fn on_add_shortcut(&self) {
        *self.active_shortcut_id.borrow_mut() = None;
        self.layout.select_item(None);
        self.show_edit_form(&Shortcut::default());
    }

    /// `_on_remove_current`.
    fn on_remove_current(&self) {
        let active_shortcut_id = self.active_shortcut_id.borrow().clone();
        let Some(active_shortcut_id) = active_shortcut_id else {
            return;
        };
        let shortcut = self.shortcuts.borrow().get(&active_shortcut_id);
        let Some(shortcut) = shortcut else {
            return;
        };

        let response = DialogLauncher::new(&self.root).show_question(
            &format!("Remove shortcut \"{}\"?", shortcut.name()),
            "This action cannot be undone.",
        );
        if response == gtk::ResponseType::Yes {
            let shortcuts = load_shortcuts();
            if let Err(error) = shortcuts.set(&active_shortcut_id, None) {
                log::error!("Could not remove shortcut {active_shortcut_id}: {error}");
            }
            shortcuts.save();
            *self.active_shortcut_id.borrow_mut() = None;
            self.load_shortcut_list();
            self.show_placeholder();
        }
    }

    /// `_show_placeholder`.
    fn show_placeholder(&self) {
        *self.save_button.borrow_mut() = None;
        *self.form.borrow_mut() = None;

        let has_shortcuts = !self.shortcuts.borrow().values().is_empty();
        let (heading, hint) = if has_shortcuts {
            (
                "Select a shortcut to edit",
                "Choose a shortcut from the list or create a new one from the sidebar.",
            )
        } else {
            (
                "Create your first shortcut",
                "Click the Add Shortcut button in the sidebar to create a new shortcut.",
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

    /// `_show_edit_form`.
    fn show_edit_form(&self, shortcut: &Shortcut) {
        let form_container = self.create_edit_form(shortcut);
        self.layout.set_content(&form_container);
    }

    /// `_create_edit_form`.
    fn create_edit_form(&self, shortcut: &Shortcut) -> gtk::Box {
        let form_box = styled(
            gtk::Box::new(gtk::Orientation::Vertical, 15),
            &["edit-form"],
        );
        form_box.set_margin(20);

        let content_box = gtk::Box::new(gtk::Orientation::Vertical, 20);
        content_box.set_hexpand(true);

        // The widgets exist before the signals are connected, so the initial
        // values do not look like user edits.
        let icon_button = gtk::Button::new();
        icon_button.set_size_request(ICON_SIZE_L, ICON_SIZE_L);

        let name_entry = gtk::Entry::new();
        name_entry.set_text(&shortcut.name());
        name_entry.set_placeholder_text(Some("Enter shortcut name"));

        let keyword_entry = gtk::Entry::new();
        keyword_entry.set_text(&shortcut.keyword());
        keyword_entry.set_placeholder_text(Some("Enter keyword"));

        let cmd_textview = TextArea::new();
        {
            let view = cmd_textview.widget();
            view.set_monospace(true);
            view.set_top_margin(10);
            view.set_bottom_margin(10);
            view.set_left_margin(10);
            view.set_right_margin(10);
        }
        cmd_textview.set_text(&shortcut.cmd());

        let run_without_argument_check = gtk::Switch::new();
        run_without_argument_check.set_active(shortcut.run_without_argument());
        let is_default_search_check = gtk::Switch::new();
        is_default_search_check.set_active(shortcut.is_default_search());

        let save_button = styled(gtk::Button::with_label("Save"), &["suggested-action"]);
        save_button.set_sensitive(false);
        let remove_button = styled(gtk::Button::with_label("Remove"), &["destructive-action"]);
        remove_button.set_sensitive(!shortcut.id().is_empty());

        let form = Rc::new(ShortcutForm {
            icon_button: icon_button.clone(),
            name_entry: name_entry.clone(),
            keyword_entry: keyword_entry.clone(),
            cmd_textview: cmd_textview.clone(),
            run_without_argument_check: run_without_argument_check.clone(),
            is_default_search_check: is_default_search_check.clone(),
            selected_icon_path: RefCell::new(shortcut.icon()),
        });
        *self.form.borrow_mut() = Some(Rc::clone(&form));
        *self.save_button.borrow_mut() = Some(save_button.clone());

        // Top row: icon on the left, action buttons on the right.
        let icon_row = gtk::Box::new(gtk::Orientation::Horizontal, 20);
        let icon_section = gtk::Box::new(gtk::Orientation::Vertical, 5);
        icon_section.set_valign(gtk::Align::Center);
        icon_section.pack_start(&icon_button, false, false, 0);
        icon_row.pack_start(&icon_section, false, false, 0);

        let button_box = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        button_box.set_valign(gtk::Align::Center);
        button_box.pack_start(&save_button, false, false, 0);
        button_box.pack_start(&remove_button, false, false, 0);
        icon_row.pack_end(&button_box, false, false, 0);
        content_box.pack_start(&icon_row, false, false, 0);

        // Name and keyword.
        let fields_row = gtk::Box::new(gtk::Orientation::Horizontal, 20);
        fields_row.pack_start(&field_section("Name", &name_entry), true, true, 0);
        fields_row.pack_start(&field_section("Keyword", &keyword_entry), true, true, 0);
        content_box.pack_start(&fields_row, false, false, 0);

        // Query or script.
        let cmd_section = gtk::Box::new(gtk::Orientation::Vertical, 5);
        let cmd_label = gtk::Label::new(Some("Query or script"));
        cmd_label.set_halign(gtk::Align::Start);
        cmd_section.pack_start(&cmd_label, false, false, 0);

        let cmd_help_expander = styled(
            gtk::Expander::new(Some("Show help and examples")),
            &["shortcuts-cmd-help"],
        );
        let cmd_examples_label = gtk::Label::new(Some(&autofmt_pango_code_block(CMD_HELP)));
        cmd_examples_label.set_use_markup(true);
        cmd_examples_label.set_halign(gtk::Align::Start);
        cmd_examples_label.set_line_wrap(true);
        cmd_examples_label.set_selectable(true);
        cmd_help_expander.add(&cmd_examples_label);
        cmd_section.pack_start(&cmd_help_expander, false, false, 5);

        let scrolled_cmd = styled(
            gtk::ScrolledWindow::new(None::<&gtk::Adjustment>, None::<&gtk::Adjustment>),
            &["shortcuts-command-editor"],
        );
        scrolled_cmd.set_min_content_height(100);
        scrolled_cmd.set_shadow_type(gtk::ShadowType::In);
        scrolled_cmd.add(cmd_textview.widget());
        cmd_section.pack_start(&scrolled_cmd, true, true, 0);
        content_box.pack_start(&cmd_section, true, true, 0);

        // Options.
        let options_box = styled(
            gtk::Box::new(gtk::Orientation::Vertical, 0),
            &["shortcuts-options"],
        );
        add_option_row(
            &options_box,
            "Static shortcut",
            "Run this shortcut without passing additional text typed by the user.",
            &run_without_argument_check,
        );
        add_option_row(
            &options_box,
            "Use as fallback result",
            "Show this shortcut automatically when no other search results are available.",
            &is_default_search_check,
        );
        content_box.pack_start(&options_box, false, false, 0);

        form_box.pack_start(&content_box, true, true, 0);

        // Signals are connected last, so the form's initial state never counts
        // as an edit.
        connect_form_changed(&self.this, &name_entry);
        connect_form_changed(&self.this, &keyword_entry);
        {
            let this = self.this.clone();
            cmd_textview.buffer().connect_changed(move |_| {
                if let Some(view) = this.upgrade() {
                    view.on_form_field_changed();
                }
            });
        }
        for switch in [&run_without_argument_check, &is_default_search_check] {
            let this = self.this.clone();
            switch.connect_active_notify(move |_| {
                if let Some(view) = this.upgrade() {
                    view.on_form_field_changed();
                }
            });
        }
        {
            let this = self.this.clone();
            save_button.connect_clicked(move |button| {
                if let Some(view) = this.upgrade() {
                    view.on_save_shortcut(button);
                }
            });
        }
        {
            let this = self.this.clone();
            remove_button.connect_clicked(move |_| {
                if let Some(view) = this.upgrade() {
                    view.on_remove_current();
                }
            });
        }
        {
            let this = self.this.clone();
            icon_button.connect_clicked(move |_| {
                if let Some(view) = this.upgrade() {
                    view.on_select_icon();
                }
            });
        }

        self.update_icon_button();
        form_box
    }

    /// `_on_form_field_changed`: validate the form and enable saving.
    fn on_form_field_changed(&self) {
        let save_button = self.save_button.borrow().clone();
        let Some(save_button) = save_button else {
            return;
        };
        let form = self.form.borrow().clone();
        let Some(form) = form else {
            return;
        };

        let name = form.name_entry.text().trim().to_string();
        let keyword = form.keyword_entry.text().trim().to_string();
        let cmd = form.cmd_textview.get_text().trim().to_string();

        let is_valid = !name.is_empty() && !keyword.is_empty() && !cmd.is_empty();
        let tooltip = if is_valid {
            "Save"
        } else {
            "Please fill all fields"
        };
        save_button.set_sensitive(is_valid);
        save_button.set_tooltip_text(Some(tooltip));
    }

    /// `_on_save_shortcut`.
    fn on_save_shortcut(&self, save_button: &gtk::Button) {
        if !save_button.is_sensitive() {
            return;
        }
        let form = self.form.borrow().clone();
        let Some(form) = form else {
            return;
        };

        let active_shortcut_id = self.active_shortcut_id.borrow().clone();
        let shortcut_id = active_shortcut_id.unwrap_or_else(uuid4);
        let added = self
            .shortcuts
            .borrow()
            .get(&shortcut_id)
            .map(|shortcut| shortcut.added())
            .unwrap_or(0);

        let icon = form.selected_icon_path.borrow().clone();
        let mut shortcut = Shortcut::make(
            form.name_entry.text().trim(),
            form.keyword_entry.text().trim(),
            form.cmd_textview.get_text().trim(),
            &icon,
            form.is_default_search_check.is_active(),
            added,
            &shortcut_id,
        );
        if let Err(error) = shortcut.set_bool(
            "run_without_argument",
            form.run_without_argument_check.is_active(),
        ) {
            log::error!("Could not set run_without_argument: {error}");
        }

        let shortcuts = load_shortcuts();
        if let Err(error) = shortcuts.set(&shortcut_id, Some(shortcut)) {
            log::error!("Could not save shortcut {shortcut_id}: {error}");
        }
        shortcuts.save();

        // Disable save button after successful save
        save_button.set_sensitive(false);

        // Reload and maintain selection
        *self.active_shortcut_id.borrow_mut() = Some(shortcut_id);
        self.load_shortcut_list();
    }

    /// `_update_icon_button`.
    fn update_icon_button(&self) {
        let form = self.form.borrow().clone();
        let Some(form) = form else {
            return;
        };
        let icon_path = form.selected_icon_path.borrow().clone();
        let icon = icon_image(&icon_path, ICON_SIZE_L, self.scale_factor());
        form.icon_button.set_image(Some(&icon));
    }

    /// `_on_select_icon`.
    fn on_select_icon(&self) {
        let dialog = gtk::FileChooserDialog::default();
        dialog.set_title("Select Icon");
        if let Some(window) = get_window_for_widget(&self.root) {
            dialog.set_transient_for(Some(&window));
        }
        dialog.set_action(gtk::FileChooserAction::Open);
        dialog.add_button("_Cancel", gtk::ResponseType::Cancel);
        dialog.add_button("_OK", gtk::ResponseType::Ok);

        let filter_images = gtk::FileFilter::new();
        filter_images.set_name(Some("Image files"));
        filter_images.add_pixbuf_formats();
        dialog.add_filter(filter_images);

        let response = dialog.run();
        if response == gtk::ResponseType::Ok {
            let filename = dialog
                .filename()
                .map(|path| path.to_string_lossy().into_owned())
                .unwrap_or_default();
            let form = self.form.borrow().clone();
            if let Some(form) = form {
                *form.selected_icon_path.borrow_mut() = filename;
            }
            self.update_icon_button();
            self.on_form_field_changed();
        }

        unsafe { dialog.destroy() };
    }
}

impl BaseView for ShortcutsView {
    fn root(&self) -> &gtk::Box {
        &self.root
    }

    fn save_changes(&self) -> bool {
        let save_button = self.save_button.borrow().clone();
        match save_button {
            Some(save_button) => {
                self.on_save_shortcut(&save_button);
                true
            }
            None => false,
        }
    }
}

fn connect_form_changed(this: &Weak<ShortcutsView>, entry: &gtk::Entry) {
    let this = this.clone();
    entry.connect_changed(move |_| {
        if let Some(view) = this.upgrade() {
            view.on_form_field_changed();
        }
    });
}

fn field_section(label: &str, entry: &gtk::Entry) -> gtk::Box {
    let section = gtk::Box::new(gtk::Orientation::Vertical, 5);
    let label_widget = gtk::Label::new(Some(label));
    label_widget.set_halign(gtk::Align::Start);
    section.pack_start(&label_widget, false, false, 0);
    section.pack_start(entry, false, false, 0);
    section
}

/// `_add_option_row`: a title/description column with the switch on the right.
fn add_option_row(container: &gtk::Box, title: &str, description: &str, switch: &gtk::Switch) {
    let row = styled(
        gtk::Box::new(gtk::Orientation::Horizontal, 12),
        &["shortcuts-option-row"],
    );
    row.set_hexpand(true);

    let text_box = gtk::Box::new(gtk::Orientation::Vertical, 2);
    text_box.set_hexpand(true);

    let title_label = styled(gtk::Label::new(Some(title)), &["preferences-setting-title"]);
    title_label.set_halign(gtk::Align::Start);
    let description_label = styled(
        gtk::Label::new(Some(description)),
        &["preferences-setting-description"],
    );
    description_label.set_halign(gtk::Align::Start);
    description_label.set_line_wrap(true);
    description_label.set_wrap_mode(gtk::pango::WrapMode::WordChar);

    text_box.pack_start(&title_label, false, false, 0);
    text_box.pack_start(&description_label, false, false, 0);
    row.pack_start(&text_box, true, true, 0);

    switch.set_halign(gtk::Align::End);
    switch.set_valign(gtk::Align::Center);
    row.pack_end(switch, false, false, 0);

    container.pack_start(&row, false, false, 0);
}
