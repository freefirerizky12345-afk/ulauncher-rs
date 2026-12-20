//! Theme discovery and CSS generation, mirroring `ulauncher/ui/helpers/theme.py`.
//!
//! Two kinds of theme exist: a bare `*.css` file next to a directory, and a
//! legacy `manifest.json` that may extend another theme. Both are resolved from
//! the same three roots (built-in, user and installed repos), and a manifest
//! claims its own CSS files so they do not also show up as standalone themes.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use crate::json;
use crate::paths;
use crate::theme_installer;

pub const DEFAULT_THEME: &str = "light";

pub const CSS_RESET: &str = "
* {
  background: initial;
  border: initial;
  border-radius: initial;
  box-shadow: initial;
  color: inherit;
  font: inherit;
  margin: initial;
  padding: initial;
  text-shadow: inherit;
  transition: initial;
  -icon-shadow: inherit;
  outline: initial;
}
";

/// A CSS file a theme's CSS cannot be read from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThemeError(pub String);

impl std::fmt::Display for ThemeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ThemeError {}

/// A theme, either a plain CSS file or a legacy manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Theme {
    pub name: String,
    /// Runtime value; never read from the manifest.
    pub base_path: String,
    /// `None` for a CSS-only theme, `Some` when the theme came from a manifest.
    pub legacy: Option<LegacyFields>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LegacyFields {
    pub css_file: String,
    pub extend_theme: String,
    pub matched_text_hl_colors: BTreeMap<String, String>,
    /// `css_file_gtk_3.20+`: the only supported one when both are set.
    pub css_file_gtk_320: Option<String>,
}

impl Theme {
    pub fn new(name: impl Into<String>, base_path: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            base_path: base_path.into(),
            legacy: None,
        }
    }

    pub fn is_legacy(&self) -> bool {
        self.legacy.is_some()
    }

    pub fn get_css_path(&self) -> PathBuf {
        match &self.legacy {
            Some(fields) => {
                let file = fields
                    .css_file_gtk_320
                    .as_deref()
                    .filter(|value| !value.is_empty())
                    .unwrap_or(&fields.css_file);
                Path::new(&self.base_path).join(file)
            }
            None => Path::new(&self.base_path).join(format!("{}.css", self.name)),
        }
    }

    /// The drop shadow is applied on top of the theme's own CSS.
    pub fn get_shadow_css(&self, shadow_size: i64) -> String {
        format!(
            "\n.app {{ box-shadow: 0 0 {}px rgba(0, 0, 0, 0.5); }}",
            shadow_size.max(0)
        )
    }

    /// Full CSS: the reset, the theme file with relative urls made absolute, the shadow.
    pub fn get_own_css(&self, shadow_size: i64) -> Result<String, ThemeError> {
        let path = self.get_css_path();
        let css = std::fs::read_to_string(&path)
            .map_err(|error| ThemeError(format!("{}{}{}", path.display(), ": ", error)))?;
        let mut out = String::from(CSS_RESET);
        out.push_str(&absolutize_urls(&css, &self.base_path));
        if let Some(fields) = &self.legacy {
            if let Some(color) = fields.matched_text_hl_colors.get("when_not_selected") {
                out.push_str(&format!(".item-highlight {{ color: {color} }}"));
            }
            if let Some(color) = fields.matched_text_hl_colors.get("when_selected") {
                out.push_str(&format!(
                    ".selected.item-box .item-highlight {{ color: {color} }}"
                ));
            }
        }
        out.push_str(&self.get_shadow_css(shadow_size));
        Ok(out)
    }

    /// CSS for a legacy theme and every theme it extends, parents first.
    pub fn get_css(&self, shadow_size: i64) -> Result<String, ThemeError> {
        let Some(fields) = &self.legacy else {
            return self.get_own_css(shadow_size);
        };
        let themes = get_themes();
        let mut chain: Vec<Theme> = vec![self.clone()];
        let mut current = self.clone();
        while let Some(current_fields) = current.legacy.as_ref() {
            if current_fields.extend_theme.is_empty() {
                break;
            }
            let extend_theme = &current_fields.extend_theme;
            let Some(parent) = themes.get(extend_theme).cloned() else {
                log::error!("Cannot extend theme \"{extend_theme}\". It does not exist");
                break;
            };
            if chain.iter().any(|theme| theme.name == parent.name) {
                log::error!(
                    "Theme \"{}\" cannot extend \"{}\" because that forms a cycle",
                    current.name,
                    parent.name
                );
                break;
            }
            chain.push(parent.clone());
            current = parent;
        }
        let _ = fields;
        let mut chunks = Vec::with_capacity(chain.len());
        for theme in chain.iter().rev() {
            chunks.push(theme.get_own_css(shadow_size)?);
        }
        Ok(chunks.join("\n\n"))
    }

    /// Raises when the CSS file is missing or a manifest lacks the required keys.
    pub fn validate(&self) -> Result<(), ThemeError> {
        if let Some(fields) = &self.legacy {
            if self.name.is_empty() {
                return Err(ThemeError("\"name\" is empty".to_string()));
            }
            if fields.css_file.is_empty() {
                return Err(ThemeError("\"css_file\" is empty".to_string()));
            }
        }
        let path = self.get_css_path();
        if !path.is_file() {
            return Err(ThemeError(format!("{} is not a file", path.display())));
        }
        Ok(())
    }

    /// The requested theme, or the default/first one when it is missing.
    pub fn load(theme_name: &str) -> Option<Theme> {
        let themes = get_themes();
        if let Some(theme) = themes.get(theme_name) {
            return Some(theme.clone());
        }
        log::warn!("Couldn't load theme: '{theme_name}'");
        if theme_name != DEFAULT_THEME {
            if let Some(theme) = themes.get(DEFAULT_THEME) {
                return Some(theme.clone());
            }
        }
        themes.values().next().cloned()
    }
}

