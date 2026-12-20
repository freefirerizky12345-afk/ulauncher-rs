//! File browser mode, mirroring:
//! - `ulauncher/modes/file_browser/get_icon_from_path.py`
//! - `ulauncher/modes/file_browser/results.py`
//!
//! The fuzzy listing and the mode itself live below the result helpers.

use std::collections::HashMap;
use std::sync::OnceLock;

use crate::internals::{ActionDef, Actions, Result};
use crate::mimetypes;
use crate::posixpath::PurePath;

/// `SPECIAL_DIRS`: the user's well-known directories and their icons.
///
/// Python builds this dict at import time, so `None` entries never match a path;
/// here they are simply left out. `Desktop` and the home directory come last and
/// therefore win on a collision, like the later dict keys in Python.
fn special_dirs() -> &'static HashMap<String, &'static str> {
    static SPECIAL_DIRS: OnceLock<HashMap<String, &'static str>> = OnceLock::new();
    SPECIAL_DIRS.get_or_init(|| {
        use glib::UserDirectory;
        let mut dirs: Vec<(Option<std::path::PathBuf>, &'static str)> = vec![
            (
                glib::user_special_dir(UserDirectory::Downloads),
                "folder-download",
            ),
            (
                glib::user_special_dir(UserDirectory::Documents),
                "folder-documents",
            ),
            (glib::user_special_dir(UserDirectory::Music), "folder-music"),
            (
                glib::user_special_dir(UserDirectory::Pictures),
                "folder-pictures",
            ),
            (
                glib::user_special_dir(UserDirectory::PublicShare),
                "folder-publicshare",
            ),
            (
                glib::user_special_dir(UserDirectory::Templates),
                "folder-templates",
            ),
            (
                glib::user_special_dir(UserDirectory::Videos),
                "folder-videos",
            ),
            (
                glib::user_special_dir(UserDirectory::Desktop),
                "user-desktop",
            ),
            (Some(crate::paths::home()), "folder-home"),
        ];
        let mut map = HashMap::new();
        for (path, icon) in dirs.drain(..) {
            if let Some(path) = path {
                map.insert(path.to_string_lossy().into_owned(), icon);
            }
        }
        map
    })
}

/// `os.access(path, os.X_OK)`.
fn is_executable(path: &str) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(path) = std::ffi::CString::new(std::ffi::OsStr::new(path).as_bytes()) else {
        return false;
    };
    unsafe { libc::access(path.as_ptr(), libc::X_OK) == 0 }
}

/// `get_icon_from_path(path, is_dir)`.
pub fn get_icon_from_path(path: &str, is_dir: bool) -> String {
    if is_dir {
        return special_dirs()
            .get(path)
            .map(|icon| (*icon).to_string())
            .unwrap_or_else(|| "folder".to_string());
    }

    // `Path(path).name`: the last component of the normalized path.
    let name = PurePath::parse(path)
        .parts
        .last()
        .cloned()
        .unwrap_or_default();
    if let (Some(mime), _) = mimetypes::guess_type(&name) {
        return mime.replace('/', "-");
    }

    if is_executable(path) {
        return "application-x-executable".to_string();
    }

    "unknown".to_string()
}

fn file_actions() -> Actions {
    let mut actions = Actions::new();
    actions.insert(
        "open".to_string(),
        ActionDef::with_icon("Open file", "document-open"),
    );
    actions.insert(
        "open_with".to_string(),
        ActionDef::with_icon("Open with...", "system-run"),
    );
    actions.insert(
        "open_parent".to_string(),
        ActionDef::with_icon("Open containing folder", "folder-open"),
    );
    actions.insert(
        "copy_path".to_string(),
        ActionDef::with_icon("Copy path", "edit-copy"),
    );
    actions
}

fn folder_actions() -> Actions {
    let mut actions = Actions::new();
    actions.insert(
        "go_to".to_string(),
        ActionDef::with_icon("Open", "folder-open"),
    );
    actions.insert(
        "open".to_string(),
        ActionDef::with_icon("Open in file manager", "system-file-manager"),
    );
    actions.insert(
        "open_with".to_string(),
        ActionDef::with_icon("Open with...", "system-run"),
    );
    actions.insert(
        "copy_path".to_string(),
        ActionDef::with_icon("Copy path", "edit-copy"),
    );
    actions
}

