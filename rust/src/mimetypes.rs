//! Port of the parts of CPython's `mimetypes` module that Ulauncher's file
//! browser uses, mirroring `/usr/lib/python3.14/mimetypes.py`.
//!
//! The default tables live in [`crate::mimetypes_data`], dumped from the Python
//! interpreter this port is verified against, so the icons derived from a file
//! name match the Python ones.
//!
//! Only `guess_type` is ported; `guess_extension` and the Windows registry
//! reader have no caller in Ulauncher.

use std::collections::HashMap;
use std::path::Path;
use std::sync::OnceLock;

use crate::mimetypes_data::{
    COMMON_TYPES_DEFAULT, ENCODINGS_MAP_DEFAULT, SUFFIX_MAP_DEFAULT, TYPES_MAP_DEFAULT,
};
use crate::posixpath;

/// `mimetypes.knownfiles`, in the order `init()` reads them.
pub const KNOWN_FILES: &[&str] = &[
    "/etc/mime.types",
    "/etc/httpd/mime.types",
    "/etc/httpd/conf/mime.types",
    "/etc/apache/mime.types",
    "/etc/apache2/mime.types",
    "/usr/local/etc/httpd/conf/mime.types",
    "/usr/local/lib/netscape/mime.types",
    "/usr/local/etc/httpd/conf/mime.types",
    "/usr/local/etc/mime.types",
];

/// `urllib.parse.scheme_chars`.
const SCHEME_CHARS: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789+-.";

/// `urllib.parse.uses_params`: the schemes whose last path segment may carry
/// `;params`.
const USES_PARAMS: &[&str] = &[
    "", "ftp", "hdl", "prospero", "http", "imap", "https", "shttp", "rtsp", "rtsps", "rtspu",
    "sip", "sips", "mms", "tel",
];

/// The `MimeTypes` datastore: extension to type mappings plus the suffix and
/// encoding tables.
#[derive(Clone, Debug, Default)]
pub struct MimeTypes {
    suffix_map: HashMap<String, String>,
    /// Case sensitive, unlike the type maps.
    encodings_map: HashMap<String, String>,
    /// `(non-strict, strict)`, mirroring `types_map[False]` and `types_map[True]`.
    types_map: (HashMap<String, String>, HashMap<String, String>),
}

impl MimeTypes {
    /// `MimeTypes()`: the built-in tables only, without reading any file.
    pub fn new() -> Self {
        let mut db = Self::default();
        for (ext, mime_type) in TYPES_MAP_DEFAULT {
            db.add_type(mime_type, ext, true);
        }
        for (ext, mime_type) in COMMON_TYPES_DEFAULT {
            db.add_type(mime_type, ext, false);
        }
        db.suffix_map = SUFFIX_MAP_DEFAULT
            .iter()
            .map(|(suffix, expanded)| (suffix.to_string(), expanded.to_string()))
            .collect();
        db.encodings_map = ENCODINGS_MAP_DEFAULT
            .iter()
            .map(|(ext, encoding)| (ext.to_string(), encoding.to_string()))
            .collect();
        db
    }

    /// `MimeTypes(filenames)`.
    pub fn with_files(filenames: &[&str]) -> Self {
        let mut db = Self::new();
        for filename in filenames {
            db.read(filename, true);
        }
        db
    }

    /// `add_type`: an extension already in the map is replaced.
    pub fn add_type(&mut self, mime_type: &str, ext: &str, strict: bool) {
        if mime_type.is_empty() {
            return;
        }
        let map = if strict {
            &mut self.types_map.1
        } else {
            &mut self.types_map.0
        };
        map.insert(ext.to_string(), mime_type.to_string());
    }

    /// `read`: parse one mime.types file, ignoring a missing or unreadable one.
    pub fn read(&mut self, filename: &str, strict: bool) {
        // Python decodes with `errors="surrogateescape"`; undecodable bytes in a
        // mime.types file are not something the type lookup can match anyway.
        let Ok(text) = std::fs::read_to_string(filename) else {
            return;
        };
        self.read_text(&text, strict);
    }

    /// `readfp`: one `type ext ext ...` mapping per line, `#` starts a comment.
    pub fn read_text(&mut self, text: &str, strict: bool) {
        for line in text.split('\n') {
            let mut words: Vec<&str> = line.split_whitespace().collect();
            if let Some(comment) = words.iter().position(|word| word.starts_with('#')) {
                words.truncate(comment);
            }
            let Some((mime_type, suffixes)) = words.split_first() else {
                continue;
            };
            for suffix in suffixes {
                self.add_type(mime_type, &format!(".{suffix}"), strict);
            }
        }
    }

