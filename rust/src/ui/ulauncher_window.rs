//! The launcher window, mirroring `ulauncher/ui/ulauncher_window.py`.
//!
//! The window asks its host (the GTK application) for the query and hands it back
//! every change, exactly like `get_app()` in the Python class. Key handling is a
//! pure function so its precedence rules can be tested without an X server.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use gtk::gdk;
use gtk::prelude::*;

use crate::environment::{desktop_id, is_x11_compatible};
use crate::internals::{Query, Result, ResultsUpdate};
use crate::launch_context::take_activation_pending;
use crate::paths;
use crate::ui::helpers::layer_shell;
use crate::ui::helpers::monitor::{get_monitor, get_monitor_geometries};
use crate::ui::helpers::theme::{Theme, DEFAULT_THEME};
use crate::ui::load_icon_surface::load_icon_surface;
use crate::ui::results_view::ResultsView;

/// GNOME on Wayland does not let apps position their windows, so Ulauncher
/// renders a fullscreen transparent window and places the visible part with
/// margins.
fn use_fullscreen_to_position() -> bool {
    desktop_id() == Some("GNOME") && !is_x11_compatible()
}

/// Native Wayland Mutter only accepts an activation token while the requesting
/// surface still has keyboard focus; XWayland startup IDs only need to be recent.
fn activation_needs_focus() -> bool {
    desktop_id() == Some("GNOME") && !is_x11_compatible()
}

/// Long enough for a running app to take focus, short enough not to hold the
/// window up through a cold start.
const APP_FOCUS_TIMEOUT_SEC: f64 = 0.5;

/// What the window needs from the application.
pub trait WindowHost {
    fn query(&self) -> String;
    fn query_changed(&self, query_str: &str);
    fn activate_result(&self, result: Result, alt: bool);
    fn handle_backspace(&self, query_str: &str) -> bool;
    fn window_ready(&self);
    fn show_preferences(&self);
    fn set_query(&self, value: &str, update_input: bool);
}

/// A key press resolved to what the window should do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyAction {
    Close { save_query: bool },
    ShowPreferences,
    Backspace,
    GoUp,
    GoDown,
    MoveCursor(i32),
    Activate,
    Select(usize),
    None,
}

/// Everything the key handler reads besides the key itself.
pub struct KeyContext<'a> {
    pub has_results: bool,
    /// Whether the entry has a selection, which makes Backspace delete text.
    pub has_selection: bool,
    /// Cursor position in the entry.
    pub position: i32,
    /// Length of the current query, used to detect a Backspace at the end.
    pub query_len: usize,
    pub jump_keys: &'a [String],
    pub arrow_key_aliases: &'a str,
}

/// Resolve a key press the way `on_input_key_press` does.
pub fn key_action(
    keyname: &str,
    string: Option<&str>,
    alt: bool,
    ctrl: bool,
    context: &KeyContext,
) -> KeyAction {
    // The aliases are only usable when there are exactly four of them.
    let aliases: [Option<char>; 4] = if context.arrow_key_aliases.chars().count() == 4 {
        let chars: Vec<char> = context.arrow_key_aliases.chars().collect();
        [
            Some(chars[0]),
            Some(chars[1]),
            Some(chars[2]),
            Some(chars[3]),
        ]
    } else {
        [None, None, None, None]
    };
    let [left_alias, down_alias, up_alias, right_alias] = aliases;

    if keyname == "Escape" {
        return KeyAction::Close { save_query: true };
    }
    if ctrl && keyname == "comma" {
        return KeyAction::ShowPreferences;
    }
    if keyname == "BackSpace"
        && !ctrl
        && !context.has_selection
        && context.position >= 0
        && context.position as usize == context.query_len
    {
        return KeyAction::Backspace;
    }

    if context.has_results {
        if keyname == "Up"
            || keyname == "ISO_Left_Tab"
            || (ctrl && up_alias.is_some_and(|alias| keyname == alias.to_string()))
        {
            return KeyAction::GoUp;
        }
        if keyname == "Down"
            || keyname == "Tab"
            || (ctrl && down_alias.is_some_and(|alias| keyname == alias.to_string()))
        {
            return KeyAction::GoDown;
        }
        if ctrl && left_alias.is_some_and(|alias| keyname == alias.to_string()) {
            return KeyAction::MoveCursor((context.position - 1).max(0));
        }
        if ctrl && right_alias.is_some_and(|alias| keyname == alias.to_string()) {
            return KeyAction::MoveCursor(context.position + 1);
        }
        if keyname == "Return" || keyname == "KP_Enter" {
            return KeyAction::Activate;
        }
        if alt {
            if let Some(string) = string {
                if let Some(index) = context.jump_keys.iter().position(|key| key == string) {
                    return KeyAction::Select(index);
                }
            }
        }
    }
    KeyAction::None
}

