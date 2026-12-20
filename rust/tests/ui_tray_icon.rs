//! Tray icon icon-selection and menu construction, mirroring
//! `ulauncher/ui/helpers/tray_icon.py`.
//!
//! GTK binds to the thread that initializes it, so this binary holds one test.

use std::rc::Rc;

use gtk::prelude::*;
use ulauncher_rs::json::Json;
use ulauncher_rs::settings::Settings;
use ulauncher_rs::ui::helpers::tray_icon::{
    choose_icon, detect_library, icon_asset_path, TrayActions, TrayIcon,
};

fn actions() -> TrayActions {
    TrayActions {
        show_launcher: Rc::new(|| {}),
        show_preferences: Rc::new(|_| {}),
        quit: Rc::new(|| {}),
    }
}

#[test]
fn tray_icon_selection() {
    if let Err(error) = gtk::init() {
        eprintln!("no display, skipping: {error}");
        return;
    }

    // This machine has neither XApp nor AppIndicator; detection must still be
    // safe and produce `None` (a machine that has them would produce `Some`).
    let detected = detect_library(true);
    let _ = detect_library(false);

    let settings =
        Settings::from_pairs(&[("tray_icon_name", Json::Str("mine".to_string()))]).unwrap();

    // The preferred icon exists in the theme.
    let (name, dir) = choose_icon(&settings, |candidate| candidate == "mine");
    assert_eq!(name, "mine");
    assert_eq!(dir, "");

    // Only the stock v6 name resolves.
    let (name, dir) = choose_icon(&settings, |candidate| {
        candidate == "ulauncher-indicator-symbolic"
    });
    assert_eq!(name, "ulauncher-indicator-symbolic");
    assert_eq!(dir, "");

    // Nothing resolves at all: the generic `find` icon stays, with no directory
    // (unless an asset happens to exist, which is what the shipped install has).
    let (name, dir) = choose_icon(&settings, |_| false);
    let assets = icon_asset_path();
    let expected = ["ulauncher-indicator-symbolic", "ulauncher-indicator"]
        .into_iter()
        .find(|candidate| assets.join(format!("{candidate}.svg")).is_file());
    match expected {
        Some(candidate) => {
            assert_eq!(name, candidate);
            assert_eq!(dir, assets.to_string_lossy());
        }
        None => {
            assert_eq!(name, "find");
            assert_eq!(dir, "");
        }
    }

    // With no settings the defaults are the v6 name and the v5 name.
    let defaults = Settings::new();
    let (name, _) = choose_icon(&defaults, |candidate| {
        candidate == "ulauncher-indicator-symbolic"
    });
    assert_eq!(name, "ulauncher-indicator-symbolic");

    // The asset directory is under the installed assets.
    assert!(icon_asset_path().ends_with("icons/system/status"));

    // Without a library the menu stays empty and switching is a no-op.
    let tray = TrayIcon::new(false, actions());
    assert_eq!(tray.supported(), detected.is_some());
    if !tray.supported() {
        assert_eq!(tray.menu().children().len(), 0);
        tray.switch(true);
        tray.switch(false);
    }
}
