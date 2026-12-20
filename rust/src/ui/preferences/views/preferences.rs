//! General preferences page, mirroring
//! `ulauncher/ui/preferences/views/preferences.py`.

use std::rc::Rc;

use glib::value::ToValue;
use gtk::prelude::*;

use crate::app_mode::get_terminal_emulators;
use crate::data::Fallible;
use crate::environment::is_x11;
use crate::eventbus::EventBus;
use crate::json::Json;
use crate::settings::Settings;
use crate::systemd_controller::SystemdController;
use crate::ui::helpers::hotkey_controller;
use crate::ui::helpers::theme::{get_theme_source, get_themes};
use crate::ui::preferences::views::{styled, BaseView};

const COMBO_LABEL_MAX_CHARS: i32 = 50;
const CUSTOM_TERMINAL_ID: &str = "custom";

/// A combo row: (id, title, optional second line).
type ComboRow = (String, String, Option<String>);

/// The description of a settings row: plain text or a ready-made widget.
enum RowDescription {
    Text(String),
    Widget(gtk::Widget),
}

/// `_combo_label_markup`: a combo row's title, with an optional dimmed, smaller
/// second line.
fn combo_label_markup(title: &str, description: Option<&str>, dimmed: bool) -> String {
    // Alpha only dims the text; the row stays fully interactive.
    let (title_alpha, description_alpha) = if dimmed {
        ("45%", "30%")
    } else {
        ("100%", "55%")
    };
    let mut label = format!(
        "<span alpha=\"{title_alpha}\">{}</span>",
        glib::markup_escape_text(title)
    );
    if let Some(description) = description {
        label.push_str(&format!(
            "\n<span size=\"x-small\" alpha=\"{description_alpha}\">{}</span>",
            glib::markup_escape_text(description)
        ));
    }
    label
}

/// `_create_combo`: a combo built from (id, title, optional second line) rows.
///
/// Not a `ComboBoxText`: rows may need markup for their second line, while the
/// active id stays plain.
fn create_combo(
    rows: &[ComboRow],
    active_id: &str,
    on_changed: impl Fn(&gtk::ComboBox) + 'static,
    fallback_id: Option<&str>,
    dimmed_ids: &[String],
) -> gtk::ComboBox {
    let store = gtk::ListStore::new(&[glib::Type::STRING, glib::Type::STRING]);
    for (item_id, title, description) in rows {
        let markup = combo_label_markup(
            title,
            description.as_deref(),
            dimmed_ids.iter().any(|id| id == item_id),
        );
        store.insert_with_values(
            None,
            &[(0, item_id as &dyn ToValue), (1, &markup as &dyn ToValue)],
        );
    }

    let combo = gtk::ComboBox::new();
    combo.set_model(Some(&store));
    combo.set_id_column(0);
    // A list combo offsets the popup to the selected row, leaving a blank strip above the
    // first row. A wrap width picks GTK's plain place-below-the-widget path instead.
    combo.set_wrap_width(1);

    let renderer = gtk::CellRendererText::new();
    // Let the cell grow to a readable width, then middle-ellipsize each line
    renderer.set_property("ellipsize", &gtk::pango::EllipsizeMode::Middle);
    renderer.set_property("max-width-chars", &COMBO_LABEL_MAX_CHARS);
    combo.pack_start(&renderer, false);
    combo.add_attribute(&renderer, "markup", 1);

    if !combo.set_active_id(Some(active_id)) {
        if let Some(fallback_id) = fallback_id {
            combo.set_active_id(Some(fallback_id));
        }
    }
    combo.connect_changed(on_changed);
    combo
}

/// `_description_label`: the dimmed explanation under a setting's title.
fn description_label(text: &str, warning: bool) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.set_halign(gtk::Align::Start);
    label.set_line_wrap(true);
    label.set_max_width_chars(70);
    label.set_margin_top(2);
    label.set_use_markup(true);

    let mut class_names = vec!["preferences-setting-description"];
    if warning {
        class_names.push("warning-label");
    }
    let label = styled(label, &class_names);
    label.set_xalign(0.0);
    label
}