/// `{base_path}/` before every relative `url("...")` target, matching the Python
/// regex: the match starts after the quote, skips one `./`, and needs a target
/// that is not already absolute.
fn absolutize_urls(css: &str, base_path: &str) -> String {
    let bytes = css.as_bytes();
    let mut out = String::with_capacity(css.len() + base_path.len());
    let mut index = 0usize;
    while index < bytes.len() {
        // The Python regex matches only right after `url("` or `url('`.
        if bytes[index..].starts_with(b"url(")
            && index + 4 < bytes.len()
            && (bytes[index + 4] == b'"' || bytes[index + 4] == b'\'')
        {
            let target_start = index + 5;
            out.push_str(&css[index..target_start]);
            let mut target = target_start;
            // `(\./)?` is consumed by the match, so it disappears from the output.
            if bytes[target..].starts_with(b"./") {
                target += 2;
            }
            // `(?!\/)`: an already absolute target is left alone entirely.
            if target < bytes.len() && bytes[target] != b'/' {
                out.push_str(base_path);
                out.push('/');
            }
            index = target;
            continue;
        }
        out.push(bytes[index] as char);
        index += 1;
    }
    out
}

/// Check that `path` is `root` itself or below it (`path == root or root in path.parents`).
fn within(path: &Path, root: &Path) -> bool {
    path == root || path.starts_with(root)
}

