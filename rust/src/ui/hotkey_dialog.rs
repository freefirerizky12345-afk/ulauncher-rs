//! The "set a hotkey" dialog, mirroring `ulauncher/ui/hotkey_dialog.py`.
//!
//! The dialog is a plain `Gtk.Dialog`: it records the last key press that has at
//! least one modifier and reports the accelerator name (`<Primary>space`) while
//! showing GTK's display label.

use std::cell::RefCell;

use gtk::gdk;
use gtk::glib::translate::IntoGlib;
use gtk::prelude::*;

pub const FOOTER_NOTICE: &str =
    "Be aware that keyboard shortcuts may be reserved by, or conflict with your system.";

/// Whether `keyval` is a modifier on its own.
///
/// Python asks `event.is_modifier`, which the Rust bindings do not expose for a
/// bare key value, so the modifier key names are matched instead.
fn is_modifier_name(name: &str) -> bool {
    matches!(
        name,
        "Control_L"
            | "Control_R"
            | "Shift_L"
            | "Shift_R"
            | "Alt_L"
            | "Alt_R"
            | "Super_L"
            | "Super_R"
            | "Meta_L"
            | "Meta_R"
            | "Hyper_L"
            | "Hyper_R"
            | "ISO_Level3_Shift"
            | "ISO_Level5_Shift"
            | "Caps_Lock"
            | "Num_Lock"
    )
}

/// Whether `keyval` is a modifier on its own.
fn is_modifier(keyval: gdk::keys::Key) -> bool {
    keyval
        .name()
        .map(|name| is_modifier_name(&name))
        .unwrap_or(false)
}

pub struct HotkeyDialog {
    dialog: gtk::Dialog,
    hotkey_input: gtk::Entry,
    hotkey: RefCell<String>,
}

impl HotkeyDialog {
    pub fn new() -> Self {
        let dialog = gtk::Dialog::new();
        dialog.set_title("Set new hotkey");
        dialog.set_modal(true);
        dialog.add_button("Close", gtk::ResponseType::Close);
        dialog.add_button("Save", gtk::ResponseType::Ok);
        dialog.set_response_sensitive(gtk::ResponseType::Ok, false);

        let vbox = gtk::Box::new(gtk::Orientation::Vertical, 10);
        vbox.set_margin_top(20);
        vbox.set_margin_bottom(20);
        vbox.set_margin_start(20);
        vbox.set_margin_end(20);

        let hotkey_input = gtk::Entry::new();
        hotkey_input.set_editable(false);
        vbox.pack_start(&hotkey_input, false, true, 0);

        let notice_label = gtk::Label::new(None);
        notice_label.set_markup(&format!(
            "<i><small>{}</small></i>",
            glib::markup_escape_text(FOOTER_NOTICE)
        ));
        notice_label.set_line_wrap(true);
        vbox.pack_start(&notice_label, false, true, 0);

        dialog.content_area().add(&vbox);
        dialog.show_all();

        Self {
            dialog,
            hotkey_input,
            hotkey: RefCell::new(String::new()),
        }
    }

    pub fn widget(&self) -> &gtk::Dialog {
        &self.dialog
    }

    /// Record an accelerator from its name and show it as GTK's label.
    pub fn set_hotkey(&self, key_name: &str) {
        let (key, mods) = if key_name.is_empty() {
            (0, gdk::ModifierType::empty())
        } else {
            gtk::accelerator_parse(key_name)
        };
        self.hotkey_input
            .set_text(&gtk::accelerator_get_label(key, mods).unwrap_or_default());
        self.hotkey_input.set_position(-1);
        *self.hotkey.borrow_mut() = key_name.to_string();
        self.dialog
            .set_response_sensitive(gtk::ResponseType::Ok, !key_name.is_empty());
    }

    pub fn hotkey(&self) -> String {
        self.hotkey.borrow().clone()
    }

    /// Hide and forget the accelerator.
    pub fn close(&self) {
        *self.hotkey.borrow_mut() = String::new();
        self.dialog.hide();
    }

    /// Hide but keep the accelerator, which is what Save does.
    pub fn save_and_close(&self) {
        self.dialog.hide();
    }

    /// Run the dialog and return the chosen accelerator (empty when cancelled).
    pub fn run(&self) -> String {
        self.dialog.run();
        self.dialog.hide();
        self.hotkey()
    }

    /// The key press handler.
    ///
    /// Exposed separately from the signal so it can be driven directly: a
    /// synthesized key event needs a window manager, which tests do not have.
    pub fn handle_key(&self, keyval: gdk::keys::Key, state: gdk::ModifierType) {
        // A held modifier arrives as a press of itself and would be recorded.
        if is_modifier(keyval) {
            return;
        }

        let mods = state & gtk::accelerator_get_default_mod_mask();
        let key_name = gtk::accelerator_name(keyval.into_glib(), mods)
            .map(|name| name.to_string())
            .unwrap_or_default();

        // Enter without modifiers is "submit" once something is recorded.
        if !self.hotkey.borrow().is_empty() && key_name == "Return" {
            self.save_and_close();
            return;
        }
        if !self.hotkey.borrow().is_empty() && key_name == "BackSpace" {
            self.set_hotkey("");
            return;
        }
        // At least one modifier is required.
        if mods.is_empty() {
            return;
        }
        self.set_hotkey(&key_name);
    }
}

impl Default for HotkeyDialog {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn modifier_keys_are_recognized_by_name() {
        // `Key` is just a key value, so the helper is the pure name check.
        assert!(super::is_modifier_name("Control_L"));
        assert!(super::is_modifier_name("Super_R"));
        assert!(!super::is_modifier_name("space"));
        assert!(!super::is_modifier_name("a"));
    }
}