pub struct UlauncherWindow {
    window: gtk::ApplicationWindow,
    host: Weak<dyn WindowHost>,
    frame: gtk::Box,
    theme_root: gtk::Box,
    prompt: gtk::Box,
    prompt_input: gtk::Entry,
    prefs_btn: gtk::Button,
    results_view: Rc<ResultsView>,
    settings: crate::settings::Settings,
    css_provider: RefCell<Option<gtk::CssProvider>>,
    layer_shell_enabled: bool,
    is_dragging: Cell<bool>,
    is_focused: Cell<bool>,
    is_ready: Cell<bool>,
    awaiting_app_focus: Cell<bool>,
    /// Guards `on_initial_draw` so the deferred init runs once.
    drawn: Cell<bool>,
}

impl UlauncherWindow {
    pub fn new(application: &gtk::Application, host: Rc<dyn WindowHost>) -> Rc<Self> {
        log::info!("Opening Ulauncher window");
        let settings = crate::settings::Settings::load_force();
        let mut width_request = settings.base_width() as i32;
        let mut height_request = -1;

        if use_fullscreen_to_position() {
            if let Some((_, _, width, height)) = fullscreen_layout_size() {
                width_request = width;
                height_request = height;
            }
        }

        let window = gtk::ApplicationWindow::builder()
            .application(application)
            .decorated(false)
            .deletable(false)
            .has_focus(true)
            .icon_name("ulauncher")
            // Shown first at 0 opacity so keyboard input starts before the
            // (slow) theme loading finishes.
            .opacity(0.0)
            .resizable(false)
            .skip_pager_hint(true)
            .skip_taskbar_hint(true)
            .title("Ulauncher - Application Launcher")
            .urgency_hint(true)
            .window_position(gtk::WindowPosition::Center)
            .width_request(width_request)
            .height_request(height_request)
            .build();

        let mut layer_shell_enabled = false;
        // Skip the layer-shell check for the cases it never applies to, for
        // startup speed.
        if !is_x11_compatible()
            && desktop_id() != Some("GNOME")
            && settings.layer_shell()
            && layer_shell::is_supported()
        {
            layer_shell_enabled = layer_shell::enable(window.upcast_ref());
            if layer_shell_enabled {
                log::info!("Layer shell support is enabled");
            } else {
                log::warn!(
                    "Layer shell is not supported. If you have issues with window positioning, \
                     ensure that your compositor supports it and that you have installed the \
                     gtk-layer-shell library"
                );
            }
        }

        // frame (positioning container for GNOME, not affected by the theme)
        // └── shadow_container (space for the shadow)
        //     └── theme_root (.app)
        //         ├── drag_listener → prompt → prompt_input / prefs_btn
        //         └── results_view
        let frame = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        frame.set_valign(gtk::Align::Start);
        window.add(&frame);

        let shadow_margin = if window_is_composited(window.upcast_ref()) {
            settings.window_shadow() as i32
        } else {
            0
        };
        let shadow_container = gtk::Box::new(gtk::Orientation::Vertical, 0);
        shadow_container.set_margin_top(shadow_margin);
        shadow_container.set_margin_bottom(shadow_margin);
        shadow_container.set_margin_start(shadow_margin);
        shadow_container.set_margin_end(shadow_margin);
        frame.pack_start(&shadow_container, true, true, 0);

        let theme_root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        theme_root.set_app_paintable(true);
        shadow_container.pack_start(&theme_root, true, true, 0);

        let prompt = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        let drag_listener = gtk::EventBox::new();
        drag_listener.add(&prompt);

        let prompt_input = gtk::Entry::new();
        prompt_input.set_can_default(true);
        prompt_input.set_receives_default(true);
        prompt_input.set_height_request(30);
        prompt_input.set_margin_top(15);
        prompt_input.set_margin_bottom(15);
        prompt_input.set_margin_start(20);
        prompt_input.set_margin_end(20);

        let prefs_btn = gtk::Button::new();
        prefs_btn.set_widget_name("prefs_btn");
        prefs_btn.set_width_request(24);
        prefs_btn.set_height_request(24);
        prefs_btn.set_receives_default(false);
        prefs_btn.set_halign(gtk::Align::Center);
        prefs_btn.set_valign(gtk::Align::Center);
        prefs_btn.set_margin_end(15);

        prompt.pack_start(&prompt_input, true, true, 0);
        prompt.pack_end(&prefs_btn, false, false, 0);

        // The view's callbacks need the window, which does not exist yet, so the
        // result activator goes through a slot filled right after construction.
        let activator: Rc<RefCell<Option<Weak<UlauncherWindow>>>> = Rc::new(RefCell::new(None));
        let activate_result = {
            let activator = Rc::clone(&activator);
            Rc::new(move |alt: bool| {
                let weak = activator.borrow().clone();
                if let Some(window) = weak.and_then(|weak| weak.upgrade()) {
                    window.activate_result(alt);
                }
            })
        };

        let css_provider: Rc<RefCell<Option<gtk::CssProvider>>> = Rc::new(RefCell::new(None));
        let apply_css: crate::ui::results_view::ApplyCss = {
            let css_provider = Rc::clone(&css_provider);
            Rc::new(move |widget| {
                let provider = css_provider
                    .borrow_mut()
                    .get_or_insert_with(gtk::CssProvider::new)
                    .clone();
                apply_css_to_widget(&provider, widget);
            })
        };

        let host_weak = Rc::downgrade(&host);
        let results_view = ResultsView::new(settings.clone(), apply_css, activate_result);

        theme_root.pack_start(&drag_listener, false, true, 0);
        theme_root.pack_start(results_view.widget(), false, true, 0);
        frame.show_all();

        let window_widget = Rc::new(Self {
            window,
            host: host_weak,
            frame,
            theme_root,
            prompt,
            prompt_input,
            prefs_btn,
            results_view,
            settings,
            css_provider: RefCell::new(None),
            layer_shell_enabled,
            is_dragging: Cell::new(false),
            is_focused: Cell::new(false),
            is_ready: Cell::new(false),
            awaiting_app_focus: Cell::new(false),
            drawn: Cell::new(false),
        });
        *activator.borrow_mut() = Some(Rc::downgrade(&window_widget));

        window_widget.connect_signals(&drag_listener);

        // Try a transparent background.
        if let Some(screen) = WidgetExt::screen(&window_widget.window) {
            match screen.rgba_visual() {
                Some(visual) => {
                    window_widget.window.set_visual(Some(&visual));
                }
                None => log::info!("Screen does not support alpha channels"),
            }
            let is_composited = screen.is_composited();
            log::debug!("Screen is composited: {is_composited}");
            if !is_composited {
                // Without a compositor deferring would flash unstyled content.
                window_widget.apply_styling();
            }
        }

        window_widget.position_window();

        window_widget.window.set_keep_above(true);
        window_widget.window.show();
        window_widget.window.present();

        let query_str = window_widget.query_str();
        if !query_str.is_empty() {
            window_widget.set_input(&query_str);
        }

        window_widget
    }

