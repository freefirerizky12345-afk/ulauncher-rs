//! Preferences window and its pages, mirroring `ulauncher/ui/preferences/`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::{Rc, Weak};

use gtk::gdk;
use gtk::prelude::*;

use crate::paths;
use crate::ui::helpers::system_theme::SystemThemeWatcher;
use crate::ui::preferences::views::about::AboutView;
use crate::ui::preferences::views::extensions::ExtensionsView;
use crate::ui::preferences::views::help::HelpView;
use crate::ui::preferences::views::preferences::PreferencesView;
use crate::ui::preferences::views::shortcuts::ShortcutsView;
use crate::ui::preferences::views::{styled, BaseView};

pub mod utils;
pub mod views;

pub const WINDOW_DEFAULT_WIDTH: i32 = 1000;
pub const WINDOW_DEFAULT_HEIGHT: i32 = 600;

pub const VIEW_CONFIG: [(&str, &str); 5] = [
    ("Preferences", "preferences"),
    ("Shortcuts", "shortcuts"),
    ("Extensions", "extensions"),
    ("Help", "help"),
    ("About", "about"),
];

/// What the preferences window needs from the application.
pub trait PreferencesHost {
    fn needs_restart(&self) -> bool;
    fn external_backend(&self) -> Option<String>;
}

/// `PreferencesWindow`: the tabbed window holding every page.
pub struct PreferencesWindow {
    window: gtk::ApplicationWindow,
    stack: gtk::Stack,
    restart_banner: gtk::InfoBar,
    this: Weak<PreferencesWindow>,
    /// Views keyed by stack page name for keybinding access
    views: HashMap<String, Rc<dyn BaseView>>,
    theme_watcher: RefCell<Option<SystemThemeWatcher>>,
    css_provider: RefCell<Option<gtk::CssProvider>>,
    host: Weak<dyn PreferencesHost>,
}

impl PreferencesWindow {
    pub fn new(application: &gtk::Application, host: Rc<dyn PreferencesHost>) -> Rc<Self> {
        Rc::new_cyclic(|this: &Weak<PreferencesWindow>| {
            let window = gtk::ApplicationWindow::new(application);
            window.set_title("Ulauncher Preferences");
            window.set_window_position(gtk::WindowPosition::Center);
            window.set_resizable(true);
            window.set_default_size(WINDOW_DEFAULT_WIDTH, WINDOW_DEFAULT_HEIGHT);

            // Create main container
            let main_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
            window.add(&main_box);

            let restart_banner = create_restart_banner();
            main_box.pack_start(&restart_banner, false, false, 0);

            // Create stack for view navigation
            let stack = gtk::Stack::new();
            stack.set_transition_type(gtk::StackTransitionType::SlideLeftRight);
            stack.set_transition_duration(200);
            main_box.pack_start(&stack, true, true, 0);

            // Place navigation in the header bar
            create_headerbar(&window, &stack);

            let update_restart_banner: Rc<dyn Fn()> = {
                let this = this.clone();
                Rc::new(move || {
                    if let Some(window) = this.upgrade() {
                        window.update_restart_banner();
                    }
                })
            };

            let mut views: HashMap<String, Rc<dyn BaseView>> = HashMap::new();
            for (label, page_name) in VIEW_CONFIG {
                let view: Rc<dyn BaseView> = match page_name {
                    "preferences" => Rc::new(PreferencesView::new(
                        host.external_backend(),
                        Rc::clone(&update_restart_banner),
                    )),
                    "shortcuts" => ShortcutsView::new(),
                    "extensions" => ExtensionsView::new(),
                    "help" => Rc::new(HelpView::new()),
                    "about" => Rc::new(AboutView::new()),
                    _ => continue,
                };

                // Wrap page in background container
                let view_bg = styled(
                    gtk::Box::new(gtk::Orientation::Vertical, 0),
                    &["view-container"],
                );
                view_bg.pack_start(view.root(), true, true, 0);
                stack.add_titled(&view_bg, page_name, label);
                views.insert(page_name.to_string(), view);
            }

            // Setup custom styling
            let css_provider = setup_custom_styling();

            let preferences = Self {
                window,
                stack,
                restart_banner,
                this: this.clone(),
                views,
                theme_watcher: RefCell::new(None),
                css_provider: RefCell::new(css_provider),
                host: Rc::downgrade(&host),
            };

            preferences.watch_system_theme();
            preferences.setup_keybindings();
            preferences.connect_destroy();

            main_box.show_all();
            preferences.update_restart_banner();
            preferences
        })
    }