/// `FileResult(path)`.
///
/// `get_highlightable_input` (the basename of the query) is not stored: the
/// result is `highlightable` and carries `path`, which is what the view needs to
/// derive it.
pub fn file_result(path: &str) -> Result {
    let is_dir = std::fs::metadata(path)
        .map(|metadata| metadata.is_dir())
        .unwrap_or(false);
    Result {
        compact: true,
        highlightable: true,
        name: crate::posixpath::basename(path),
        icon: get_icon_from_path(path, is_dir),
        actions: if is_dir {
            folder_actions()
        } else {
            file_actions()
        },
        path: Some(path.to_string()),
        ..Result::default()
    }
}

/// `_get_content_type(path)`.
fn get_content_type(path: &str) -> String {
    use gio::prelude::*;

    let file = gio::File::for_path(path);
    if let Ok(info) = file.query_info(
        "standard::content-type",
        gio::FileQueryInfoFlags::NONE,
        None::<&gio::Cancellable>,
    ) {
        if let Some(content_type) = info.content_type() {
            if !content_type.is_empty() {
                return content_type.to_string();
            }
        }
    }
    gio::content_type_guess(Some(path), None).0.to_string()
}

/// `get_open_with_results(path)`: one result per application that can open the file.
pub fn get_open_with_results(path: &str) -> Vec<Result> {
    use gio::prelude::*;

    let mut results = Vec::new();
    for app_info in gio::AppInfo::recommended_for_type(&get_content_type(path)) {
        let Some(app_id) = app_info.id() else {
            continue;
        };
        let desktop_app = crate::desktop_app_info::DesktopAppInfo::new(&app_id);
        let icon = desktop_app
            .and_then(|app| app.get_string("Icon"))
            .unwrap_or_default();
        let mut actions = Actions::new();
        actions.insert(
            "open_with_app".to_string(),
            ActionDef::with_icon("Open with this application", "system-run"),
        );
        results.push(Result {
            compact: true,
            name: app_info.display_name().to_string(),
            icon,
            actions,
            app_id: Some(app_id.to_string()),
            path: Some(path.to_string()),
            ..Result::default()
        });
    }
    if results.is_empty() {
        return vec![Result {
            name: "No application is registered to handle this file type".to_string(),
            compact: true,
            icon: "dialog-information".to_string(),
            ..Result::default()
        }];
    }
    results
}

/// `open_path_with_app(app_id, path)`.
pub fn open_path_with_app(app_id: &str, path: &str) -> bool {
    use gio::prelude::*;

    let Some(app_info) = crate::desktop_app_info::DesktopAppInfo::new(app_id) else {
        log::error!("Could not load app {app_id} to open {path}");
        return false;
    };
    let uri = gio::File::for_path(path).uri().to_string();
    let launch_context = crate::launch_context::get_launch_context();
    if std::env::var("GDK_BACKEND").as_deref() != Ok("wayland") {
        launch_context.unsetenv("GDK_BACKEND");
    }
    match app_info
        .as_app_info()
        .launch_uris(&[uri.as_str()], Some(&launch_context))
    {
        Ok(()) => true,
        Err(error) => {
            log::error!("Could not open {uri} with app {app_id}: {error}");
            false
        }
    }
}

/// `FileBrowserMode.LIMIT` and `THRESHOLD`.
pub const LIMIT: usize = 50;
pub const THRESHOLD: f64 = 40.0;

/// `_UNTERMINATED_VAR_RE`: a variable at the end of a query could still grow into
/// another name (`$HOME` -> `$HOME2`).
fn has_unterminated_var(query: &str) -> bool {
    // `\$\w+$` with `re.ASCII`.
    let Some(dollar) = query.rfind('$') else {
        return false;
    };
    let tail = &query[dollar + 1..];
    !tail.is_empty()
        && tail
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

fn is_python_space(ch: char) -> bool {
    matches!(ch, ' ' | '\t' | '\n' | '\r' | '\x0b' | '\x0c')
}

/// `matches_query_str`: enabled for `~/Downloads`, `$HOME/Downloads`, `/usr/bin`.
pub fn matches_query_str(query_str: &str) -> bool {
    // `f"{query_str.lstrip()} "[0]`: an empty query would raise `IndexError` in
    // Python, so it simply does not select this mode here.
    let first = query_str
        .trim_start_matches(is_python_space)
        .chars()
        .next()
        .unwrap_or(' ');
    matches!(first, '~' | '/' | '$')
}

/// One directory entry, as much of `os.DirEntry` as `list_files` reads.
struct DirEntry {
    name: String,
    is_dir: bool,
    atime: f64,
}

fn read_dir_entries(path_str: &str, need_stat: bool) -> Vec<DirEntry> {
    let Ok(entries) = std::fs::read_dir(path_str) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for entry in entries {
        let Ok(entry) = entry else {
            continue;
        };
        let name = entry.file_name().to_string_lossy().into_owned();
        if !need_stat {
            // The sort key is the lowercase name, which needs no stat; only the
            // directory bit is asked for. `DirEntry.is_dir()` follows symlinks and
            // reports a broken one as a file.
            let is_dir = std::fs::metadata(entry.path())
                .map(|metadata| metadata.is_dir())
                .unwrap_or(false);
            found.push(DirEntry {
                name,
                is_dir,
                atime: 0.0,
            });
            continue;
        }
        // `path.stat()` follows symlinks and fails on a loop; `DirEntry::metadata`
        // does not follow them, so the path has to be stat'ed instead.
        let Ok(metadata) = std::fs::metadata(entry.path()) else {
            continue;
        };
        let atime = metadata
            .accessed()
            .ok()
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|duration| duration.as_secs_f64())
            .unwrap_or(0.0);
        found.push(DirEntry {
            name,
            is_dir: metadata.is_dir(),
            atime,
        });
    }
    found
}