    /// `guess_type(url, strict=True)`: the type and the encoding of a URL or path.
    pub fn guess_type(&self, url: &str, strict: bool) -> (Option<String>, Option<String>) {
        if let Some((scheme, path)) = split_scheme(url) {
            // A single character is not a scheme: `c:/foo` is a Windows-style path.
            if scheme.len() > 1 {
                if scheme == "data" {
                    return data_url_type(&path);
                }
                return self.guess_file_type(&path, strict);
            }
        }
        self.guess_file_type(url, strict)
    }

    /// `guess_file_type(path, strict=True)`.
    pub fn guess_file_type(&self, path: &str, strict: bool) -> (Option<String>, Option<String>) {
        // `os.path.splitdrive` is a no-op on POSIX.
        self.guess_type_of_path(path, strict)
    }

    fn guess_type_of_path(&self, path: &str, strict: bool) -> (Option<String>, Option<String>) {
        let (mut base, mut ext) = posixpath::splitext(path);
        // `.tgz` and friends expand to a longer suffix first.
        while let Some(expanded) = self.suffix_map.get(&ext.to_lowercase()) {
            let (new_base, new_ext) = posixpath::splitext(&format!("{base}{expanded}"));
            base = new_base;
            ext = new_ext;
        }

        let encoding = match self.encodings_map.get(&ext) {
            Some(encoding) => {
                let encoding = encoding.clone();
                // Only the extension of what is left matters; Python also keeps the
                // shortened base, but nothing reads it afterwards.
                ext = posixpath::splitext(&base).1;
                Some(encoding)
            }
            None => None,
        };

        let ext = ext.to_lowercase();
        if let Some(mime_type) = self.types_map.1.get(&ext) {
            return (Some(mime_type.clone()), encoding);
        }
        if strict {
            return (None, encoding);
        }
        match self.types_map.0.get(&ext) {
            Some(mime_type) => (Some(mime_type.clone()), encoding),
            None => (None, encoding),
        }
    }
}

/// The `urlsplit` prefix handling `guess_type` depends on: the lowercased scheme
/// and the path component, or `None` when the URL has no scheme.
///
/// Leading C0 controls and spaces are stripped and tabs/newlines are removed,
/// exactly like `urllib.parse.urlsplit`.
fn split_scheme(url: &str) -> Option<(String, String)> {
    let url: String = url
        .trim_start_matches(|ch: char| ch <= ' ')
        .chars()
        .filter(|ch| !matches!(ch, '\t' | '\r' | '\n'))
        .collect();
    let colon = url.find(':')?;
    if colon == 0 || !url.as_bytes()[0].is_ascii_alphabetic() {
        return None;
    }
    if !url.as_bytes()[..colon]
        .iter()
        .all(|byte| SCHEME_CHARS.contains(byte))
    {
        return None;
    }

    let scheme = url[..colon].to_lowercase();
    let mut rest = &url[colon + 1..];
    if rest.starts_with("//") {
        // `_splitnetloc`: the authority ends at the first `/`, `?` or `#`.
        let end = rest[2..]
            .find(|ch| matches!(ch, '/' | '?' | '#'))
            .map(|index| index + 2)
            .unwrap_or(rest.len());
        rest = &rest[end..];
    }
    if let Some(hash) = rest.find('#') {
        rest = &rest[..hash];
    }
    if let Some(question) = rest.find('?') {
        rest = &rest[..question];
    }
    // `urlparse` splits `;params` off the last path segment for these schemes.
    if USES_PARAMS.contains(&scheme.as_str()) && rest.contains(';') {
        let semicolon = match rest.rfind('/') {
            Some(slash) => rest[slash..].find(';').map(|index| index + slash),
            None => rest.find(';'),
        };
        if let Some(semicolon) = semicolon {
            rest = &rest[..semicolon];
        }
    }
    Some((scheme, rest.to_string()))
}

/// The `data:` URL branch of `guess_type`, which never reports an encoding.
fn data_url_type(url: &str) -> (Option<String>, Option<String>) {
    let Some(comma) = url.find(',') else {
        return (None, None);
    };
    let mime_type = match url[..comma].find(';') {
        Some(semi) => &url[..semi],
        None => &url[..comma],
    };
    if mime_type.contains('=') || !mime_type.contains('/') {
        return (Some("text/plain".to_string()), None);
    }
    (Some(mime_type.to_string()), None)
}