    pub fn widget(&self) -> &gtk::ApplicationWindow {
        &self.window
    }

    pub fn show(&self, view: Option<&str>) {
        if let Some(view) = view {
            let page_name = view.to_lowercase();
            if self.stack.child_by_name(&page_name).is_some() {
                self.stack.set_visible_child_name(&page_name);
            }
        }
        WidgetExt::show(&self.window);
    }

    pub fn present(&self, view: Option<&str>) {
        self.show(view);
        self.window.present();
    }

    pub fn update_restart_banner(&self) {
        let needs_restart = self
            .host
            .upgrade()
            .map(|host| host.needs_restart())
            .unwrap_or(false);
        self.restart_banner.set_revealed(needs_restart);
    }

    fn watch_system_theme(&self) {
        let weak = self.this.clone();
        let watcher = SystemThemeWatcher::new(Rc::new(move |prefers_dark| {
            if let Some(window) = weak.upgrade() {
                window.apply_system_theme(prefers_dark);
            }
        }));
        watcher.start();
        *self.theme_watcher.borrow_mut() = Some(watcher);
    }

    fn apply_system_theme(&self, prefers_dark: bool) {
        if let Some(settings) = self.window.settings() {
            settings.set_gtk_application_prefer_dark_theme(prefers_dark);
        }
    }

    /// Keyboard shortcuts: Ctrl+S saves the visible page.
    fn setup_keybindings(&self) {
        let weak = self.this.clone();
        self.window.connect_key_press_event(move |_, event| {
            let Some(window) = weak.upgrade() else {
                return glib::Propagation::Proceed;
            };
            let Some(page_name) = window.stack.visible_child_name() else {
                return glib::Propagation::Proceed;
            };
            let state = event.state();
            if state.contains(gdk::ModifierType::CONTROL_MASK)
                && event.keyval() == gdk::keys::constants::s
            {
                let saved = window
                    .views
                    .get(page_name.as_str())
                    .map(|view| view.save_changes())
                    .unwrap_or(false);
                if saved {
                    return glib::Propagation::Stop;
                }
            }
            glib::Propagation::Proceed
        });
    }

    fn connect_destroy(&self) {
        let weak = self.this.clone();
        self.window.connect_destroy(move |_| {
            if let Some(window) = weak.upgrade() {
                if let Some(watcher) = window.theme_watcher.borrow_mut().take() {
                    watcher.disconnect();
                }
                if let Some(provider) = window.css_provider.borrow_mut().take() {
                    if let Some(screen) = gdk::Screen::default() {
                        gtk::StyleContext::remove_provider_for_screen(&screen, &provider);
                    }
                }
            }
        });
    }
}

fn create_restart_banner() -> gtk::InfoBar {
    let banner = gtk::InfoBar::new();
    banner.set_message_type(gtk::MessageType::Warning);
    banner.set_show_close_button(false);
    banner.style_context().add_class("restart-banner");
    let label = gtk::Label::new(Some(
        "Ulauncher needs to restart to apply some settings. Close this window to restart now.",
    ));
    label.set_line_wrap(true);
    label.set_justify(gtk::Justification::Center);
    label.set_xalign(0.5);
    label.set_hexpand(true);
    banner.content_area().pack_start(&label, true, true, 0);
    banner
}

fn create_headerbar(window: &gtk::ApplicationWindow, stack: &gtk::Stack) {
    let header_bar = gtk::HeaderBar::new();
    header_bar.set_show_close_button(true);
    header_bar.style_context().add_class("preferences-header");

    let stack_switcher = gtk::StackSwitcher::new();
    stack_switcher.set_stack(Some(stack));
    stack_switcher.set_halign(gtk::Align::Center);
    stack_switcher.set_hexpand(false);
    stack_switcher.style_context().add_class("preferences-nav");

    header_bar.set_custom_title(Some(&stack_switcher));
    window.set_titlebar(Some(&header_bar));
    header_bar.show_all();
}

/// Setup custom CSS styling for softer appearance
fn setup_custom_styling() -> Option<gtk::CssProvider> {
    let provider = gtk::CssProvider::new();
    let css_path = paths::assets().join("preferences.css");
    if let Err(error) = provider.load_from_path(&css_path.to_string_lossy()) {
        log::debug!(
            "Could not load preferences CSS {}: {error}",
            css_path.display()
        );
        return None;
    }
    if let Some(screen) = gdk::Screen::default() {
        gtk::StyleContext::add_provider_for_screen(
            &screen,
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    }
    Some(provider)
}