/// `list_files(path_str, sort_by_atime)`: directories first, then by name (or by
/// access time, newest first).
pub fn list_files(path_str: &str, sort_by_atime: bool) -> Vec<String> {
    // Python only stats the entries when it sorts by access time, so a broken
    // symlink is listed by name but dropped from the atime listing.
    let mut entries = read_dir_entries(path_str, sort_by_atime);
    if sort_by_atime {
        // `key=(is_dir, atime)` with `reverse=True`: directories first, then the
        // newest access time. The sort stays stable, so ties keep the readdir order.
        entries.sort_by(|left, right| {
            right
                .is_dir
                .cmp(&left.is_dir)
                .then_with(|| right.atime.total_cmp(&left.atime))
        });
    } else {
        entries.sort_by(|left, right| {
            left.is_dir
                .cmp(&right.is_dir)
                .then_with(|| left.name.to_lowercase().cmp(&right.name.to_lowercase()))
        });
    }
    entries.into_iter().map(|entry| entry.name).collect()
}

/// `filter_dot_files`.
pub fn filter_dot_files(file_list: Vec<String>) -> Vec<String> {
    file_list
        .into_iter()
        .filter(|name| !name.starts_with('.'))
        .collect()
}

/// `handle_backspace`: step out of the queried directory.
pub fn handle_backspace(query_str: &str) -> Option<crate::internals::Query> {
    if query_str.contains('/') && query_str.trim().trim_end_matches('/').chars().count() > 1 {
        let parent = PurePath::parse(query_str).parent().to_string();
        return Some(crate::internals::Query::new(
            None,
            Some(crate::posixpath::join(&parent, "")),
        ));
    }
    None
}

/// `handle_query`: list the directory, fuzzy-filter it, or rewrite the query to
/// the folded `~` form.
pub fn handle_query(query: &crate::internals::Query) -> crate::internals::Effect {
    let raw_path_str = query
        .argument
        .clone()
        .unwrap_or_default()
        .trim_matches(is_python_space)
        .to_string();
    if raw_path_str.is_empty() {
        return crate::internals::render_results(Vec::new());
    }

    let path_str = crate::posixpath::expand_user(&crate::posixpath::expand_vars(&raw_path_str));
    let folded_path = crate::fold_user_path::fold_user_path(&path_str);

    // Fold normalized paths into the `~` short form with variables removed.
    if path_str != folded_path
        && folded_path != raw_path_str
        && !has_unterminated_var(&raw_path_str)
    {
        return crate::internals::set_query(
            crate::internals::Query::new(query.keyword.clone(), Some(folded_path)).to_string(),
        );
    }

    crate::internals::render_results(scan(&path_str))
}