    fn connect_signals(self: &Rc<Self>, drag_listener: &gtk::EventBox) {
        let weak = Rc::downgrade(self);
        self.window.connect_focus_in_event(move |_, _| {
            if let Some(this) = weak.upgrade() {
                this.on_focus_in();
            }
            glib::Propagation::Proceed
        });

        let weak = Rc::downgrade(self);
        self.window.connect_focus_out_event(move |_, _| {
            if let Some(this) = weak.upgrade() {
                this.on_focus_out();
            }
            glib::Propagation::Proceed
        });

        let weak = Rc::downgrade(self);
        self.window.connect_button_release_event(move |_, event| {
            if let Some(this) = weak.upgrade() {
                if this.on_mouse_up(event) {
                    return glib::Propagation::Stop;
                }
            }
            glib::Propagation::Proceed
        });

        let weak = Rc::downgrade(self);
        drag_listener.connect_button_press_event(move |_, event| {
            if let Some(this) = weak.upgrade() {
                this.on_mouse_down(event);
            }
            glib::Propagation::Proceed
        });

        let weak = Rc::downgrade(self);
        self.prompt_input.connect_changed(move |entry| {
            if let Some(this) = weak.upgrade() {
                this.on_input_changed(&entry.text());
            }
        });

        let weak = Rc::downgrade(self);
        self.prompt_input
            .connect_key_press_event(move |entry, event| {
                let Some(this) = weak.upgrade() else {
                    return glib::Propagation::Proceed;
                };
                if this.on_input_key_press(entry, event) {
                    glib::Propagation::Stop
                } else {
                    glib::Propagation::Proceed
                }
            });

        let weak = Rc::downgrade(self);
        self.window.connect_draw(move |_, _| {
            if let Some(this) = weak.upgrade() {
                this.on_initial_draw();
            }
            glib::Propagation::Proceed
        });

        let weak = Rc::downgrade(self);
        self.prefs_btn.connect_clicked(move |_| {
            if let Some(this) = weak.upgrade() {
                if let Some(host) = this.host.upgrade() {
                    host.show_preferences();
                }
            }
        });
    }