fn add_section_header(parent: &gtk::Box, title: &str) {
    let label = gtk::Label::new(Some(title));
    label.set_halign(gtk::Align::Start);
    label.set_margin_top(10);
    label.set_margin_bottom(2);
    let label = styled(label, &["preferences-section-title"]);
    parent.pack_start(&label, false, false, 0);
}

fn create_section_container(parent: &gtk::Box, title: &str) -> gtk::Box {
    add_section_header(parent, title);
    let section_box = styled(
        gtk::Box::new(gtk::Orientation::Vertical, 0),
        &["preferences-section-card"],
    );
    section_box.set_margin_top(0);
    parent.pack_start(&section_box, false, false, 0);
    section_box
}

/// `_add_setting_row`: a label/description column with the control beside it
/// (or below it, for long inputs).
fn add_setting_row(
    parent: &gtk::Box,
    label_text: &str,
    widget: &impl IsA<gtk::Widget>,
    description: RowDescription,
    full_width: bool,
) {
    let row_box = styled(
        gtk::Box::new(gtk::Orientation::Horizontal, 24),
        &["preferences-setting-row"],
    );
    row_box.set_hexpand(true);

    // Left side - label and description
    let label_container = gtk::Box::new(gtk::Orientation::Vertical, 4);
    if full_width {
        label_container.set_size_request(360, -1);
    } else {
        label_container.set_hexpand(true);
    }

    let label = styled(
        {
            let label = gtk::Label::new(Some(label_text));
            label.set_halign(gtk::Align::Start);
            label
        },
        &["preferences-setting-title"],
    );
    label.set_xalign(0.0);
    label_container.pack_start(&label, false, false, 0);

    let desc: gtk::Widget = match description {
        RowDescription::Text(text) => description_label(&text, false).upcast(),
        RowDescription::Widget(widget) => widget,
    };
    label_container.pack_start(&desc, false, false, 0);

    if full_width {
        // For long inputs: stack vertically
        let container = gtk::Box::new(gtk::Orientation::Vertical, 12);
        container.pack_start(&label_container, false, false, 0);
        widget.set_halign(gtk::Align::Fill);
        widget.set_hexpand(true);
        container.pack_start(widget, false, false, 0);
        row_box.pack_start(&container, true, true, 0);
    } else {
        // For buttons/switches/combos: place on right side
        row_box.pack_start(&label_container, true, true, 0);
        widget.set_halign(gtk::Align::End);
        widget.set_valign(gtk::Align::Start);
        row_box.pack_start(widget, false, false, 0);
    }

    parent.pack_start(&row_box, false, false, 0);
}

fn create_switch(active: bool, sensitive: bool) -> gtk::Switch {
    let switch = gtk::Switch::new();
    switch.set_active(active);
    switch.set_sensitive(sensitive);
    switch
}

fn create_spin(
    value: f64,
    lower: f64,
    upper: f64,
    step_increment: f64,
    sensitive: bool,
) -> gtk::SpinButton {
    let adjustment = gtk::Adjustment::new(value, lower, upper, step_increment, 0.0, 0.0);
    let spin = gtk::SpinButton::new(Some(&adjustment), 1.0, 0);
    spin.set_sensitive(sensitive);
    spin
}

fn create_entry(text: &str, width_chars: i32) -> gtk::Entry {
    let entry = gtk::Entry::new();
    entry.set_text(text);
    entry.set_width_chars(width_chars);
    entry
}

fn add_switch_row(
    parent: &gtk::Box,
    label_text: &str,
    description: &str,
    switch: &gtk::Switch,
    handler: impl Fn(&gtk::Switch) + 'static,
) {
    switch.connect_active_notify(move |switch| handler(switch));
    add_setting_row(
        parent,
        label_text,
        switch,
        RowDescription::Text(description.to_string()),
        false,
    );
}