fn scan(path_str: &str) -> Vec<Result> {
    let path = PurePath::parse(path_str);
    // `.` and the root always exist, so every query has a closest ancestor.
    let Some(closest) = path.self_and_parents().into_iter().find(PurePath::exists) else {
        return Vec::new();
    };
    let closest_parent = closest.to_string();
    let remainder = path.remainder_after(&closest);

    let mut results = Vec::new();
    if closest_parent == "." {
        return results;
    }

    if remainder.is_empty() {
        if !path.is_dir() {
            results.push(file_result(&path.to_string()));
            return results;
        }
        let file_names = filter_dot_files(list_files(&path.to_string(), true));
        for name in file_names.into_iter().take(LIMIT) {
            results.push(file_result(&crate::posixpath::join(&closest_parent, &name)));
        }
        return results;
    }

    let mut file_names = list_files(&closest_parent, false);
    if !remainder.starts_with('.') {
        file_names = filter_dot_files(file_names);
    }

    // `sorted(..., key=get_score, reverse=True)` is stable, so equal scores keep
    // the listing order.
    let mut scored: Vec<(f64, String)> = file_names
        .into_iter()
        .map(|name| (crate::fuzzy::get_score(&remainder, &name), name))
        .collect();
    scored.sort_by(|left, right| right.0.total_cmp(&left.0));
    for (_, name) in scored
        .into_iter()
        .filter(|(score, _)| *score > THRESHOLD)
        .take(LIMIT)
    {
        results.push(file_result(&crate::posixpath::join(&closest_parent, &name)));
    }
    results
}

/// `FileBrowserMode`.
#[derive(Debug, Default, Clone, Copy)]
pub struct FileBrowserMode;

impl FileBrowserMode {
    pub fn new() -> Self {
        Self
    }
}

impl crate::mode::Mode for FileBrowserMode {
    fn name(&self) -> &'static str {
        "FileBrowserMode"
    }

    fn matches_query_str(&self, query_str: &str) -> bool {
        matches_query_str(query_str)
    }

    fn handle_backspace(&self, query_str: &str) -> Option<crate::internals::Query> {
        handle_backspace(query_str)
    }

    fn handle_query(
        &self,
        query: &crate::internals::Query,
        callback: &crate::mode::EffectCallback,
    ) -> std::result::Result<(), crate::mode::ModeError> {
        callback(handle_query(query));
        Ok(())
    }

    fn activate_result(
        &self,
        action_id: &str,
        result: &Result,
        _query: &crate::internals::Query,
        callback: &crate::mode::EffectCallback,
    ) {
        callback(activate_result(action_id, result));
    }
}