    fn apply_styling(&self) {
        // Already applied.
        if self.window.opacity() >= 1.0 {
            return;
        }

        self.theme_root.style_context().add_class("app");
        self.prompt_input.style_context().add_class("input");
        self.prefs_btn.style_context().add_class("prefs-btn");
        let icon_path = paths::paths().assets.join("icons").join("gear.svg");
        if let Ok(surface) =
            load_icon_surface(&icon_path.to_string_lossy(), 16, self.window.scale_factor())
        {
            self.prefs_btn
                .set_image(Some(&gtk::Image::from_surface(Some(&surface))));
        }

        self.apply_theme();
        self.window.set_opacity(1.0);
    }

    fn deferred_init(self: &Rc<Self>) {
        // Runs from an idle callback, so the window may already be gone.
        if self.window.application().is_none() {
            return;
        }
        if !self.query_str().is_empty() {
            // Select all text when the user turned off "start with blank query".
            self.prompt_input.select_region(0, -1);
        }
        self.apply_styling();
        self.update_results_max_height();
        if let Some(host) = self.host.upgrade() {
            host.window_ready();
        }
        self.is_ready.set(true);
    }

    fn on_initial_draw(self: &Rc<Self>) {
        if self.drawn.replace(true) {
            return;
        }

        // A perf-test probe (see `make perf`). When set, report elapsed time from
        // the caller's /proc/uptime and exit before deferred init, the earliest
        // point at which keyboard input registers.
        if let Ok(start) = std::env::var("ULAUNCHER_PERF_START_BOOTTIME") {
            if let Ok(start) = start.parse::<f64>() {
                let elapsed_ms = (boottime_seconds() - start) * 1000.0;
                println!("ULAUNCHER_PERF first_draw_ms={elapsed_ms:.2}");
                if let Some(application) = self.window.application() {
                    application.quit();
                }
                return;
            }
        }

        log::info!("Window shown");
        let weak = Rc::downgrade(self);
        crate::scheduling::run_when_idle(move || {
            if let Some(this) = weak.upgrade() {
                this.deferred_init();
            }
        });
    }

