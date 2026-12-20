//! Shortcuts config and Shortcut data class, mirroring
//! `ulauncher/modes/shortcuts/shortcuts.py`.

use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use indexmap::IndexMap;

use crate::data::{ConfError, DataClassSpec, DataObject, KeyValueConf, KeyValueSpec};
use crate::fold_user_path::fold_user_path;
use crate::json::Json;
use crate::paths;

pub fn shortcut_icon_replacement(value: &str) -> String {
    // Equivalent to re.sub(r"/media/(.*?)-icon", "/icons/\\1", value), non-greedy.
    let mut output = String::with_capacity(value.len());
    let mut rest = value;
    while let Some(start) = rest.find("/media/") {
        output.push_str(&rest[..start]);
        let after = &rest[start + "/media/".len()..];
        if let Some(icon_pos) = after.find("-icon") {
            output.push_str("/icons/");
            output.push_str(&after[..icon_pos]);
            rest = &after[icon_pos + "-icon".len()..];
        } else {
            output.push_str("/media/");
            rest = after;
        }
    }
    output.push_str(rest);
    output
}

pub struct ShortcutSpec;

impl DataClassSpec for ShortcutSpec {
    fn defaults() -> IndexMap<String, Json> {
        let mut map = IndexMap::new();
        map.insert("name".to_string(), Json::Str(String::new()));
        map.insert("keyword".to_string(), Json::Str(String::new()));
        map.insert("cmd".to_string(), Json::Str(String::new()));
        map.insert("icon".to_string(), Json::Str(String::new()));
        map.insert("is_default_search".to_string(), Json::Bool(false));
        map.insert("run_without_argument".to_string(), Json::Bool(false));
        map.insert("added".to_string(), Json::Int(0));
        map.insert("id".to_string(), Json::Str(String::new()));
        map
    }

    fn set_item(
        data: &mut IndexMap<String, Json>,
        key: &str,
        value: Json,
    ) -> Result<(), ConfError> {
        let mut value = value;
        if key == "added" {
            if let Json::Float(number) = value {
                value = Json::Int(number.trunc() as i128);
            }
        }
        if key == "icon" {
            if let Json::Str(text) = &value {
                let folded = fold_user_path(text);
                value = Json::Str(shortcut_icon_replacement(&folded));
            }
        }
        data.insert(key.to_string(), value);
        Ok(())
    }
}

pub type Shortcut = DataObject<ShortcutSpec>;

impl Shortcut {
    pub fn make(
        name: &str,
        keyword: &str,
        cmd: &str,
        icon: &str,
        is_default_search: bool,
        added: i64,
        id: &str,
    ) -> Self {
        let mut shortcut = Shortcut::default();
        shortcut.set_str("name", name).unwrap();
        shortcut.set_str("keyword", keyword).unwrap();
        shortcut.set_str("cmd", cmd).unwrap();
        shortcut.set_str("icon", icon).unwrap();
        shortcut
            .set_bool("is_default_search", is_default_search)
            .unwrap();
        shortcut.set_int("added", added).unwrap();
        shortcut.set_str("id", id).unwrap();
        shortcut
    }

    pub fn name(&self) -> String {
        self.get_str_or("name", "")
    }

    pub fn keyword(&self) -> String {
        self.get_str_or("keyword", "")
    }

    pub fn cmd(&self) -> String {
        self.get_str_or("cmd", "")
    }

    pub fn icon(&self) -> String {
        self.get_str_or("icon", "")
    }

    pub fn is_default_search(&self) -> bool {
        self.get_bool_or("is_default_search", false)
    }

    pub fn run_without_argument(&self) -> bool {
        self.get_bool_or("run_without_argument", false)
    }

    pub fn added(&self) -> i64 {
        self.get_i64_or("added", 0)
    }

    pub fn id(&self) -> String {
        self.get_str_or("id", "")
    }
}

pub fn initial_shortcuts() -> Vec<Shortcut> {
    let assets = paths::assets();
    vec![
        Shortcut::make(
            "Google Search",
            "g",
            "https://google.com/search?q=%s",
            &format!("{}/icons/google-search.png", assets.display()),
            true,
            0,
            "googlesearch",
        ),
        Shortcut::make(
            "Stack Overflow",
            "so",
            "https://stackoverflow.com/search?q=%s",
            &format!("{}/icons/stackoverflow.svg", assets.display()),
            true,
            0,
            "stackoverflow",
        ),
        Shortcut::make(
            "Wikipedia",
            "wiki",
            "https://en.wikipedia.org/wiki/%s",
            &format!("{}/icons/wikipedia.png", assets.display()),
            true,
            0,
            "wikipedia",
        ),
    ]
}

fn shortcuts_file_path() -> PathBuf {
    paths::config().join("shortcuts.json")
}

pub struct ShortcutsSpec;

impl KeyValueSpec for ShortcutsSpec {
    type Value = Shortcut;

    fn on_load(path: &std::path::Path, conf: &KeyValueConf<Self>) {
        if !path.exists() {
            let added = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|duration| duration.as_secs() as i64)
                .unwrap_or(0);
            let mut map = IndexMap::new();
            for mut shortcut in initial_shortcuts() {
                shortcut.set_int("added", added).unwrap();
                map.insert(shortcut.id(), shortcut.to_json());
            }
            let _ = conf.save_map(&map);
        }
    }
}

pub type Shortcuts = KeyValueConf<ShortcutsSpec>;

pub fn load_shortcuts() -> Shortcuts {
    Shortcuts::load(shortcuts_file_path())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coerces_legacy_icon_path() {
        let mut shortcut = Shortcut::default();
        shortcut
            .set_str("icon", "/media/google-search-icon.svg")
            .unwrap();
        assert_eq!(shortcut.icon(), "/icons/google-search.svg");
    }

    #[test]
    fn folds_user_icon_path() {
        let home = crate::paths::home();
        let path = home.join("icons").join("custom.png");
        let mut shortcut = Shortcut::default();
        shortcut.set_str("icon", path.to_string_lossy()).unwrap();
        assert_eq!(shortcut.icon(), "~/icons/custom.png");
    }

    #[test]
    fn converts_legacy_float_timestamp() {
        let mut shortcut = Shortcut::default();
        shortcut.set("added", Json::Float(123.5)).unwrap();
        assert_eq!(shortcut.added(), 123);
    }

    #[test]
    fn icon_regex_handles_multiple_matches_and_non_greedy() {
        assert_eq!(
            shortcut_icon_replacement("/media/google-search-icon.svg"),
            "/icons/google-search.svg"
        );
        assert_eq!(
            shortcut_icon_replacement("/x/media/a-icon.svg/media/b-icon.svg"),
            "/x/icons/a.svg/icons/b.svg"
        );
        assert_eq!(
            shortcut_icon_replacement("/media/no-suffix"),
            "/media/no-suffix"
        );
    }

    #[test]
    fn initial_shortcuts_have_expected_ids() {
        let ids: Vec<String> = initial_shortcuts().iter().map(Shortcut::id).collect();
        assert_eq!(ids, vec!["googlesearch", "stackoverflow", "wikipedia"]);
    }
}
