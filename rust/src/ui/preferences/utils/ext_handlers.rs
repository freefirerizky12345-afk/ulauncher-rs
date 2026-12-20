//! Extension operations for the preferences views, mirroring
//! `ulauncher/ui/preferences/utils/ext_handlers.py`.
//!
//! The service reports back through callbacks on the GLib main loop, so the
//! handlers update the dialogs directly in them. The main loop stays free
//! during the network work, which keeps the progress dialogs spinning.

use std::rc::Rc;

use gtk::prelude::*;

use crate::extension_record::ExtensionRecord;
use crate::extension_service::ext_service;
use crate::install_errors::InstallError;
use crate::paths;
use crate::ui::preferences::utils::ext_utils::{operation_error_text, OperationError};
use crate::ui::preferences::views::{get_window_for_widget, styled, DialogLauncher};

/// `ExtensionHandlers`: install, remove, toggle, check and apply updates.
pub struct ExtensionHandlers {
    widget: gtk::Widget,
    dialog_launcher: DialogLauncher,
}

impl ExtensionHandlers {
    pub fn new(widget: &impl IsA<gtk::Widget>) -> Self {
        Self {
            widget: widget.clone().upcast(),
            dialog_launcher: DialogLauncher::new(widget),
        }
    }

    /// `_show_progress_dialog`: a modal dialog with a spinning icon.
    fn show_progress_dialog(&self, title: &str, message: &str) -> gtk::Dialog {
        let dialog = styled(gtk::Dialog::new(), &["progress-dialog"]);
        dialog.set_title(title);
        if let Some(window) = get_window_for_widget(&self.widget) {
            dialog.set_transient_for(Some(&window));
        }
        dialog.set_modal(true);
        dialog.set_resizable(false);
        dialog.set_default_size(400, 150);

        let content_area = dialog.content_area();
        let content_box = styled(
            gtk::Box::new(gtk::Orientation::Vertical, 10),
            &["progress-content"],
        );
        content_area.pack_start(&content_box, true, true, 0);

        let header_box = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        header_box.set_halign(gtk::Align::Center);

        // Spinners respect /org/gnome/desktop/interface/enable-animations, so
        // people who disabled animations get a static spinner here too.
        let spinner = gtk::Spinner::new();
        spinner.start();
        header_box.pack_start(&spinner, false, false, 0);

        let title_label = styled(gtk::Label::new(Some(title)), &["title-4"]);
        header_box.pack_start(&title_label, false, false, 0);

        content_box.pack_start(&header_box, false, false, 0);

        let message_label = gtk::Label::new(Some(message));
        message_label.set_line_wrap(true);
        message_label.set_justify(gtk::Justification::Center);
        message_label.set_halign(gtk::Align::Center);
        content_box.pack_start(&message_label, false, false, 0);

        dialog.show_all();
        dialog
    }

    /// `add_extension`: ask for a URL, then install it.
    pub fn add_extension(&self, callback: Rc<dyn Fn(&ExtensionRecord)>) {
        let dialog = gtk::Dialog::new();
        dialog.set_title("Add Extension");
        if let Some(window) = get_window_for_widget(&self.widget) {
            dialog.set_transient_for(Some(&window));
        }
        dialog.set_modal(true);
        dialog.add_button("Cancel", gtk::ResponseType::Cancel);
        dialog.add_button("Add", gtk::ResponseType::Ok);
        dialog.set_default_size(500, 150);

        let content_area = dialog.content_area();
        content_area.set_spacing(10);
        content_area.set_margin_start(20);
        content_area.set_margin_end(20);
        content_area.set_margin_top(20);
        content_area.set_margin_bottom(20);

        let label = gtk::Label::new(Some("Enter extension URL:"));
        label.set_halign(gtk::Align::Start);
        content_area.pack_start(&label, false, false, 0);

        let entry = gtk::Entry::new();
        entry.set_placeholder_text(Some("https://github.com/user/repo.git"));
        content_area.pack_start(&entry, false, false, 0);

        // Handle Enter key press as "submit"
        let dialog_for_activate = dialog.clone();
        entry.connect_activate(move |_| dialog_for_activate.response(gtk::ResponseType::Ok));

        dialog.show_all();
        entry.grab_focus();

        let response = dialog.run();
        let url = entry.text().trim().to_string();
        unsafe { dialog.destroy() };

        if response == gtk::ResponseType::Ok && !url.is_empty() {
            self.install_extension(&url, callback);
        }
    }

    /// `install_extension`: install from a URL behind a progress dialog.
    pub fn install_extension(&self, url: &str, callback: Rc<dyn Fn(&ExtensionRecord)>) {
        // TODO: once prefs has a theme tab, redirect theme URLs there instead of erroring
        let progress_dialog = self.show_progress_dialog(
            "Installing extension...",
            "Please wait while the extension is being installed.",
        );
        progress_dialog.show();

        let dialog_launcher = DialogLauncher::new(&self.widget);
        let on_installed_dialog = progress_dialog.clone();
        let on_error_dialog = progress_dialog.clone();
        let error_url = url.to_string();

        ext_service().install(
            url,
            Box::new(move |ext| {
                // No explicit start: the service reconciles after the install job and
                // starts the extension (fresh installs are enabled by default).
                unsafe { on_installed_dialog.destroy() };
                callback(ext);
            }),
            Box::new(move |error: InstallError| {
                unsafe { on_error_dialog.destroy() };
                let (primary, secondary) = operation_error_text(
                    &OperationError::from(error),
                    &error_url,
                    "install",
                    &paths::paths().user_extensions,
                );
                dialog_launcher.show_error(&primary, &secondary);
            }),
            None,
        );
    }