    fn on_focus_out(self: &Rc<Self>) {
        // The window manager can briefly take focus away when a global hotkey
        // fires, so delay the close to give it a chance to regain focus.
        self.is_focused.set(false);
        if self.is_ready.get()
            && !self.is_dragging.get()
            && (self.settings.close_on_focus_out() || self.awaiting_app_focus.get())
        {
            let weak = Rc::downgrade(self);
            crate::scheduling::timer(0.07, move || {
                if let Some(this) = weak.upgrade() {
                    this.close_if_unfocused();
                }
            });
        }
    }

    fn close_if_unfocused(self: &Rc<Self>) {
        if self.is_focused.get() || self.window.application().is_none() {
            return;
        }
        self.close(!self.awaiting_app_focus.get());
    }

    fn on_focus_in(&self) {
        self.is_focused.set(true);
        if self.settings.grab_mouse_pointer() {
            self.toggle_grab_pointer_device(true);
        }
    }

    fn on_input_changed(&self, text: &str) {
        if let Some(host) = self.host.upgrade() {
            host.query_changed(text);
        }
    }

    fn on_input_key_press(self: &Rc<Self>, entry: &gtk::Entry, event: &gdk::EventKey) -> bool {
        let keyname = event
            .keyval()
            .name()
            .map(|name| name.to_string())
            .unwrap_or_default();
        let state = event.state();
        let alt = state.contains(gdk::ModifierType::MOD1_MASK);
        let ctrl = state.contains(gdk::ModifierType::CONTROL_MASK);
        let jump_keys = self.settings.get_jump_keys();
        let arrow_key_aliases = self.settings.arrow_key_aliases();
        let query_str = self.query_str();

        let context = KeyContext {
            has_results: self.results_view.has_results(),
            has_selection: entry.selection_bounds().is_some(),
            position: EditableExt::position(entry),
            query_len: query_str.chars().count(),
            jump_keys: &jump_keys,
            arrow_key_aliases: &arrow_key_aliases,
        };
        if context.arrow_key_aliases.chars().count() != 4 {
            log::warn!(
                "Invalid value for arrow_key_aliases: {}, expected four letters",
                context.arrow_key_aliases
            );
        }

        let string = keyval_string(event.keyval());
        match key_action(&keyname, string.as_deref(), alt, ctrl, &context) {
            KeyAction::Close { save_query } => {
                self.close(save_query);
                true
            }
            KeyAction::ShowPreferences => {
                if let Some(host) = self.host.upgrade() {
                    host.show_preferences();
                }
                true
            }
            // A mode that rewrites its own query consumes the backspace; if none
            // does, the entry deletes a character as usual.
            KeyAction::Backspace => self
                .host
                .upgrade()
                .map(|host| host.handle_backspace(&query_str))
                .unwrap_or(false),
            KeyAction::GoUp => {
                self.results_view.go_up();
                true
            }
            KeyAction::GoDown => {
                self.results_view.go_down();
                true
            }
            KeyAction::MoveCursor(position) => {
                EditableExt::set_position(entry, position);
                true
            }
            KeyAction::Activate => {
                self.activate_result(alt);
                true
            }
            KeyAction::Select(index) => {
                self.results_view.select(index);
                true
            }
            KeyAction::None => false,
        }
    }

    fn on_mouse_down(&self, event: &gdk::EventButton) {
        // Move the window on drag.
        if event.button() == 1 && event.event_type() == gdk::EventType::ButtonPress {
            self.is_dragging.set(true);
            self.window.begin_move_drag(
                event.button() as i32,
                event.root().0 as i32,
                event.root().1 as i32,
                event.time(),
            );
        }
    }

    /// Returns whether the release was consumed.
    fn on_mouse_up(self: &Rc<Self>, event: &gdk::EventButton) -> bool {
        self.is_dragging.set(false);
        // With fullscreen positioning the window is a transparent background, so
        // a click straight on it means lost focus.
        let is_background_click = event.window().is_some()
            && self
                .window
                .window()
                .is_some_and(|window| Some(window) == event.window());
        if use_fullscreen_to_position() && is_background_click && self.settings.close_on_focus_out()
        {
            self.close(true);
            return true;
        }
        false
    }