fn add_spin_row(
    parent: &gtk::Box,
    label_text: &str,
    description: &str,
    spin: &gtk::SpinButton,
    handler: impl Fn(&gtk::SpinButton) + 'static,
) {
    spin.connect_value_changed(move |spin| handler(spin));
    add_setting_row(
        parent,
        label_text,
        spin,
        RowDescription::Text(description.to_string()),
        false,
    );
}

fn add_entry_row(
    parent: &gtk::Box,
    label_text: &str,
    description: &str,
    entry: &gtk::Entry,
    handler: impl Fn(&gtk::Entry) + 'static,
) {
    entry.connect_changed(move |entry| handler(entry));
    add_setting_row(
        parent,
        label_text,
        entry,
        RowDescription::Text(description.to_string()),
        true,
    );
}

/// `settings.save({key: value})`.
fn save_setting(settings: &Settings, key: &str, value: Json) {
    if let Err(error) = settings.set(key, value) {
        log::error!("Could not save setting {key}: {error}");
        return;
    }
    settings.save();
}

/// `PreferencesView`: the general settings page.
pub struct PreferencesView {
    root: gtk::Box,
    settings: Rc<Settings>,
    autostart_pref: Rc<SystemdController>,
    external_backend: Option<String>,
    tray_switch: gtk::Switch,
    raise_switch: gtk::Switch,
    filters_switch: gtk::Switch,
    recent_apps_spin: gtk::SpinButton,
    terminal_entry: gtk::Entry,
    terminal_box: gtk::Box,
    update_restart_banner: Rc<dyn Fn()>,
}

impl PreferencesView {
    /// `external_backend` is the `GDK_BACKEND` the app was started with;
    /// `update_restart_banner` re-checks the window's restart banner.
    pub fn new(external_backend: Option<String>, update_restart_banner: Rc<dyn Fn()>) -> Self {
        let settings = Rc::new(Settings::load());
        let autostart_pref = Rc::new(SystemdController::new("ulauncher"));

        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);

        let scrolled = gtk::ScrolledWindow::new(None::<&gtk::Adjustment>, None::<&gtk::Adjustment>);
        scrolled.set_hscrollbar_policy(gtk::PolicyType::Never);
        scrolled.set_propagate_natural_width(true);
        scrolled.set_propagate_natural_height(true);
        root.pack_start(&scrolled, true, true, 0);

        // Create main container - centers on wide screens, fills on narrow screens
        let prefs_view = styled(
            gtk::Box::new(gtk::Orientation::Vertical, 24),
            &["preferences-content"],
        );
        prefs_view.set_margin(30);
        prefs_view.set_halign(gtk::Align::Center);
        prefs_view.set_valign(gtk::Align::Start);
        prefs_view.set_size_request(600, -1); // min-width of 600px
        scrolled.add(&prefs_view);

        let view = Self {
            root,
            settings,
            autostart_pref,
            external_backend,
            // These are wired to each other's handlers, so they exist before the
            // rows that use them are built.
            tray_switch: gtk::Switch::new(),
            raise_switch: gtk::Switch::new(),
            filters_switch: gtk::Switch::new(),
            recent_apps_spin: gtk::SpinButton::new(None::<&gtk::Adjustment>, 1.0, 0),
            terminal_entry: gtk::Entry::new(),
            terminal_box: gtk::Box::new(gtk::Orientation::Vertical, 6),
            update_restart_banner,
        };

        // Add sections
        view.add_general_section(&prefs_view);
        view.add_applications_section(&prefs_view);
        view.add_advanced_section(&prefs_view);

