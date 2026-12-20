//! Help page, mirroring `ulauncher/ui/preferences/views/help.py`.

use gtk::prelude::*;

use crate::launch_detached::open_detached;
use crate::ui::preferences::views::{styled, BaseView};

type Shortcuts = &'static [(&'static str, &'static str)];

const LINKS: [(&str, &str, &str); 6] = [
    (
        "🌐 Ulauncher Website",
        "https://ulauncher.io",
        "The Ulauncher website",
    ),
    (
        "🔧 GitHub Repository",
        "https://github.com/Ulauncher/Ulauncher",
        "View source code and contribute",
    ),
    (
        "🐛 Report Issues",
        "https://github.com/Ulauncher/Ulauncher/issues",
        "Report bugs and request features",
    ),
    (
        "🔍 Troubleshooting",
        "https://github.com/Ulauncher/Ulauncher/discussions/categories/troubleshooting",
        "Get help with common problems",
    ),
    (
        "💬 Community Discussion",
        "https://github.com/Ulauncher/Ulauncher/discussions",
        "Join the community discussions",
    ),
    (
        "📚 Documentation",
        "https://docs.ulauncher.io",
        "Documentation for extensions and themes",
    ),
];

const SEARCH_SHORTCUTS: Shortcuts = &[
    ("Type to search", "Applications and files"),
    ("Use keywords", "Shortcuts and extensions"),
    ("Ctrl+Backspace", "Clear input"),
];

const NAVIGATION_SHORTCUTS: Shortcuts = &[
    ("↑/↓ or Ctrl+J/K", "Navigate results"),
    ("Alt+Number/Letter", "Jump to result by position"),
    ("Enter", "Launch selected item"),
    ("Escape", "Close window"),
];

const SHORTCUT_SECTIONS: [(&str, Shortcuts); 2] = [
    ("Search", SEARCH_SHORTCUTS),
    ("Navigation", NAVIGATION_SHORTCUTS),
];

/// `HelpView`: links and keyboard shortcuts.
pub struct HelpView {
    root: gtk::Box,
}

impl Default for HelpView {
    fn default() -> Self {
        Self::new()
    }
}

impl HelpView {
    pub fn new() -> Self {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);

        let scrolled = gtk::ScrolledWindow::new(None::<&gtk::Adjustment>, None::<&gtk::Adjustment>);
        scrolled.set_hscrollbar_policy(gtk::PolicyType::Never);
        root.pack_start(&scrolled, true, true, 0);

        let main_container = gtk::Box::new(gtk::Orientation::Vertical, 30);
        main_container.set_margin(30);
        scrolled.add(&main_container);

        let columns_box = gtk::Box::new(gtk::Orientation::Horizontal, 30);
        columns_box.set_homogeneous(true);
        main_container.pack_start(&columns_box, true, true, 0);

        add_links_column(&columns_box);
        add_shortcuts_column(&columns_box);

        Self { root }
    }
}

impl BaseView for HelpView {
    fn root(&self) -> &gtk::Box {
        &self.root
    }
}

fn add_links_column(parent: &gtk::Box) {
    let links_column = gtk::Box::new(gtk::Orientation::Vertical, 20);
    parent.pack_start(&links_column, true, true, 0);

    let links_label = styled(
        {
            let label = gtk::Label::new(Some("Help & resources"));
            label.set_halign(gtk::Align::Start);
            label
        },
        &["title-3"],
    );
    links_column.pack_start(&links_label, false, false, 0);

    let links_frame = styled(gtk::Frame::new(None), &["view"]);
    links_column.pack_start(&links_frame, false, false, 0);

    let links_container = gtk::Box::new(gtk::Orientation::Vertical, 8);
    links_container.set_margin(20);
    links_frame.add(&links_container);

    for (emoji_name, url, description) in LINKS {
        let link_box = gtk::Box::new(gtk::Orientation::Horizontal, 12);

        let link_button = styled(
            {
                let button = gtk::Button::with_label(emoji_name);
                button.set_halign(gtk::Align::Start);
                button.set_tooltip_text(Some(url));
                button
            },
            &["flat"],
        );
        link_button.connect_clicked(move |_| open_detached(url));

        let desc_label = styled(
            {
                let label = gtk::Label::new(Some(description));
                label.set_halign(gtk::Align::Start);
                label.set_hexpand(true);
                label
            },
            &["caption", "dim-label"],
        );

        link_box.pack_start(&link_button, false, false, 0);
        link_box.pack_start(&desc_label, true, true, 0);
        links_container.pack_start(&link_box, false, false, 0);
    }
}

fn add_shortcuts_column(parent: &gtk::Box) {
    let shortcuts_column = gtk::Box::new(gtk::Orientation::Vertical, 20);
    parent.pack_start(&shortcuts_column, true, true, 0);

    let shortcuts_label = styled(
        {
            let label = gtk::Label::new(Some("Keyboard Shortcuts"));
            label.set_halign(gtk::Align::Start);
            label
        },
        &["title-3"],
    );
    shortcuts_column.pack_start(&shortcuts_label, false, false, 0);

    let shortcuts_frame = styled(gtk::Frame::new(None), &["view"]);
    shortcuts_column.pack_start(&shortcuts_frame, false, false, 0);

    let shortcuts_container = gtk::Box::new(gtk::Orientation::Vertical, 15);
    shortcuts_container.set_margin(20);
    shortcuts_frame.add(&shortcuts_container);

    for (section_title, shortcuts) in SHORTCUT_SECTIONS {
        let section_label = styled(
            {
                let label = gtk::Label::new(Some(section_title));
                label.set_use_markup(true);
                label.set_halign(gtk::Align::Start);
                label
            },
            &["heading"],
        );
        shortcuts_container.pack_start(&section_label, false, false, 0);

        for (shortcut, description) in shortcuts {
            let key_label = styled(
                {
                    let label = gtk::Label::new(Some(shortcut));
                    label.set_halign(gtk::Align::Start);
                    label.set_size_request(150, -1);
                    label
                },
                &["accent"],
            );
            let desc_label = styled(
                {
                    let label = gtk::Label::new(Some(description));
                    label.set_halign(gtk::Align::Start);
                    label.set_hexpand(true);
                    label
                },
                &["body"],
            );

            let shortcut_box = gtk::Box::new(gtk::Orientation::Horizontal, 10);
            shortcut_box.pack_start(&key_label, false, false, 0);
            shortcut_box.pack_start(&desc_label, true, true, 0);
            shortcuts_container.pack_start(&shortcut_box, false, false, 0);
        }

        let spacer = gtk::Box::new(gtk::Orientation::Vertical, 0);
        spacer.set_size_request(-1, 8);
        shortcuts_container.pack_start(&spacer, false, false, 0);
    }
}