    fn activate_result(&self, alt: bool) {
        if let Some(result) = self.results_view.active_result() {
            if let Some(host) = self.host.upgrade() {
                host.activate_result(result, alt);
            }
        }
    }

    pub fn query_str(&self) -> String {
        self.host
            .upgrade()
            .map(|host| host.query())
            .unwrap_or_default()
    }

    fn css_provider(&self) -> gtk::CssProvider {
        self.css_provider
            .borrow_mut()
            .get_or_insert_with(gtk::CssProvider::new)
            .clone()
    }

    fn shadow_size(&self) -> i64 {
        if !window_is_composited(self.window.upcast_ref()) {
            return 0;
        }
        self.settings.window_shadow()
    }

    pub fn apply_theme(&self) {
        let provider = self.css_provider();
        let Some(mut theme) = Theme::load(&self.settings.theme_name()) else {
            return;
        };
        if let Err(error) = load_theme_css(&provider, &theme, self.shadow_size()) {
            log::error!("Could not apply theme \"{}\": {}", theme.name, error);
            if let Some(fallback) = Theme::load(DEFAULT_THEME) {
                if fallback.name != theme.name {
                    log::info!("Falling back to theme \"{}\"", fallback.name);
                    theme = fallback;
                    if let Err(error) = load_theme_css(&provider, &theme, self.shadow_size()) {
                        log::error!(
                            "Could not apply fallback theme \"{}\": {}",
                            theme.name,
                            error
                        );
                    }
                }
            }
        }
        apply_css_to_widget(&provider, self.window.upcast_ref());
        log::info!("Applying theme \"{}\"", theme.name);
        if let Some(screen) = WidgetExt::screen(&self.window) {
            if let Some(visual) = screen.rgba_visual() {
                self.window.set_visual(Some(&visual));
            }
        }
    }

    /// The monitor rectangle to lay the window out for.
    fn layout_size(&self) -> Option<gdk::Rectangle> {
        if use_fullscreen_to_position() {
            let (_, _, width, height) = fullscreen_layout_size()?;
            return Some(gdk::Rectangle::new(0, 0, width, height));
        }

        get_monitor(self.settings.render_on_screen() != "default-monitor")
            .map(|monitor| monitor.geometry())
    }

    pub fn update_results_max_height(&self) {
        if let Some(rectangle) = self.layout_size() {
            let max_height =
                f64::from(rectangle.height()) * 0.8 - f64::from(self.prompt.allocated_height());
            self.results_view.set_max_height(max_height as i32);
        }
    }

    fn position_window(&self) {
        let Some(rectangle) = self.layout_size() else {
            return;
        };
        let window_width = self.settings.base_width() as i32;
        let pos_x = f64::from(rectangle.width() - window_width) / 2.0;
        let pos_y = f64::from(rectangle.height()) * 0.1;

        self.update_results_max_height();

        if use_fullscreen_to_position() {
            self.frame.set_margin_top(pos_y as i32);
            self.frame.set_margin_bottom(pos_y as i32);
            self.frame.set_margin_start(pos_x as i32);
            self.frame.set_margin_end(pos_x as i32);
        } else if self.layer_shell_enabled {
            layer_shell::set_vertical_position(self.window.upcast_ref(), pos_y);
        } else {
            self.window
                .move_(pos_x as i32 + rectangle.x(), pos_y as i32 + rectangle.y());
        }
    }

    pub fn close(self: &Rc<Self>, save_query: bool) {
        if take_activation_pending() && activation_needs_focus() && self.is_focused.get() {
            log::info!("Waiting for the launched app to take focus");
            self.awaiting_app_focus.set(true);
            let weak = Rc::downgrade(self);
            crate::scheduling::timer(APP_FOCUS_TIMEOUT_SEC, move || {
                if let Some(this) = weak.upgrade() {
                    this.close_if_open();
                }
            });
            return;
        }

        log::info!("Closing Ulauncher window");
        if !save_query || !self.settings.auto_resume() {
            if let Some(host) = self.host.upgrade() {
                host.set_query("", false);
            }
        }
        if self.settings.grab_mouse_pointer() {
            self.toggle_grab_pointer_device(false);
        }
        self.window.close();
        unsafe { self.window.destroy() };
    }