    /// `toggle_extension`: enable or disable an extension.
    pub fn toggle_extension(&self, state: bool, ext: &ExtensionRecord) {
        ext_service().toggle_enabled(ext, state);
    }

    /// `remove_extension`: confirm, then uninstall behind a progress dialog.
    pub fn remove_extension(&self, ext: &ExtensionRecord, callback: Rc<dyn Fn()>) {
        let text = format!("Remove extension \"{}\"?", ext.display_manifest().name());
        let secondary_text = "This action cannot be undone.";
        let response = self.dialog_launcher.show_question(&text, secondary_text);

        if response == gtk::ResponseType::Yes {
            let progress_dialog = self.show_progress_dialog(
                "Removing extension...",
                "Please wait while the extension is being removed.",
            );
            progress_dialog.show();

            let dialog_launcher = DialogLauncher::new(&self.widget);
            let on_removed_dialog = progress_dialog.clone();
            let on_error_dialog = progress_dialog.clone();
            let url = ext.state().get_str_or("url", "");

            ext_service().uninstall(
                ext,
                Box::new(move || {
                    unsafe { on_removed_dialog.destroy() };
                    callback();
                }),
                Box::new(move |error: InstallError| {
                    unsafe { on_error_dialog.destroy() };
                    let (primary, secondary) = operation_error_text(
                        &OperationError::from(error),
                        &url,
                        "remove",
                        &paths::paths().user_extensions,
                    );
                    dialog_launcher.show_error(&primary, &secondary);
                }),
            );
        }
    }

    /// `check_updates`: look for a newer compatible commit.
    pub fn check_updates(&self, ext: &ExtensionRecord, callback: Rc<dyn Fn()>) {
        let name = ext.display_manifest().name();

        let on_checked = {
            let widget = self.widget.clone();
            let callback = Rc::clone(&callback);
            let ext = ext.clone();
            Box::new(move |has_update: bool, commit_hash: &str| {
                if has_update {
                    show_update_dialog(&widget, &ext, commit_hash, callback);
                } else {
                    callback();
                    DialogLauncher::new(&widget).show(
                        &format!("No updates available for {name}"),
                        "The extension is up to date.",
                    );
                }
            }) as Box<dyn FnOnce(bool, &str)>
        };

        let dialog_launcher = DialogLauncher::new(&self.widget);
        let on_error = Box::new(move |error: InstallError| {
            callback();
            dialog_launcher.show_error("Failed to check for updates", &format!("Error: {error}"));
        });

        ext_service()
            .registry()
            .check_update(ext, on_checked, on_error);
    }

    /// `update_extension`: update behind a progress dialog.
    pub fn update_extension(&self, ext: &ExtensionRecord, callback: Rc<dyn Fn()>) {
        let progress_dialog = self.show_progress_dialog(
            "Updating extension...",
            "Please wait while the extension is being updated.",
        );
        progress_dialog.show();

        let name = ext.display_manifest().name();
        let url = if ext.issues_url().is_empty() {
            ext.website_url()
        } else {
            ext.issues_url()
        };

        let on_updated_dialog = progress_dialog.clone();
        let on_updated_launcher = DialogLauncher::new(&self.widget);
        let on_updated_callback = Rc::clone(&callback);
        let on_error_dialog = progress_dialog.clone();
        let on_error_launcher = DialogLauncher::new(&self.widget);

        ext_service().update(
            ext,
            Box::new(move |updated: bool| {
                on_updated_callback();
                unsafe { on_updated_dialog.destroy() };
                if updated {
                    on_updated_launcher.show(
                        "Extension updated successfully",
                        &format!("{name} has been updated."),
                    );
                } else {
                    on_updated_launcher.show(
                        &format!("No updates available for {name}"),
                        "The extension is up to date.",
                    );
                }
            }),
            Box::new(move |error: InstallError| {
                callback();
                unsafe { on_error_dialog.destroy() };
                let (primary, secondary) = operation_error_text(
                    &OperationError::from(error),
                    &url,
                    "update",
                    &paths::paths().user_extensions,
                );
                on_error_launcher.show_error(&primary, &secondary);
            }),
        );
    }
}

/// `_show_update_dialog`: offer the update, or just report back.
fn show_update_dialog(
    widget: &gtk::Widget,
    ext: &ExtensionRecord,
    commit_hash: &str,
    callback: Rc<dyn Fn()>,
) {
    let dialog_launcher = DialogLauncher::new(widget);
    let text = format!("Update available for '{}'", ext.display_manifest().name());
    let secondary_text = format!(
        "New version: {}\n\nDo you want to update now?",
        commit_hash.chars().take(7).collect::<String>()
    );
    let response = dialog_launcher.show_question(&text, &secondary_text);
    if response == gtk::ResponseType::Yes {
        ExtensionHandlers::new(widget).update_extension(ext, callback);
    } else {
        callback();
    }
}