/// Read a legacy manifest, or `None` when it is unusable.
pub fn load_legacy_theme(manifest_path: &Path) -> Option<Theme> {
    let text = match std::fs::read_to_string(manifest_path) {
        Ok(text) => text,
        Err(error) => {
            log::warn!(
                "Ignoring theme manifest '{}' ({}): {}",
                manifest_path.display(),
                error.kind(),
                error
            );
            return None;
        }
    };
    let parsed = match json::parse_py(&text) {
        Ok(parsed) => parsed,
        Err(error) => {
            log::warn!(
                "Ignoring theme manifest '{}' (JsonParseError): {}",
                manifest_path.display(),
                error
            );
            return None;
        }
    };
    let Some(object) = parsed.as_object() else {
        log::warn!(
            "Ignoring theme manifest '{}' (TypeError): not a JSON object",
            manifest_path.display()
        );
        return None;
    };
    let mut name = String::new();
    let mut legacy = LegacyFields::default();
    let mut extend_is_null = false;
    for (key, value) in object {
        match key.as_str() {
            // A key shadowing a method would have raised in Python, which drops the theme.
            "validate" | "get_css" | "get_css_path" | "get_own_css" | "get_shadow_css" | "load"
            | "get" | "keys" | "update" | "copy" | "items" | "values" | "save" | "clear" => {
                log::warn!(
                    "Ignoring theme manifest '{}' (KeyError): invalid property \"{key}\"",
                    manifest_path.display()
                );
                return None;
            }
            "name" => name = crate::data::py_str(value),
            "css_file" => legacy.css_file = crate::data::py_str(value),
            "css_file_gtk_3.20+" => {
                legacy.css_file_gtk_320 = value.as_str().map(str::to_string);
            }
            "extend_theme" => {
                if value.is_null() {
                    extend_is_null = true;
                } else {
                    legacy.extend_theme = crate::data::py_str(value);
                }
            }
            "matched_text_hl_colors" => {
                if let Some(colors) = value.as_object() {
                    for (color_key, color) in colors {
                        legacy
                            .matched_text_hl_colors
                            .insert(color_key.clone(), crate::data::py_str(color));
                    }
                }
            }
            _ => {}
        }
    }
    let _ = extend_is_null;
    let base_path = manifest_path
        .parent()
        .map(|parent| parent.to_string_lossy().into_owned())
        .unwrap_or_default();
    Some(Theme {
        name,
        base_path,
        legacy: Some(legacy),
    })
}

/// Every CSS file a legacy manifest can describe.
fn legacy_css_paths(theme: &Theme) -> Vec<PathBuf> {
    let Some(fields) = &theme.legacy else {
        return Vec::new();
    };
    let mut paths = Vec::new();
    if !fields.css_file.is_empty() {
        paths.push(Path::new(&theme.base_path).join(&fields.css_file));
    }
    if let Some(gtk_css_file) = &fields.css_file_gtk_320 {
        if !gtk_css_file.is_empty() {
            paths.push(Path::new(&theme.base_path).join(gtk_css_file));
        }
    }
    paths
}

/// Recursively find files below `dir` whose name matches `file_name`, sorted so
/// the result is stable (Python's `glob` order is filesystem dependent).
fn find_named(dir: &Path, file_name: &str) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&current) else {
            continue;
        };
        let mut entries: Vec<_> = entries.filter_map(Result::ok).collect();
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.file_name().is_some_and(|name| name == file_name) {
                found.push(path);
            }
        }
    }
    found.sort();
    found
}

/// Direct `*.css` files in a directory, sorted by name.
fn direct_css_files(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.is_file() && path.extension().is_some_and(|extension| extension == "css")
        })
        .collect();
    files.sort();
    files
}