    fn close_if_open(self: &Rc<Self>) {
        if self.window.application().is_some() {
            self.close(false);
        }
    }

    fn toggle_grab_pointer_device(&self, grab: bool) {
        let Some(window) = self.window.window() else {
            log::warn!("Could not get the pointer device.");
            return;
        };
        let display = window.display();
        let Some(seat) = display.default_seat() else {
            log::warn!("Could not get the pointer device.");
            return;
        };

        if !grab {
            seat.ungrab();
            return;
        }

        let status = seat.grab(
            &window,
            gdk::SeatCapabilities::ALL_POINTING,
            true,
            None::<&gdk::Cursor>,
            None,
            None::<&mut dyn FnMut(&gdk::Seat, &gdk::Window)>,
        );
        log::debug!("Focus in event, grabbing pointer: {status:?}");
    }

    pub fn set_input(&self, query_str: &str) {
        self.prompt_input.set_text(query_str);
        self.prompt_input.set_position(-1);
    }

    pub fn show_results(&self, update: &ResultsUpdate) {
        self.results_view.render(update);
    }

    pub fn widget(&self) -> &gtk::ApplicationWindow {
        &self.window
    }

    pub fn results_view(&self) -> &ResultsView {
        &self.results_view
    }

    pub fn prompt_input(&self) -> &gtk::Entry {
        &self.prompt_input
    }

    pub fn is_ready(&self) -> bool {
        self.is_ready.get()
    }
}

fn load_theme_css(
    provider: &gtk::CssProvider,
    theme: &Theme,
    shadow_size: i64,
) -> std::result::Result<(), String> {
    let css = theme
        .get_css(shadow_size)
        .map_err(|error| error.to_string())?;
    provider
        .load_from_data(css.as_bytes())
        .map_err(|error| error.to_string())
}

