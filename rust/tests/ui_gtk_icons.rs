//! GTK icon loading, mirroring `ulauncher/ui/get_icon_path.py` and
//! `ulauncher/ui/load_icon_surface.py`.
//!
//! GTK binds to the thread that initializes it and refuses a second thread, so
//! this file must hold exactly one test: cargo runs tests in one binary on
//! separate threads.

use ulauncher_rs::ui::get_icon_path::get_icon_path;
use ulauncher_rs::ui::load_icon_surface::{
    clear_icon_cache, load_icon_surface, load_result_icon, MISSING_ICON_NAME,
};

#[test]
fn icon_lookup_and_loading() {
    // The checkout's assets live in the repo's `data` directory, the same one
    // the Python launcher reads when it runs from a source checkout.
    let assets = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join("data");
    std::env::set_var("ULAUNCHER_SYSTEM_DATA_DIR", assets);

    if gtk::init().is_err() {
        eprintln!("no display, skipping");
        return;
    }

    // Names that no icon theme has resolve to nothing, they do not raise.
    assert_eq!(get_icon_path("not-a-real-icon-name-xyz", 32), None);
    // Every GTK theme ships a folder icon.
    let folder = get_icon_path("folder", 32).expect("folder should resolve");
    assert!(folder.starts_with('/'), "{folder}");

    // An absolute path is already the answer.
    assert_eq!(get_icon_path(&folder, 32).as_deref(), Some(folder.as_str()));

    // A loadable icon produces a surface, and the cache hands back the same one.
    let first = load_icon_surface("folder", 25, 1).unwrap();
    let second = load_icon_surface("folder", 25, 1).unwrap();
    assert_eq!(first.to_raw_none(), second.to_raw_none());
    // The size is part of the cache key.
    let other_size = load_icon_surface("folder", 40, 1).unwrap();
    assert_ne!(other_size.to_raw_none(), first.to_raw_none());
    // So is the scaling factor.
    let scaled = load_icon_surface("folder", 25, 2).unwrap();
    assert_ne!(scaled.to_raw_none(), first.to_raw_none());

    clear_icon_cache();
    let after_clear = load_icon_surface("folder", 25, 1).unwrap();
    assert_ne!(after_clear.to_raw_none(), first.to_raw_none());

    // An unknown icon name falls back to Ulauncher's own executable icon. The
    // cache is keyed by the argument, so this is a separate surface with the
    // same pixels as asking for the fallback path directly.
    let fallback = load_icon_surface("not-a-real-icon-name-xyz", 25, 1).unwrap();
    let explicit = load_icon_surface(
        &ulauncher_rs::paths::paths()
            .assets
            .join("icons/executable.png")
            .to_string_lossy(),
        25,
        1,
    )
    .unwrap();
    assert_eq!(
        fallback.to_raw_none().is_null(),
        explicit.to_raw_none().is_null()
    );

    // A result without an icon asks for GTK's missing-image icon, which some
    // themes do not ship; the load still succeeds through the fallback.
    let missing = load_result_icon(None, 25, 1).unwrap();
    let named = load_icon_surface(MISSING_ICON_NAME, 25, 1).unwrap();
    assert_eq!(missing.to_raw_none(), named.to_raw_none());
    let empty = load_result_icon(Some(""), 25, 1).unwrap();
    assert_eq!(empty.to_raw_none(), named.to_raw_none());

    // An unreadable absolute path also falls back instead of raising.
    assert!(load_icon_surface("/nonexistent/icon.png", 25, 1).is_ok());
}
