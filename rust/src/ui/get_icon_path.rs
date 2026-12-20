//! Turning an icon name into a file path, mirroring
//! `ulauncher/ui/get_icon_path.py`.

use std::cell::RefCell;

use gtk::prelude::*;

use crate::fold_user_path::expand_user;

thread_local! {
    /// `Gtk.IconTheme.get_default()` resolved once per thread, like the Python
    /// module-level global.
    static ICON_THEME: RefCell<Option<gtk::IconTheme>> = const { RefCell::new(None) };
}

fn with_icon_theme<F, R>(func: F) -> Option<R>
where
    F: FnOnce(&gtk::IconTheme) -> R,
{
    ICON_THEME.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.is_none() {
            *slot = gtk::IconTheme::default();
        }
        slot.as_ref().map(func)
    })
}

/// The path of a themed icon, `None` when the theme has no such icon.
///
/// An absolute path (after `~` expansion) is returned unchanged; the lookup is
/// only for names.
pub fn get_icon_path(icon: &str, size: i32) -> Option<String> {
    if icon.is_empty() {
        return None;
    }
    let icon = expand_user(icon);
    if icon.starts_with('/') {
        return Some(icon);
    }
    let info =
        with_icon_theme(|theme| theme.lookup_icon(&icon, size, gtk::IconLookupFlags::FORCE_SIZE))??;
    match info.filename() {
        Some(path) => Some(path.to_string_lossy().into_owned()),
        None => {
            log::warn!(
                "Error occurred when trying to load icon path '{icon}' (no filename in the icon info)."
            );
            log::info!(
                "If this happens often, please see https://github.com/Ulauncher/Ulauncher/discussions/1346"
            );
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::get_icon_path;

    #[test]
    fn absolute_paths_pass_through() {
        assert_eq!(
            get_icon_path("/usr/share/icons/hicolor/48x48/apps/foo.png", 48).as_deref(),
            Some("/usr/share/icons/hicolor/48x48/apps/foo.png")
        );
    }

    #[test]
    fn empty_name_has_no_path() {
        assert_eq!(get_icon_path("", 32), None);
    }

    #[test]
    fn expands_a_leading_tilde() {
        // `paths()` resolves the home directory once per process, so compare
        // against that same value instead of setting HOME (which would race the
        // other tests).
        let expected = format!("{}/pic.png", ulauncher_rs_home());
        assert_eq!(
            get_icon_path("~/pic.png", 32).as_deref(),
            Some(expected.as_str())
        );
    }

    fn ulauncher_rs_home() -> String {
        crate::paths::home().to_string_lossy().into_owned()
    }

    // Themed lookups need GTK, which binds to one thread per process; they are
    // exercised in `tests/ui_gtk_icons.rs` instead.
}