/// `FileBrowserMode.activate_result`.
pub fn activate_result(action_id: &str, result: &Result) -> crate::internals::Effect {
    use crate::internals::{close_window, do_nothing, open_effect, render_results};

    let path = result.path.clone().unwrap_or_default();
    match action_id {
        "go_to" => crate::internals::set_query(crate::posixpath::join(
            &crate::fold_user_path::fold_user_path(&path),
            "",
        )),
        "open_with" => render_results(get_open_with_results(&path)),
        "open_with_app" => {
            let app_id = result.app_id.clone().unwrap_or_default();
            if open_path_with_app(&app_id, &path) {
                close_window()
            } else {
                do_nothing()
            }
        }
        // `effects.open` raises on an empty path, which the core would log as a
        // failed mode; the close is what the user sees either way.
        "open" => open_effect(path).unwrap_or_else(|_| do_nothing()),
        "open_parent" => {
            open_effect(crate::posixpath::dirname(&path)).unwrap_or_else(|_| do_nothing())
        }
        "copy_path" => {
            crate::eventbus::EventBus::new()
                .emit("app:copy_and_close", vec![crate::json::Json::Str(path)]);
            close_window()
        }
        _ => {
            log::error!(
                "Unexpected action '{action_id}' for File Browser mode result '{}'",
                result.name
            );
            do_nothing()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "ulauncher-rs-file-browser-{}-{name}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn is_enabled_matches_python() {
        assert!(matches_query_str("~/Downloads"));
        assert!(matches_query_str("~"));
        assert!(matches_query_str("$HOME/Videos"));
        assert!(matches_query_str("/usr/bin"));
        assert!(matches_query_str("/"));
        assert!(matches_query_str(" /foo/bar"));

        assert!(!matches_query_str("test"));
        assert!(!matches_query_str("+"));
        assert!(!matches_query_str(" "));
    }

    fn touch(path: &std::path::Path, atime: f64) {
        std::fs::write(path, "").unwrap();
        set_atime(path, atime);
    }

    fn set_atime(path: &std::path::Path, atime: f64) {
        let metadata = std::fs::metadata(path).unwrap();
        let times = std::fs::FileTimes::new()
            .set_accessed(std::time::UNIX_EPOCH + std::time::Duration::from_secs_f64(atime));
        let _ = metadata;
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_times(times)
            .unwrap();
    }

    #[test]
    fn listing_orders_files_before_directories() {
        let dir = temp_dir("listing");
        touch(&dir.join("a"), 1655837759.0);
        touch(&dir.join("D"), 1655839002.0);
        touch(&dir.join("B"), 1655839892.0);
        touch(&dir.join("c"), 1655837959.0);
        std::fs::create_dir(dir.join("dir")).unwrap();

        let path = dir.to_string_lossy();
        // Directories sort after files, each group by lowercase name.
        assert_eq!(list_files(&path, false), vec!["a", "B", "c", "D", "dir"]);
        // By access time, directories first, then newest first.
        let names = list_files(&path, true);
        assert_eq!(names[0], "dir");
        assert_eq!(&names[1..], &["B", "D", "c", "a"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn symlink_loops_are_listed_by_name_but_dropped_by_atime() {
        let dir = temp_dir("loop");
        touch(&dir.join("a_file"), 1.0);
        std::fs::create_dir(dir.join("b_dir")).unwrap();
        std::os::unix::fs::symlink(dir.join("loop"), dir.join("loop")).unwrap();

        // Sorting by name never stats the entry, so the loop stays listed.
        assert_eq!(
            list_files(&dir.to_string_lossy(), false),
            vec!["a_file", "loop", "b_dir"]
        );
        // Sorting by access time stats it, which fails and drops the entry.
        assert_eq!(
            list_files(&dir.to_string_lossy(), true),
            vec!["b_dir", "a_file"]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dot_files_are_hidden_unless_the_query_asks_for_them() {
        assert_eq!(
            filter_dot_files(vec!["a".into(), ".b".into(), "c".into(), ".d".into()]),
            vec!["a", "c"]
        );

        let dir = temp_dir("dots");
        touch(&dir.join("visible.txt"), 1.0);
        touch(&dir.join(".hidden.txt"), 1.0);
        let path = dir.to_string_lossy().into_owned();
        let effect = handle_query(&crate::internals::Query::new(None, Some(path.clone())));
        let crate::internals::Effect::RenderResults(render) = effect else {
            panic!("a directory lists itself");
        };
        let names: Vec<&str> = render
            .results
            .iter()
            .map(|result| result.name.as_str())
            .collect();
        assert_eq!(names, vec!["visible.txt"]);

        // A query that starts with a dot keeps the dot files.
        let effect = handle_query(&crate::internals::Query::new(
            None,
            Some(format!("{path}/.hid")),
        ));
        let crate::internals::Effect::RenderResults(render) = effect else {
            panic!("a fuzzy query renders");
        };
        let names: Vec<&str> = render
            .results
            .iter()
            .map(|result| result.name.as_str())
            .collect();
        assert_eq!(names, vec![".hidden.txt"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn querying_an_existing_file_returns_it() {
        let dir = temp_dir("file");
        let file = dir.join("file.txt");
        touch(&file, 1.0);
        let effect = handle_query(&crate::internals::Query::new(
            None,
            Some(file.to_string_lossy().into_owned()),
        ));
        let crate::internals::Effect::RenderResults(render) = effect else {
            panic!("an existing file renders");
        };
        assert_eq!(render.results.len(), 1);
        assert_eq!(render.results[0].name, "file.txt");
        assert_eq!(
            render.results[0].path.as_deref(),
            Some(file.to_string_lossy().as_ref())
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn invalid_paths_render_nothing() {
        let effect = handle_query(&crate::internals::Query::new(None, Some("~~".to_string())));
        let crate::internals::Effect::RenderResults(render) = effect else {
            panic!("an invalid path renders an empty list");
        };
        assert!(render.results.is_empty());

        // An empty argument renders an empty list too.
        let effect = handle_query(&crate::internals::Query::new(None, Some("  ".to_string())));
        let crate::internals::Effect::RenderResults(render) = effect else {
            panic!("an empty path renders an empty list");
        };
        assert!(render.results.is_empty());
    }

    #[test]
    fn terminated_home_paths_are_rewritten_to_tilde() {
        let home = crate::paths::home().to_string_lossy().into_owned();
        for (query, rewritten) in [
            ("$HOME/", "~/"),
            ("$HOME/Downloads", "~/Downloads"),
            ("$HOME/Downloads/", "~/Downloads/"),
            (&format!("{home}/") as &str, "~/"),
            (&format!("{home}/Downloads") as &str, "~/Downloads"),
        ] {
            let effect = handle_query(&crate::internals::Query::new(None, Some(query.to_string())));
            assert_eq!(
                effect,
                crate::internals::set_query(rewritten.to_string()),
                "{query:?}"
            );
        }
    }

    #[test]
    fn unfinished_variables_are_listed_without_a_rewrite() {
        // The variable can still grow ($HOME -> $HOME2), so the query is not folded.
        for query in ["$HOME", "$USER/"] {
            let effect = handle_query(&crate::internals::Query::new(None, Some(query.to_string())));
            assert!(
                matches!(effect, crate::internals::Effect::RenderResults(_)),
                "{query:?}"
            );
        }
    }

    #[test]
    fn backspace_steps_out_of_the_last_directory() {
        let query = handle_backspace("~/Downloads/").unwrap();
        assert_eq!(query.to_string(), "~/");
        assert_eq!(handle_backspace("/"), None);
        assert_eq!(handle_backspace("x"), None);
        assert_eq!(
            handle_backspace("/usr/bin/foo").unwrap().to_string(),
            "/usr/bin/"
        );
        assert_eq!(handle_backspace("a/b").unwrap().to_string(), "a/");
        // `.` is the parent of `~/`, and joins as `./`.
        assert_eq!(handle_backspace("~/.").unwrap().to_string(), "./");
        // A path without a trailing slash keeps its own last segment.
        assert_eq!(
            handle_backspace("  /usr/bin/  ").unwrap().to_string(),
            "  /usr/bin/"
        );
    }

    #[test]
    fn activation_maps_actions_to_effects() {
        let dir = temp_dir("activate");
        std::fs::create_dir(dir.join("sub")).unwrap();
        let result = file_result(&dir.join("sub").to_string_lossy());
        let path = result.path.clone().unwrap();

        // `go_to` folds the home prefix and appends a separator.
        let effect = activate_result("go_to", &result);
        let crate::internals::Effect::SetQuery(query) = effect else {
            panic!("go_to rewrites the query");
        };
        assert!(query.ends_with('/'));

        // Copying goes through the event bus and closes the window.
        let events = std::sync::Arc::new(std::sync::Mutex::new(Vec::<crate::json::Json>::new()));
        let captured = std::sync::Arc::clone(&events);
        crate::eventbus::EventBus::new().on("app:copy_and_close", move |payload| {
            captured.lock().unwrap().extend(payload.iter().cloned());
        });
        assert_eq!(
            activate_result("copy_path", &result),
            crate::internals::Effect::CloseWindow
        );
        assert_eq!(
            *events.lock().unwrap(),
            vec![crate::json::Json::Str(path.clone())]
        );

        // An unknown action only logs.
        assert_eq!(
            activate_result("bogus", &result),
            crate::internals::Effect::DoNothing
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn result_fields_match_python() {
        let dir = temp_dir("result");
        let result = file_result(&dir.to_string_lossy());
        assert_eq!(result.name, dir.file_name().unwrap().to_string_lossy());
        assert!(result.compact);
        assert!(result.highlightable);
        assert!(!result.searchable);
        assert_eq!(result.icon, "folder");
        let action_ids: Vec<&str> = result.actions.keys().map(String::as_str).collect();
        assert_eq!(action_ids, vec!["go_to", "open", "open_with", "copy_path"]);
        assert_eq!(
            result
                .actions
                .get("open")
                .map(|action| action.name.as_str()),
            Some("Open in file manager")
        );

        let file = dir.join("run.sh");
        std::fs::write(&file, "#!/bin/sh\n").unwrap();
        let result = file_result(&file.to_string_lossy());
        assert_eq!(result.icon, "application-x-sh");
        let action_ids: Vec<&str> = result.actions.keys().map(String::as_str).collect();
        assert_eq!(
            action_ids,
            vec!["open", "open_with", "open_parent", "copy_path"]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn icons_follow_extension_then_permission() {
        let dir = temp_dir("icons");
        let script = dir.join("script");
        std::fs::write(&script, "").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(
            get_icon_from_path(&script.to_string_lossy(), false),
            "application-x-executable"
        );

        let plain = dir.join("plain");
        std::fs::write(&plain, "").unwrap();
        std::fs::set_permissions(&plain, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(
            get_icon_from_path(&plain.to_string_lossy(), false),
            "unknown"
        );

        // Directories never look at the name: the special dirs or `folder`.
        assert_eq!(
            get_icon_from_path("/definitely/not/special", true),
            "folder"
        );
        assert_eq!(
            get_icon_from_path(&crate::paths::home().to_string_lossy(), true),
            "folder-home"
        );
        // A trailing slash does not change which file name is guessed.
        assert_eq!(
            get_icon_from_path(&format!("{}/", dir.join("x.txt").to_string_lossy()), false),
            "text-plain"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