        view
    }

    fn add_general_section(&self, parent: &gtk::Box) {
        let general_box = create_section_container(parent, "General");
        self.add_run_in_background_row(&general_box);
        self.add_tray_icon_row(&general_box);
        self.add_display_backend_row(&general_box);

        self.add_hotkey_row(&general_box);
        add_setting_row(
            &general_box,
            "Color theme",
            &self.create_theme_combo(),
            RowDescription::Text(
                "Switch between installed themes. Changes apply immediately when you relaunch the UI."
                    .to_string(),
            ),
            false,
        );
        add_setting_row(
            &general_box,
            "Screen to show on",
            &self.create_screen_combo(),
            RowDescription::Text(
                "Decide which monitor presents Ulauncher when you press the hotkey.".to_string(),
            ),
            false,
        );

        let settings = Rc::clone(&self.settings);
        add_switch_row(
            &general_box,
            "Auto-resume unfinished sessions",
            "If you close Ulauncher without running the query, restore it on the next session.",
            &create_switch(self.settings.auto_resume(), true),
            move |switch| save_setting(&settings, "auto_resume", Json::Bool(switch.is_active())),
        );

        let settings = Rc::clone(&self.settings);
        add_switch_row(
            &general_box,
            "Close Ulauncher when losing focus",
            "Hide the Ulauncher window automatically as soon as another app grabs focus.",
            &create_switch(self.settings.close_on_focus_out(), true),
            move |switch| {
                save_setting(
                    &settings,
                    "close_on_focus_out",
                    Json::Bool(switch.is_active()),
                )
            },
        );

        let settings = Rc::clone(&self.settings);
        add_switch_row(
            &general_box,
            "Grab mouse pointer focus",
            "Capture the pointer to prevent focus-follows-mouse setups from stealing the launcher focus.",
            &create_switch(self.settings.grab_mouse_pointer(), true),
            move |switch| {
                save_setting(&settings, "grab_mouse_pointer", Json::Bool(switch.is_active()))
            },
        );

        let settings = Rc::clone(&self.settings);
        add_spin_row(
            &general_box,
            "Window width",
            "Set the launcher width between 540 and 2000 pixels to match your workspace.",
            &create_spin(self.settings.base_width() as f64, 540.0, 2000.0, 10.0, true),
            move |spin| {
                let min_width = 540;
                let max_width = 2000;
                let width = spin.value_as_int();
                if min_width <= width && width <= max_width {
                    save_setting(&settings, "base_width", Json::Int(width as i128));
                }
            },
        );
    }

    /// `_create_theme_combo`: each theme's source as a dimmed second line.
    fn create_theme_combo(&self) -> gtk::ComboBox {
        let rows: Vec<ComboRow> = get_themes()
            .iter()
            .map(|(name, theme)| (name.clone(), name.clone(), Some(get_theme_source(theme))))
            .collect();
        let settings = Rc::clone(&self.settings);
        create_combo(
            &rows,
            &self.settings.theme_name(),
            move |combo| {
                if let Some(theme_name) = combo.active_id() {
                    save_setting(&settings, "theme_name", Json::Str(theme_name.to_string()));
                }
            },
            None,
            &[],
        )
    }

    fn create_screen_combo(&self) -> gtk::ComboBox {
        let rows = vec![
            (
                "mouse-pointer-monitor".to_string(),
                "The screen with the mouse pointer".to_string(),
                None,
            ),
            (
                "default-monitor".to_string(),
                "The default screen".to_string(),
                None,
            ),
        ];
        let settings = Rc::clone(&self.settings);
        create_combo(
            &rows,
            &self.settings.render_on_screen(),
            move |combo| {
                if let Some(screen) = combo.active_id() {
                    save_setting(&settings, "render_on_screen", Json::Str(screen.to_string()));
                }
            },
            None,
            &[],
        )
    }

    fn add_applications_section(&self, parent: &gtk::Box) {
        let applications_box = create_section_container(parent, "Applications");

        let settings = Rc::clone(&self.settings);
        let raise_switch = self.raise_switch.clone();
        let filters_switch = self.filters_switch.clone();
        let recent_apps_spin = self.recent_apps_spin.clone();
        let terminal_box = self.terminal_box.clone();
        add_switch_row(
            &applications_box,
            "Include applications in search",
            "Include desktop applications alongside shortcuts and extensions in search results.",
            &create_switch(self.settings.enable_application_mode(), true),
            move |switch| {
                let is_enabled = switch.is_active();
                save_setting(&settings, "enable_application_mode", Json::Bool(is_enabled));
                raise_switch.set_sensitive(is_enabled && is_x11());
                filters_switch.set_sensitive(is_enabled);
                recent_apps_spin.set_sensitive(is_enabled);
                terminal_box.set_sensitive(is_enabled);
            },
        );

        self.raise_switch
            .set_active(self.settings.raise_if_started());
        self.raise_switch
            .set_sensitive(self.settings.enable_application_mode() && is_x11());
        let settings = Rc::clone(&self.settings);
        add_switch_row(
            &applications_box,
            "Switch to application if already running",
            "Focus an already running application instead of launching a duplicate instance. Works only on X11.",
            &self.raise_switch,
            move |switch| save_setting(&settings, "raise_if_started", Json::Bool(switch.is_active())),
        );

        self.filters_switch
            .set_active(self.settings.disable_desktop_filters());
        self.filters_switch
            .set_sensitive(self.settings.enable_application_mode());
        let settings = Rc::clone(&self.settings);
        add_switch_row(
            &applications_box,
            "Include foreign desktop apps",
            "Show applications that are hidden for your desktop environment by ignoring desktop filters.",
            &self.filters_switch,
            move |switch| {
                save_setting(&settings, "disable_desktop_filters", Json::Bool(switch.is_active()))
            },
        );

        self.recent_apps_spin.set_adjustment(&gtk::Adjustment::new(
            self.settings.max_recent_apps() as f64,
            0.0,
            20.0,
            1.0,
            0.0,
            0.0,
        ));
        self.recent_apps_spin
            .set_sensitive(self.settings.enable_application_mode());
        let settings = Rc::clone(&self.settings);
        add_spin_row(
            &applications_box,
            "Number of frequent apps to show",
            "Control how many frequently used applications remain pinned near the top of the results.",
            &self.recent_apps_spin,
            move |spin| {
                save_setting(&settings, "max_recent_apps", Json::Int(spin.value_as_int() as i128))
            },
        );

        self.add_terminal_row(&applications_box);
    }

    fn add_advanced_section(&self, parent: &gtk::Box) {
        let advanced_box = create_section_container(parent, "Advanced");

        let settings = Rc::clone(&self.settings);
        add_spin_row(
            &advanced_box,
            "Window shadow size",
            "The window shadow size. Set to 0 to disable. Shadows are also disabled if we detect your window manager cannot support them.",
            &create_spin(self.settings.window_shadow() as f64, 0.0, 25.0, 1.0, true),
            move |spin| {
                save_setting(&settings, "window_shadow", Json::Int(spin.value_as_int() as i128))
            },
        );

        let settings = Rc::clone(&self.settings);
        add_switch_row(
            &advanced_box,
            "Enable Layer Shell",
            "Use Layer Shell for positioning on Wayland (when supported). Recommended unless your desktop handles Wayland positioning separately (Hyprland)",
            &create_switch(self.settings.layer_shell(), !is_x11()),
            move |switch| save_setting(&settings, "layer_shell", Json::Bool(switch.is_active())),
        );

        let settings = Rc::clone(&self.settings);
        add_entry_row(
            &advanced_box,
            "Jump keys",
            "Configure the characters used for jumping directly to a result with modifier shortcuts.",
            &create_entry(&self.settings.jump_keys(), 50),
            move |entry| save_setting(&settings, "jump_keys", Json::Str(entry.text().to_string())),
        );
    }

    /// `_add_run_in_background_row`: systemd autostart when available,
    /// otherwise a keep-alive fallback switch.
    fn add_run_in_background_row(&self, parent: &gtk::Box) {
        let footer =
            "\n<b>Recommended:</b> Enabling this will make Ulauncher open noticeably faster.";
        let autostart_status = self.autostart_pref.status();

        match &autostart_status {
            Fallible::Ok(status) if status.can_start() => {
                let autostart_pref = Rc::clone(&self.autostart_pref);
                let tray_switch = self.tray_switch.clone();
                add_switch_row(
                    parent,
                    "Run in background",
                    &format!(
                        "Start Ulauncher automatically with your desktop session so it's ready when you need it.{footer}"
                    ),
                    &create_switch(status.is_enabled(), true),
                    move |switch| {
                        let is_enabled = switch.is_active();
                        let status = autostart_pref.status();
                        // Skip if already in sync - notably when set_active() below re-fires this handler.
                        if let Fallible::Ok(status) = &status {
                            if is_enabled == status.is_enabled() {
                                return;
                            }
                        }
                        match autostart_pref.toggle(is_enabled) {
                            Ok(()) => {
                                tray_switch.set_sensitive(is_enabled);
                                EventBus::new()
                                    .emit("app:toggle_hold", vec![Json::Bool(is_enabled)]);
                            }
                            Err(error) => {
                                log::error!("Failed to toggle autostart: {error}");
                                switch.set_active(!is_enabled);
                            }
                        }
                    },
                );
            }
            _ => {
                let settings = Rc::clone(&self.settings);
                let tray_switch = self.tray_switch.clone();
                add_switch_row(
                    parent,
                    "Run in background",
                    &format!(
                        "Keep Ulauncher running in the background after first use so it stays ready{footer}"
                    ),
                    &create_switch(self.settings.keep_alive(), true),
                    move |switch| {
                        let is_enabled = switch.is_active();
                        save_setting(&settings, "keep_alive", Json::Bool(is_enabled));
                        tray_switch.set_sensitive(is_enabled);
                        EventBus::new().emit("app:toggle_hold", vec![Json::Bool(is_enabled)]);
                    },
                );
            }
        }
    }

    fn add_terminal_row(&self, parent: &gtk::Box) {
        let mut rows: Vec<ComboRow> = vec![(
            String::new(),
            "System default".to_string(),
            Some("Your desktop picks the terminal".to_string()),
        )];
        for terminal in get_terminal_emulators() {
            let description =
                if terminal.executable_name.to_lowercase() != terminal.name.to_lowercase() {
                    Some(terminal.executable_name)
                } else {
                    None
                };
            rows.push((terminal.command, terminal.name, description));
        }
        rows.push((
            CUSTOM_TERMINAL_ID.to_string(),
            "Custom command".to_string(),
            Some("Include any flags (usually --, -e or -x)".to_string()),
        ));

        let terminal_entry = self.terminal_entry.clone();
        let combo = create_combo(
            &rows,
            &self.settings.terminal_command(),
            {
                let terminal_entry = terminal_entry.clone();
                move |combo| {
                    let terminal_id = combo.active_id().map(|id| id.to_string());
                    let is_custom = terminal_id.as_deref() == Some(CUSTOM_TERMINAL_ID);
                    terminal_entry.set_visible(is_custom);
                    if let Some(terminal_id) = terminal_id {
                        if !is_custom {
                            // Saved by the entry's changed handler, which also lets
                            // Custom start from this command
                            terminal_entry.set_text(&terminal_id);
                        }
                    }
                }
            },
            Some(CUSTOM_TERMINAL_ID),
            &[],
        );

        self.terminal_entry
            .set_text(&self.settings.terminal_command());
        self.terminal_entry.set_width_chars(30);
        self.terminal_entry
            .set_placeholder_text(Some("alacritty -e"));
        self.terminal_entry.set_no_show_all(true);
        self.terminal_entry
            .set_visible(combo.active_id().as_deref() == Some(CUSTOM_TERMINAL_ID));

        let settings = Rc::clone(&self.settings);
        self.terminal_entry.connect_changed(move |entry| {
            save_setting(
                &settings,
                "terminal_command",
                Json::Str(entry.text().to_string()),
            );
        });

        self.terminal_box
            .set_sensitive(self.settings.enable_application_mode());
        self.terminal_box.pack_start(&combo, false, false, 0);
        self.terminal_box
            .pack_start(&self.terminal_entry, false, false, 0);

        add_setting_row(
            parent,
            "Terminal",
            &self.terminal_box,
            RowDescription::Text("Which terminal to run terminal apps in".to_string()),
            false,
        );
    }

    /// `_add_tray_icon_row`: placed next to "Run in background" because the
    /// tray icon is only effective while persistent.
    fn add_tray_icon_row(&self, parent: &gtk::Box) {
        self.tray_switch.set_active(self.settings.show_tray_icon());
        self.tray_switch
            .set_sensitive(self.settings.is_persistent());

        let settings = Rc::clone(&self.settings);
        add_switch_row(
            parent,
            "Show tray icon",
            "Display a tray icon for quick actions. Only available while Ulauncher is set to run in the background. Also requires AppIndicator3 or XApp on X11.",
            &self.tray_switch,
            move |switch| {
                let is_enabled = switch.is_active();
                save_setting(&settings, "show_tray_icon", Json::Bool(is_enabled));
                EventBus::new().emit("app:toggle_tray_icon", vec![Json::Bool(is_enabled)]);
            },
        );
    }

    fn add_display_backend_row(&self, parent: &gtk::Box) {
        if is_x11() {
            return;
        }
        let external = self.external_backend.clone();
        let rows = vec![
            (
                "auto".to_string(),
                "Auto".to_string(),
                Some("Picks the backend best suited for your desktop".to_string()),
            ),
            (
                "system".to_string(),
                "System display server".to_string(),
                Some("Use the display server your session provides".to_string()),
            ),
            (
                "x11".to_string(),
                "Prefer XWayland".to_string(),
                Some("Run Ulauncher through X11 compatibility".to_string()),
            ),
        ];
        // Dim rather than disable, so the user can still choose a row the export overrides.
        let dimmed: Vec<String> = if external.is_some() {
            vec!["auto".to_string(), "system".to_string()]
        } else {
            Vec::new()
        };

        let settings = Rc::clone(&self.settings);
        let update_restart_banner = Rc::clone(&self.update_restart_banner);
        let combo = create_combo(
            &rows,
            &self.settings.display_backend(),
            move |combo| {
                let Some(backend) = combo.active_id() else {
                    return;
                };
                save_setting(&settings, "display_backend", Json::Str(backend.to_string()));
                update_restart_banner();
            },
            Some("auto"),
            &dimmed,
        );

        let desc = match &external {
            Some(external) => RowDescription::Widget(
                description_label(
                    &format!(
                        "GDK_BACKEND is set to {} and overrides Auto and System.",
                        glib::markup_escape_text(external)
                    ),
                    true,
                )
                .upcast(),
            ),
            None => RowDescription::Text(
                "Choose the display backend. Takes effect after Ulauncher restarts.".to_string(),
            ),
        };
        add_setting_row(parent, "Display backend", &combo, desc, false);
    }

    fn add_hotkey_row(&self, parent: &gtk::Box) {
        if hotkey_controller::is_supported() {
            let hotkey_button = gtk::Button::with_label("Set hotkey");
            hotkey_button.connect_clicked(move |_| hotkey_controller::show_dialog());
            add_setting_row(
                parent,
                "Hotkey",
                &hotkey_button,
                RowDescription::Text(
                    "Choose the global keyboard shortcut that opens Ulauncher.".to_string(),
                ),
                false,
            );
        } else {
            let warning_text = "Ulauncher doesn't support setting global shortcuts for your desktop environment. Bind this command in your DE settings: gapplication launch io.ulauncher.Ulauncher";
            let unavailable_label = gtk::Label::new(Some("Not available"));
            unavailable_label.set_sensitive(false);
            add_setting_row(
                parent,
                "Hotkey",
                &unavailable_label,
                RowDescription::Widget(description_label(warning_text, true).upcast()),
                false,
            );
        }
    }
}

impl BaseView for PreferencesView {
    fn root(&self) -> &gtk::Box {
        &self.root
    }
}