/// `mimetypes.init()`: the built-in tables plus every known file that exists.
fn database() -> &'static MimeTypes {
    static DATABASE: OnceLock<MimeTypes> = OnceLock::new();
    DATABASE.get_or_init(|| {
        let mut db = MimeTypes::new();
        for filename in KNOWN_FILES {
            if Path::new(filename).is_file() {
                db.read(filename, true);
            }
        }
        db
    })
}

/// `mimetypes.guess_type(url)`.
pub fn guess_type(url: &str) -> (Option<String>, Option<String>) {
    database().guess_type(url, true)
}

/// `mimetypes.guess_file_type(path)`.
pub fn guess_file_type(path: &str) -> (Option<String>, Option<String>) {
    database().guess_file_type(path, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_cover_the_builtin_tables() {
        let db = MimeTypes::new();
        assert_eq!(db.types_map.1.len(), TYPES_MAP_DEFAULT.len());
        assert_eq!(db.types_map.0.len(), COMMON_TYPES_DEFAULT.len());
        assert_eq!(
            db.guess_type("foo.txt", true).0.as_deref(),
            Some("text/plain")
        );
        assert_eq!(db.guess_type("foo", true), (None, None));
        assert_eq!(db.guess_type(".bashrc", true), (None, None));
        // Common but non-standard types need `strict=False`.
        assert_eq!(db.guess_type("foo.xul", true), (None, None));
        assert_eq!(
            db.guess_type("foo.xul", false).0.as_deref(),
            Some("text/xul")
        );
    }

    #[test]
    fn encodings_and_suffixes_are_applied_in_order() {
        let db = MimeTypes::new();
        assert_eq!(
            db.guess_type("foo.tar.gz", true),
            (
                Some("application/x-tar".to_string()),
                Some("gzip".to_string())
            )
        );
        // `.tgz` expands to `.tar.gz` before the encoding is looked at.
        assert_eq!(
            db.guess_type("foo.TGZ", true),
            (
                Some("application/x-tar".to_string()),
                Some("gzip".to_string())
            )
        );
        // The encoding map is case sensitive, so `.z` is not `.Z`.
        assert_eq!(
            db.guess_type("foo.Z", true),
            (None, Some("compress".to_string()))
        );
        assert_eq!(db.guess_type("foo.z", true), (None, None));
    }

    #[test]
    fn mime_types_files_override_the_defaults() {
        let mut db = MimeTypes::new();
        db.read_text(
            "# a comment\ntext/x-custom  custom CUSTOM\n\napplication/x-thing thing\n",
            true,
        );
        assert_eq!(
            db.guess_type("foo.custom", true).0.as_deref(),
            Some("text/x-custom")
        );
        // Later entries win, and comments cut the rest of the line.
        assert_eq!(
            db.guess_type("foo.CUSTOM", true).0.as_deref(),
            Some("text/x-custom")
        );
        assert_eq!(
            db.guess_type("foo.thing", true).0.as_deref(),
            Some("application/x-thing")
        );
        db.read_text("text/x-custom  custom\n", true);
        assert_eq!(
            db.guess_type("foo.custom", true).0.as_deref(),
            Some("text/x-custom")
        );
    }

    #[test]
    fn urls_with_a_scheme_use_their_path() {
        let db = MimeTypes::new();
        assert_eq!(
            db.guess_type("http://example.com/foo.txt", true)
                .0
                .as_deref(),
            Some("text/plain")
        );
        // Fragments and queries are not part of the path.
        assert_eq!(
            db.guess_type("http://example.com/foo.txt?x=1#y", true)
                .0
                .as_deref(),
            Some("text/plain")
        );
        // A single character is not a scheme.
        assert_eq!(
            db.guess_type("c:foo.txt", true).0.as_deref(),
            Some("text/plain")
        );
        // Data URLs carry their own type.
        assert_eq!(
            db.guess_type("data:image/png;base64,AAAA", true),
            (Some("image/png".to_string()), None)
        );
        assert_eq!(
            db.guess_type("data:,hello", true),
            (Some("text/plain".to_string()), None)
        );
        assert_eq!(db.guess_type("data:no-comma", true), (None, None));
    }
}
