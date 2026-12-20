//! About page, mirroring `ulauncher/ui/preferences/views/about.py`.

use gtk::prelude::*;

use crate::launch_detached::open_detached;
use crate::paths;
use crate::ui::load_icon_surface::load_icon_surface;
use crate::ui::preferences::views::{styled, BaseView};

const ABOUT_VIEW_LOGO_SIZE: i32 = 200;

/// `AboutView`: logo, version and project links.
pub struct AboutView {
    root: gtk::Box,
}

impl Default for AboutView {
    fn default() -> Self {
        Self::new()
    }
}

impl AboutView {
    pub fn new() -> Self {
        let root = gtk::Box::new(gtk::Orientation::Horizontal, 30);
        root.set_margin(40);

        // Left column - logo and version info
        let left_column = gtk::Box::new(gtk::Orientation::Vertical, 0);
        left_column.set_hexpand(true);
        left_column.set_halign(gtk::Align::Center);
        left_column.set_valign(gtk::Align::Center);

        let icon_path = paths::assets()
            .join("icons")
            .join("system")
            .join("apps")
            .join("ulauncher.svg");
        match load_icon_surface(
            &icon_path.to_string_lossy(),
            ABOUT_VIEW_LOGO_SIZE,
            root.scale_factor(),
        ) {
            Ok(surface) => {
                let logo_image = gtk::Image::from_surface(Some(&surface));
                left_column.pack_start(&logo_image, false, false, 0);
            }
            Err(error) => log::warn!("Could not load the About logo: {error}"),
        }

        let version_label = styled(
            {
                let label = gtk::Label::new(Some(&format!("Version {}", crate::cli::version())));
                label.set_halign(gtk::Align::Center);
                label.set_margin_top(15);
                label
            },
            &["title-4"],
        );
        left_column.pack_start(&version_label, false, false, 0);

        let api_label = styled(
            {
                let label =
                    gtk::Label::new(Some(&format!("Extension API: v{}", paths::api_version())));
                label.set_halign(gtk::Align::Center);
                label.set_margin_top(5);
                label
            },
            &["dim-label"],
        );
        left_column.pack_start(&api_label, false, false, 0);

        root.pack_start(&left_column, true, true, 0);

        // Right column - application information
        let right_column = gtk::Box::new(gtk::Orientation::Vertical, 15);
        right_column.set_hexpand(true);
        right_column.set_valign(gtk::Align::Center);

        let name_label = styled(
            {
                let label = gtk::Label::new(Some("Ulauncher"));
                label.set_halign(gtk::Align::Start);
                label
            },
            &["title-1"],
        );
        right_column.pack_start(&name_label, false, false, 0);

        let desc_label = gtk::Label::new(Some(
            "Ulauncher is a fast, feature-rich and extensible application launcher",
        ));
        desc_label.set_halign(gtk::Align::Start);
        right_column.pack_start(&desc_label, false, false, 0);

        let buttons_box = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        buttons_box.set_halign(gtk::Align::Start);

        let website_button = gtk::Button::with_label("Website");
        website_button.connect_clicked(move |_| open_detached("https://ulauncher.io"));
        buttons_box.pack_start(&website_button, false, false, 0);

        let github_button = gtk::Button::with_label("GitHub");
        github_button
            .connect_clicked(move |_| open_detached("https://github.com/Ulauncher/Ulauncher"));
        buttons_box.pack_start(&github_button, false, false, 0);

        right_column.pack_start(&buttons_box, false, false, 0);

        // Copyright and license
        let copyright_label = styled(
            {
                let label = gtk::Label::new(Some(
                    "© 2014-2025 Ulauncher Contributors\nLicensed under GNU General Public License v3.0",
                ));
                label.set_halign(gtk::Align::Start);
                label.set_justify(gtk::Justification::Left);
                label.set_margin_top(30);
                label
            },
            &["dim-label"],
        );
        right_column.pack_start(&copyright_label, false, false, 0);

        root.pack_start(&right_column, true, true, 0);

        Self { root }
    }
}

impl BaseView for AboutView {
    fn root(&self) -> &gtk::Box {
        &self.root
    }
}