fn apply_css_to_widget(provider: &gtk::CssProvider, widget: &gtk::Widget) {
    widget
        .style_context()
        .add_provider(provider, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
    if let Some(container) = widget.downcast_ref::<gtk::Container>() {
        container.forall(|child| apply_css_to_widget(provider, child));
    }
}

fn window_is_composited(window: &gtk::Window) -> bool {
    GtkWindowExt::screen(window)
        .map(|screen| screen.is_composited())
        .unwrap_or(false)
}

/// The smallest monitor's size, which is what Mutter uses on Wayland because it
/// picks the monitor without telling the client which one it chose.
fn fullscreen_layout_size() -> Option<(i32, i32, i32, i32)> {
    let geometries = get_monitor_geometries();
    if geometries.is_empty() {
        return None;
    }
    let width = geometries.iter().map(|geometry| geometry.width()).min()?;
    let height = geometries.iter().map(|geometry| geometry.height()).min()?;
    Some((0, 0, width, height))
}

/// The character a key press would type, when it produces one.
fn keyval_string(keyval: gdk::keys::Key) -> Option<String> {
    keyval.to_unicode().map(|ch| ch.to_string())
}

fn boottime_seconds() -> f64 {
    let uptime = std::fs::read_to_string("/proc/uptime").unwrap_or_default();
    uptime
        .split_whitespace()
        .next()
        .and_then(|value| value.parse::<f64>().ok())
        .unwrap_or(0.0)
}

/// The query a window shows, used by the tests that only need the strings.
pub fn display_query(query: &Query) -> String {
    query.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn jump_keys() -> &'static [String] {
        static KEYS: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
        KEYS.get_or_init(|| ["1", "2", "3"].iter().map(|key| key.to_string()).collect())
    }

    fn context() -> KeyContext<'static> {
        KeyContext {
            has_results: true,
            has_selection: false,
            position: 3,
            query_len: 3,
            jump_keys: jump_keys(),
            arrow_key_aliases: "hjkl",
        }
    }

    #[test]
    fn escape_closes_and_saves_the_query() {
        assert_eq!(
            key_action("Escape", None, false, false, &context()),
            KeyAction::Close { save_query: true }
        );
    }

    #[test]
    fn ctrl_comma_opens_preferences() {
        assert_eq!(
            key_action("comma", None, false, true, &context()),
            KeyAction::ShowPreferences
        );
        // Without Ctrl it is a normal comma.
        assert_eq!(
            key_action("comma", Some(","), false, false, &context()),
            KeyAction::None
        );
    }

    #[test]
    fn backspace_is_smart_only_at_the_end_without_a_selection() {
        assert_eq!(
            key_action("BackSpace", None, false, false, &context()),
            KeyAction::Backspace
        );
        // A selection means the entry deletes it itself.
        let mut selected = context();
        selected.has_selection = true;
        assert_eq!(
            key_action("BackSpace", None, false, false, &selected),
            KeyAction::None
        );
        // So does a cursor that is not at the end.
        let mut middle = context();
        middle.position = 1;
        assert_eq!(
            key_action("BackSpace", None, false, false, &middle),
            KeyAction::None
        );
        // Ctrl+Backspace deletes a word and is left to the entry.
        assert_eq!(
            key_action("BackSpace", None, false, true, &context()),
            KeyAction::None
        );
    }

    #[test]
    fn navigation_keys_follow_the_aliases() {
        assert_eq!(
            key_action("Up", None, false, false, &context()),
            KeyAction::GoUp
        );
        assert_eq!(
            key_action("ISO_Left_Tab", None, false, false, &context()),
            KeyAction::GoUp
        );
        assert_eq!(
            key_action("Down", None, false, false, &context()),
            KeyAction::GoDown
        );
        assert_eq!(
            key_action("Tab", None, false, false, &context()),
            KeyAction::GoDown
        );
        assert_eq!(
            key_action("k", None, false, true, &context()),
            KeyAction::GoUp
        );
        assert_eq!(
            key_action("j", None, false, true, &context()),
            KeyAction::GoDown
        );
        assert_eq!(
            key_action("h", None, false, true, &context()),
            KeyAction::MoveCursor(2)
        );
        assert_eq!(
            key_action("l", None, false, true, &context()),
            KeyAction::MoveCursor(4)
        );
    }

    #[test]
    fn invalid_aliases_disable_the_ctrl_aliases() {
        let mut broken = context();
        broken.arrow_key_aliases = "hj";
        assert_eq!(key_action("k", None, false, true, &broken), KeyAction::None);
        // The real arrow keys still work.
        assert_eq!(
            key_action("Up", None, false, false, &broken),
            KeyAction::GoUp
        );
    }

    #[test]
    fn enter_and_jump_keys_need_results() {
        assert_eq!(
            key_action("Return", None, false, false, &context()),
            KeyAction::Activate
        );
        assert_eq!(
            key_action("KP_Enter", None, false, false, &context()),
            KeyAction::Activate
        );
        assert_eq!(
            key_action("2", Some("2"), true, false, &context()),
            KeyAction::Select(1)
        );
        // Alt without a matching jump key does nothing.
        assert_eq!(
            key_action("9", Some("9"), true, false, &context()),
            KeyAction::None
        );
        // A jump key without Alt is typed into the entry.
        assert_eq!(
            key_action("2", Some("2"), false, false, &context()),
            KeyAction::None
        );

        let mut empty = context();
        empty.has_results = false;
        assert_eq!(
            key_action("Return", None, false, false, &empty),
            KeyAction::None
        );
        assert_eq!(
            key_action("Up", None, false, false, &empty),
            KeyAction::None
        );
        assert_eq!(
            key_action("Tab", None, false, false, &empty),
            KeyAction::None
        );
    }

    #[test]
    fn cursor_moves_are_clamped_at_zero() {
        let mut context = context();
        context.position = 0;
        assert_eq!(
            key_action("h", None, false, true, &context),
            KeyAction::MoveCursor(0)
        );
    }

    #[test]
    fn display_query_matches_the_internals() {
        assert_eq!(
            display_query(&Query::from_strs(Some("kw"), Some("arg"))),
            "kw arg"
        );
        assert_eq!(display_query(&Query::from_strs(None, None)), "");
    }
}
