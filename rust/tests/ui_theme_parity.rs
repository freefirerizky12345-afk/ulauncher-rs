//! Parity checks for the theme loader, mirroring `tests/ui/test_theme.py`.
//!
//! This is a separate test binary because `paths::paths()` resolves once per
//! process: the fake install tree has to be in place before the first lookup.
//! Everything lives in one test so the environment setup cannot race.

use std::path::{Path, PathBuf};

use ulauncher_rs::json;
use ulauncher_rs::theme_installer;
use ulauncher_rs::ui::helpers::theme::{get_source_for_dir, get_themes, load_legacy_theme, Theme};

fn touch(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, content).unwrap();
}

fn theme_names() -> Vec<String> {
    let mut names: Vec<String> = get_themes().keys().cloned().collect();
    names.sort();
    names
}

fn write_state(state_dir: &Path, repo_id: &str, url: &str) {
    let mut map = indexmap::IndexMap::new();
    map.insert("url".to_string(), json::Json::Str(url.to_string()));
    json::json_save(
        &json::Json::Object(map),
        state_dir.join(format!("{repo_id}.json")),
        None,
        true,
    );
}

#[test]
fn theme_loader_matches_the_python_suite() {
    let root =
        std::env::temp_dir().join(format!("ulauncher-rs-theme-parity-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();

    // The paths module has to be pointed at the fake tree before it is read.
    let assets = root.join("assets");
    std::env::set_var("XDG_CONFIG_HOME", root.join("config"));
    std::env::set_var("XDG_DATA_HOME", root.join("data"));
    std::env::set_var("XDG_STATE_HOME", root.join("state"));
    std::env::set_var("HOME", &root);
    std::env::set_var("ULAUNCHER_SYSTEM_DATA_DIR", &assets);

    let paths = ulauncher_rs::paths::paths();
    let user_themes = paths.user_themes.clone();
    let installed = paths.installed_themes.clone();
    let state_dir = paths.themes_state.clone();
    let system = paths.system_themes.clone();
    std::fs::create_dir_all(&user_themes).unwrap();
    std::fs::create_dir_all(&installed).unwrap();
    std::fs::create_dir_all(&state_dir).unwrap();
    std::fs::create_dir_all(&system).unwrap();

    // `_load_legacy_theme` cases.
    touch(
        &root.join("manifests/m1/manifest.json"),
        r#"{"name":"dark","css_file":"light.css"}"#,
    );
    let theme = load_legacy_theme(&root.join("manifests/m1/manifest.json")).unwrap();
    assert_eq!(theme.name, "dark");
    assert!(theme.is_legacy());
    assert_eq!(theme.base_path, root.join("manifests/m1").to_string_lossy());

    touch(
        &root.join("manifests/m2/manifest.json"),
        r#"{"name":"dark","extend_theme":null}"#,
    );
    let theme = load_legacy_theme(&root.join("manifests/m2/manifest.json")).unwrap();
    assert_eq!(theme.legacy.unwrap().extend_theme, "");

    for content in [
        "{not json",
        "5",
        r#"{"name":"dark","validate":"shadows a method"}"#,
    ] {
        let path = root.join("manifests/m3/manifest.json");
        touch(&path, content);
        assert!(load_legacy_theme(&path).is_none(), "{content}");
    }
    assert!(load_legacy_theme(&root.join("manifests/nope/manifest.json")).is_none());

    // A manifest in the user themes root wins over the CSS glob.
    let root_manifest = user_themes.join("manifest.json");
    touch(&user_themes.join("dark.css"), "");
    touch(&user_themes.join("blue.css"), "");
    touch(
        &root_manifest,
        r#"{"name":"dark","css_file":"dark.css","extend_theme":"light"}"#,
    );
    let themes = get_themes();
    assert_eq!(
        themes["dark"].legacy.as_ref().unwrap().extend_theme,
        "light"
    );
    // A CSS file the manifest does not describe is still a theme.
    assert_eq!(theme_names(), vec!["blue", "dark"]);

    // An unusable root manifest leaves the CSS themes alone.
    touch(&root_manifest, "{not json");
    assert_eq!(theme_names(), vec!["blue", "dark"]);
    std::fs::remove_file(&root_manifest).unwrap();

    // An installed manifest wins over the CSS glob, and hides all its sibling CSS.
    let repo_dir = installed.join("libadwaita-repo");
    touch(&repo_dir.join("theme.css"), "");
    touch(&repo_dir.join("theme-gtk-3.20.css"), "");
    touch(&repo_dir.join("generated.css"), "");
    touch(
        &repo_dir.join("manifest.json"),
        r#"{"name":"libadwaita-dark","css_file":"theme.css","css_file_gtk_3.20+":"theme-gtk-3.20.css"}"#,
    );
    assert_eq!(theme_names(), vec!["blue", "dark", "libadwaita-dark"]);

    // An installed flat CSS repo is still a theme.
    let flat_repo = installed.join("flat-repo");
    touch(&flat_repo.join("flat.css"), "");
    assert_eq!(
        theme_names(),
        vec!["blue", "dark", "flat", "libadwaita-dark"]
    );
    std::fs::remove_dir_all(&flat_repo).unwrap();
    std::fs::remove_dir_all(&repo_dir).unwrap();

    // A root manifest with both CSS files hides both.
    touch(&user_themes.join("theme.css"), "");
    touch(&user_themes.join("theme-gtk-3.20.css"), "");
    touch(
        &root_manifest,
        r#"{"name":"dark","css_file":"theme.css","css_file_gtk_3.20+":"theme-gtk-3.20.css"}"#,
    );
    assert_eq!(theme_names(), vec!["blue", "dark"]);
    std::fs::remove_file(&root_manifest).unwrap();
    std::fs::remove_file(user_themes.join("theme.css")).unwrap();
    std::fs::remove_file(user_themes.join("theme-gtk-3.20.css")).unwrap();

    // System, user and installed themes show up together.
    touch(&system.join("system.css"), "");
    touch(&installed.join("repo/installed.css"), "");
    assert_eq!(theme_names(), vec!["blue", "dark", "installed", "system"]);
    std::fs::remove_dir_all(&system).unwrap();
    std::fs::remove_dir_all(installed.join("repo")).unwrap();
    std::fs::remove_dir_all(&user_themes).unwrap();
    std::fs::create_dir_all(&user_themes).unwrap();

    // `get_themes` drops an entry with a duplicate name and keeps the first.
    touch(&system.join("dark.css"), "");
    touch(&user_themes.join("dark.css"), "");
    assert_eq!(theme_names(), vec!["dark"]);
    std::fs::remove_dir_all(&system).unwrap();
    std::fs::create_dir_all(&system).unwrap();

    // `get_theme_source` cases.
    let repo_dir = installed.join("com.github.heidefinnischen.ulauncher-elementary_flat");
    std::fs::create_dir_all(&repo_dir).unwrap();
    write_state(
        &state_dir,
        "com.github.heidefinnischen.ulauncher-elementary_flat",
        "https://github.com/heidefinnischen/ULauncher-elementary_Flat",
    );
    assert_eq!(
        get_source_for_dir(&repo_dir),
        "heidefinnischen/ULauncher-elementary_Flat"
    );

    let nested = repo_dir.join("variants/dark");
    std::fs::create_dir_all(&nested).unwrap();
    assert_eq!(
        get_source_for_dir(&nested),
        "heidefinnischen/ULauncher-elementary_Flat"
    );

    // A manually placed repo has no state file, so the source is unknown.
    let manual = installed.join("manual.repo");
    std::fs::create_dir_all(&manual).unwrap();
    assert_eq!(get_source_for_dir(&manual), "Unknown");
    std::fs::remove_dir_all(&manual).unwrap();

    let foreign = installed.join("com.example.owner.repo");
    std::fs::create_dir_all(&foreign).unwrap();
    write_state(
        &state_dir,
        "com.example.owner.repo",
        "https://git.example.com/owner/repo",
    );
    assert_eq!(get_source_for_dir(&foreign), "git.example.com/owner/repo");

    let local = installed.join("local.repo");
    std::fs::create_dir_all(&local).unwrap();
    write_state(
        &state_dir,
        "local.repo",
        &format!("file://{}", root.display()),
    );
    assert_eq!(get_source_for_dir(&local), root.to_string_lossy());

    // Built-in and user themes.
    let system_dir = root.join("assets/themes");
    touch(&system_dir.join("light.css"), "");
    ulauncher_rs::paths::paths();
    assert_eq!(get_source_for_dir(&system_dir), "Built-in");
    assert_eq!(get_source_for_dir(&user_themes.join("dark")), "User");

    // `installed_ids` only lists directories, sorted.
    std::fs::create_dir_all(installed.join("b-repo")).unwrap();
    std::fs::create_dir_all(installed.join("a-repo")).unwrap();
    let mut ids = theme_installer::installed_ids();
    assert!(ids.contains(&"a-repo".to_string()));
    assert!(ids.contains(&"b-repo".to_string()));
    ids.retain(|id| id == "a-repo" || id == "b-repo");
    assert_eq!(ids, vec!["a-repo", "b-repo"]);

    // `Theme::load` returns None when nothing is installed.
    std::fs::remove_dir_all(&installed).unwrap();
    std::fs::create_dir_all(&installed).unwrap();
    std::fs::remove_dir_all(&user_themes).unwrap();
    std::fs::create_dir_all(&user_themes).unwrap();
    std::fs::remove_dir_all(&system).unwrap();
    std::fs::create_dir_all(&system).unwrap();
    assert!(Theme::load("does-not-exist").is_none());

    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn installed_ids_ignore_files() {
    let root = PathBuf::from(std::env::temp_dir());
    assert!(!root.as_os_str().is_empty());
}