/// Theme name from a CSS file path (`Path.stem`).
fn file_stem(path: &Path) -> String {
    path.file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Every loadable theme, keyed by name.
pub fn get_themes() -> BTreeMap<String, Theme> {
    let user_themes = paths::paths().user_themes.clone();
    let installed_roots: Vec<PathBuf> = theme_installer::installed_ids()
        .into_iter()
        .map(|repo_id| theme_installer::installed_dir(&repo_id))
        .collect();

    let mut manifest_paths = find_named(&user_themes, "manifest.json");
    for root in &installed_roots {
        manifest_paths.extend(find_named(root, "manifest.json"));
    }
    let manifest_themes: Vec<Theme> = manifest_paths
        .iter()
        .filter_map(|path| load_legacy_theme(path))
        .collect();

    let mut manifest_css_paths: HashSet<PathBuf> = HashSet::new();
    for theme in &manifest_themes {
        manifest_css_paths.extend(legacy_css_paths(theme));
    }

    let mut manifest_dirs: HashSet<PathBuf> = HashSet::new();
    for theme in &manifest_themes {
        if theme.validate().is_ok() {
            manifest_dirs.insert(PathBuf::from(&theme.base_path));
        }
    }

    let system_themes: Vec<Theme> = direct_css_files(&paths::paths().system_themes)
        .iter()
        .map(|path| {
            Theme::new(
                file_stem(path),
                path.parent()
                    .map(|parent| parent.to_string_lossy().into_owned())
                    .unwrap_or_default(),
            )
        })
        .collect();

    let mut css_paths = direct_css_files(&user_themes);
    for root in &installed_roots {
        if !manifest_dirs.contains(root) {
            css_paths.extend(direct_css_files(root));
        }
    }
    let css_themes: Vec<Theme> = css_paths
        .iter()
        .filter(|path| !manifest_css_paths.contains(*path))
        .map(|path| {
            Theme::new(
                file_stem(path),
                path.parent()
                    .map(|parent| parent.to_string_lossy().into_owned())
                    .unwrap_or_default(),
            )
        })
        .collect();

    let mut themes: BTreeMap<String, Theme> = BTreeMap::new();
    for theme in system_themes
        .into_iter()
        .chain(manifest_themes)
        .chain(css_themes)
    {
        match theme.validate() {
            Ok(()) => {
                if themes.contains_key(&theme.name) {
                    log::warn!("Duplicate theme name '{}'", theme.name);
                } else {
                    themes.insert(theme.name.clone(), theme);
                }
            }
            Err(error) => log::warn!(
                "Ignoring invalid or broken theme '{}' in '{}' (ThemeError): {}",
                theme.name,
                theme.base_path,
                error
            ),
        }
    }
    themes
}

/// Shorten an install url to what identifies the repo.
fn display_source(url: &str) -> String {
    let Ok(parsed) = crate::install_source::parse_repo_url(url) else {
        // A manually placed theme directory has no state file, so there is no url to show
        return if url.is_empty() {
            "Unknown".to_string()
        } else {
            url.to_string()
        };
    };
    let source = parsed.browser_url.as_deref().unwrap_or(&parsed.remote_url);
    let (scheme, rest) = match source.find(':') {
        Some(index) => (&source[..index], &source[index + 1..]),
        None => ("", source),
    };
    let rest = rest.strip_prefix("//").unwrap_or(rest);
    let (netloc, path) = match rest.find('/') {
        Some(index) => (&rest[..index], &rest[index..]),
        None => (rest, ""),
    };
    if scheme == "file" {
        return percent_decode(path);
    }
    let mut path = path.trim_matches('/').to_string();
    if let Some(stripped) = path.strip_suffix(".git") {
        path = stripped.to_string();
    }
    if parsed.browser_url.is_some() {
        return path;
    }
    if path.is_empty() {
        netloc.to_string()
    } else {
        format!("{netloc}/{path}")
    }
}

fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[index + 1..index + 3]).unwrap_or("");
            if let Ok(byte) = u8::from_str_radix(hex, 16) {
                out.push(byte);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Where a theme came from: its repo path, otherwise "Built-in" or "User".
pub fn get_theme_source(theme: &Theme) -> String {
    let base_path = Path::new(&theme.base_path);
    for repo_id in theme_installer::installed_ids() {
        if within(base_path, &theme_installer::installed_dir(&repo_id)) {
            return display_source(&theme_installer::load_state(&repo_id).get_str_or("url", ""));
        }
    }
    if within(base_path, &paths::paths().system_themes) {
        return "Built-in".to_string();
    }
    "User".to_string()
}

/// The source label for a theme directory, used by tests and the preferences view.
pub fn get_source_for_dir(dir: &Path) -> String {
    for repo_id in theme_installer::installed_ids() {
        if within(dir, &theme_installer::installed_dir(&repo_id)) {
            return display_source(&theme_installer::load_state(&repo_id).get_str_or("url", ""));
        }
    }
    if within(dir, &paths::paths().system_themes) {
        return "Built-in".to_string();
    }
    "User".to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("ulauncher-rs-theme-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn absolutizes_relative_urls_like_the_python_regex() {
        assert_eq!(
            absolutize_urls(r#".a { background: url("bg.png"); }"#, "/themes/x"),
            r#".a { background: url("/themes/x/bg.png"); }"#
        );
        assert_eq!(
            absolutize_urls(r#".a { background: url("./bg.png"); }"#, "/themes/x"),
            r#".a { background: url("/themes/x/bg.png"); }"#
        );
        // Unlike a "normal" url rewriter, the Python regex prefixes remote and data urls too.
        assert_eq!(
            absolutize_urls(
                r#".a { background: url("https://e.com/bg.png"); }"#,
                "/themes/x"
            ),
            r#".a { background: url("/themes/x/https://e.com/bg.png"); }"#
        );
        // Only a quote right after `url(` matches; spaces or single quotes in other
        // positions do not.
        assert_eq!(
            absolutize_urls(r#".a { background: url( 'bg.png'); }"#, "/themes/x"),
            r#".a { background: url( 'bg.png'); }"#
        );
        assert_eq!(
            absolutize_urls(r#".a { background: url('/abs/bg.png'); }"#, "/themes/x"),
            r#".a { background: url('/abs/bg.png'); }"#
        );
        assert_eq!(
            absolutize_urls(r#".a { background: url('../bg.png'); }"#, "/themes/x"),
            r#".a { background: url('/themes/x/../bg.png'); }"#
        );
        // The regex is not anchored to a `url(` token, so it also rewrites this.
        assert_eq!(
            absolutize_urls(r#"[x="url('a.png')"]"#, "/themes/x"),
            r#"[x="url('/themes/x/a.png')"]"#
        );
    }

    #[test]
    fn shadow_css_clamps_negative_sizes() {
        let theme = Theme::new("light", "/themes");
        assert_eq!(
            theme.get_shadow_css(5),
            "\n.app { box-shadow: 0 0 5px rgba(0, 0, 0, 0.5); }"
        );
        assert_eq!(
            theme.get_shadow_css(-3),
            "\n.app { box-shadow: 0 0 0px rgba(0, 0, 0, 0.5); }"
        );
    }

    #[test]
    fn own_css_is_reset_plus_theme_plus_shadow() {
        let dir = temp_dir("own-css");
        std::fs::write(dir.join("dark.css"), ".a { color: red; }").unwrap();
        let theme = Theme::new("dark", dir.to_string_lossy());
        let css = theme.get_own_css(0).unwrap();
        assert!(css.starts_with(CSS_RESET));
        assert!(css.contains(".a { color: red; }"));
        assert!(css.ends_with(&theme.get_shadow_css(0)));
    }

    #[test]
    fn missing_css_file_is_an_error() {
        let dir = temp_dir("missing");
        let theme = Theme::new("dark", dir.to_string_lossy());
        assert!(theme.get_own_css(0).is_err());
        assert!(theme.validate().is_err());
    }

    #[test]
    fn legacy_manifest_round_trips() {
        let dir = temp_dir("manifest");
        std::fs::write(dir.join("dark.css"), "").unwrap();
        std::fs::write(
            dir.join("manifest.json"),
            r#"{"name":"dark","css_file":"dark.css","extend_theme":null}"#,
        )
        .unwrap();
        let theme = load_legacy_theme(&dir.join("manifest.json")).unwrap();
        assert_eq!(theme.name, "dark");
        let fields = theme.legacy.as_ref().unwrap();
        assert_eq!(fields.css_file, "dark.css");
        assert_eq!(fields.extend_theme, "");
        assert_eq!(theme.base_path, dir.to_string_lossy());
    }

    #[test]
    fn unusable_manifests_are_ignored() {
        let dir = temp_dir("bad-manifest");
        for content in [
            "{not json",
            "5",
            r#"{"name":"dark","validate":"shadows a method"}"#,
        ] {
            std::fs::write(dir.join("manifest.json"), content).unwrap();
            assert!(
                load_legacy_theme(&dir.join("manifest.json")).is_none(),
                "{content}"
            );
        }
        assert!(load_legacy_theme(&dir.join("missing.json")).is_none());
    }

    #[test]
    fn gtk_320_css_file_wins() {
        let dir = temp_dir("gtk320");
        std::fs::write(dir.join("a.css"), "").unwrap();
        std::fs::write(dir.join("b.css"), "").unwrap();
        std::fs::write(
            dir.join("manifest.json"),
            r#"{"name":"dark","css_file":"a.css","css_file_gtk_3.20+":"b.css"}"#,
        )
        .unwrap();
        let theme = load_legacy_theme(&dir.join("manifest.json")).unwrap();
        assert_eq!(theme.get_css_path(), dir.join("b.css"));
    }

    #[test]
    fn legacy_validation_requires_name_and_css_file() {
        let dir = temp_dir("validate");
        std::fs::write(dir.join("dark.css"), "").unwrap();
        let mut theme = Theme::new("", dir.to_string_lossy());
        theme.legacy = Some(LegacyFields {
            css_file: "dark.css".to_string(),
            ..LegacyFields::default()
        });
        assert!(theme.validate().is_err());
        theme.name = "dark".to_string();
        assert!(theme.validate().is_ok());
        theme.legacy.as_mut().unwrap().css_file = String::new();
        assert!(theme.validate().is_err());
    }

    #[test]
    fn extend_cycle_terminates() {
        let dir = temp_dir("cycle");
        for name in ["a", "b"] {
            std::fs::write(dir.join(format!("{name}.css")), format!(".{name} {{}}")).unwrap();
        }
        let a = Theme {
            name: "a".to_string(),
            base_path: dir.to_string_lossy().into_owned(),
            legacy: Some(LegacyFields {
                css_file: "a.css".to_string(),
                extend_theme: "b".to_string(),
                ..LegacyFields::default()
            }),
        };
        let b = Theme {
            name: "b".to_string(),
            base_path: dir.to_string_lossy().into_owned(),
            legacy: Some(LegacyFields {
                css_file: "b.css".to_string(),
                extend_theme: "b".to_string(),
                ..LegacyFields::default()
            }),
        };
        let css = chain_css(&a, &[a.clone(), b], 0).unwrap();
        assert!(css.contains(".a {}"));
        assert!(css.contains(".b {}"));
    }

    /// `Theme::get_css` reads the installed themes from disk; tests hand it a chain.
    fn chain_css(theme: &Theme, themes: &[Theme], shadow_size: i64) -> Result<String, ThemeError> {
        let mut chain = vec![theme.clone()];
        let mut current = theme.clone();
        while let Some(fields) = current.legacy.clone() {
            if fields.extend_theme.is_empty() {
                break;
            }
            let Some(parent) = themes
                .iter()
                .find(|theme| theme.name == fields.extend_theme)
                .cloned()
            else {
                break;
            };
            if chain.iter().any(|theme| theme.name == parent.name) {
                break;
            }
            chain.push(parent.clone());
            current = parent;
        }
        let mut chunks = Vec::new();
        for theme in chain.iter().rev() {
            chunks.push(theme.get_own_css(shadow_size)?);
        }
        Ok(chunks.join("\n\n"))
    }

    #[test]
    fn matching_highlight_colors_are_appended() {
        let dir = temp_dir("hl-colors");
        std::fs::write(dir.join("dark.css"), "").unwrap();
        let theme = Theme {
            name: "dark".to_string(),
            base_path: dir.to_string_lossy().into_owned(),
            legacy: Some(LegacyFields {
                css_file: "dark.css".to_string(),
                matched_text_hl_colors: [
                    ("when_not_selected".to_string(), "#abc".to_string()),
                    ("when_selected".to_string(), "#def".to_string()),
                ]
                .into_iter()
                .collect(),
                ..LegacyFields::default()
            }),
        };
        let css = theme.get_own_css(0).unwrap();
        assert!(css.contains(".item-highlight { color: #abc }"));
        assert!(css.contains(".selected.item-box .item-highlight { color: #def }"));
    }
}
