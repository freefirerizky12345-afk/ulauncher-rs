//! The `posixpath` functions Ulauncher's file browser relies on, ported from
//! CPython's `posixpath` and `pathlib.PurePosixPath`.
//!
//! `std::path` normalizes differently (it keeps a leading `.` and has no notion
//! of `~user` or `$VAR`), so the path shapes Python produces — which end up in
//! result names, icons and the query string — are reproduced here.

use std::ffi::{CStr, CString};
use std::os::raw::c_char;

/// `os.path.basename`: everything after the last separator.
pub fn basename(path: &str) -> String {
    match path.rfind('/') {
        Some(index) => path[index + 1..].to_string(),
        None => path.to_string(),
    }
}

/// `os.path.dirname`.
pub fn dirname(path: &str) -> String {
    let head = match path.rfind('/') {
        Some(index) => &path[..index + 1],
        None => "",
    };
    if head.is_empty() || head.chars().all(|ch| ch == '/') {
        return head.to_string();
    }
    head.trim_end_matches('/').to_string()
}

/// `os.path.join(a, b)` for two components.
pub fn join(base: &str, tail: &str) -> String {
    if tail.starts_with('/') {
        return tail.to_string();
    }
    if base.is_empty() || base.ends_with('/') {
        return format!("{base}{tail}");
    }
    format!("{base}/{tail}")
}

/// `os.path.splitext`: the extension, including the leading dot.
///
/// A run of dots that makes up the whole file name (`.bashrc`, `..`) is not an
/// extension, and directories are never split.
pub fn splitext(path: &str) -> (String, String) {
    let separator = path.rfind('/').map(|index| index as isize).unwrap_or(-1);
    let dot = match path.rfind('.') {
        Some(index) => index as isize,
        None => return (path.to_string(), String::new()),
    };
    if dot <= separator {
        return (path.to_string(), String::new());
    }
    // Skip the leading dots of the file name; if nothing else precedes the last
    // dot, the whole name is the "extension" of a dotfile.
    let mut index = (separator + 1) as usize;
    let dot = dot as usize;
    while index < dot {
        if path.as_bytes()[index] != b'.' {
            return (path[..dot].to_string(), path[dot..].to_string());
        }
        index += 1;
    }
    (path.to_string(), String::new())
}

/// Home directory of a passwd entry, or `None` when it does not exist.
fn passwd_dir(entry: &libc::passwd) -> Option<String> {
    if entry.pw_dir.is_null() {
        return None;
    }
    Some(
        unsafe { CStr::from_ptr(entry.pw_dir) }
            .to_string_lossy()
            .into_owned(),
    )
}

/// `pwd.getpwuid(os.getuid()).pw_dir`.
fn home_from_passwd_by_uid() -> Option<String> {
    // `getpwnam`/`getpwuid` are not thread safe; the `_r` variants need a buffer
    // that grows with the entry, and 16 KiB covers the largest `pw_gecos` fields.
    let mut buffer = vec![0 as c_char; 16 * 1024];
    let mut entry: libc::passwd = unsafe { std::mem::zeroed() };
    let mut result: *mut libc::passwd = std::ptr::null_mut();
    let status = unsafe {
        libc::getpwuid_r(
            libc::getuid(),
            &mut entry,
            buffer.as_mut_ptr(),
            buffer.len(),
            &mut result,
        )
    };
    if status != 0 || result.is_null() {
        return None;
    }
    passwd_dir(&entry)
}

/// `pwd.getpwnam(name).pw_dir`.
fn home_from_passwd_by_name(name: &str) -> Option<String> {
    let name = CString::new(name).ok()?;
    let mut buffer = vec![0 as c_char; 16 * 1024];
    let mut entry: libc::passwd = unsafe { std::mem::zeroed() };
    let mut result: *mut libc::passwd = std::ptr::null_mut();
    let status = unsafe {
        libc::getpwnam_r(
            name.as_ptr(),
            &mut entry,
            buffer.as_mut_ptr(),
            buffer.len(),
            &mut result,
        )
    };
    if status != 0 || result.is_null() {
        return None;
    }
    passwd_dir(&entry)
}

/// `os.path.expanduser`: `~` and `~user`, leaving the path alone when the home
/// directory cannot be resolved.
pub fn expand_user(path: &str) -> String {
    if !path.starts_with('~') {
        return path.to_string();
    }
    let index = path[1..]
        .find('/')
        .map(|index| index + 1)
        .unwrap_or(path.len());
    let home = if index == 1 {
        match std::env::var_os("HOME") {
            // `os.environ['HOME']` is present, even when it is empty.
            Some(home) => home.to_string_lossy().into_owned(),
            None => match home_from_passwd_by_uid() {
                Some(home) => home,
                None => return path.to_string(),
            },
        }
    } else {
        match home_from_passwd_by_name(&path[1..index]) {
            Some(home) => home,
            None => return path.to_string(),
        }
    };
    let home = home.trim_end_matches('/');
    let expanded = format!("{home}{}", &path[index..]);
    if expanded.is_empty() {
        "/".to_string()
    } else {
        expanded
    }
}

/// `os.path.expandvars`: `$name` and `${name}`, leaving unknown variables alone.
///
/// The pattern is `\$(\w+|\{[^}]*\}?)` with `re.ASCII`, so `\w` is ASCII-only and
/// an unterminated `${name` is left as is.
pub fn expand_vars(path: &str) -> String {
    if !path.contains('$') {
        return path.to_string();
    }
    let mut expanded = String::with_capacity(path.len());
    let mut rest = path;
    while let Some(dollar) = rest.find('$') {
        expanded.push_str(&rest[..dollar]);
        let after = &rest[dollar + 1..];

        // `\w+` wins over the braced form, so `$FOO` never looks at `{`.
        let word_len = after
            .bytes()
            .take_while(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
            .count();
        if word_len > 0 {
            let name = &after[..word_len];
            match std::env::var(name) {
                Ok(value) => expanded.push_str(&value),
                Err(_) => {
                    expanded.push('$');
                    expanded.push_str(name);
                }
            }
            rest = &after[word_len..];
            continue;
        }

        // `\{[^}]*\}?`: everything up to the first `}`, which is consumed when present.
        if after.starts_with('{') {
            let inner = &after[1..];
            let group_len = match inner.find('}') {
                Some(brace) => 1 + brace + 1,
                None => 1 + inner.len(),
            };
            let group = &after[..group_len];
            let name = if group.ends_with('}') {
                Some(&group[1..group.len() - 1])
            } else {
                // Unterminated `${name` matches but is never substituted.
                None
            };
            match name.and_then(|name| std::env::var(name).ok()) {
                Some(value) => expanded.push_str(&value),
                None => {
                    expanded.push('$');
                    expanded.push_str(group);
                }
            }
            rest = &after[group_len..];
            continue;
        }

        expanded.push('$');
        rest = after;
    }
    expanded.push_str(rest);
    expanded
}

/// A parsed `pathlib.PurePosixPath`: the root (`/` or the POSIX `//`) plus the
/// non-empty, non-`.` components.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PurePath {
    pub root: Option<String>,
    pub parts: Vec<String>,
}

impl PurePath {
    /// `PurePosixPath(text)`.
    pub fn parse(text: &str) -> Self {
        let (root, rest) = if !text.starts_with('/') {
            (None, text)
        } else if text[1..].starts_with('/') && !text[2..].starts_with('/') {
            (Some("//".to_string()), &text[2..])
        } else {
            (Some("/".to_string()), &text[1..])
        };
        let parts = rest
            .split('/')
            .filter(|part| !part.is_empty() && *part != ".")
            .map(str::to_string)
            .collect();
        Self { root, parts }
    }

    /// `str(path)`; an empty path renders as `.`.
    pub fn to_string(&self) -> String {
        let joined = self.parts.join("/");
        match &self.root {
            Some(root) => format!("{root}{joined}"),
            None if joined.is_empty() => ".".to_string(),
            None => joined,
        }
    }

    /// `len(path.parts)`: the root counts as one component.
    pub fn parts_len(&self) -> usize {
        self.parts.len() + usize::from(self.root.is_some())
    }

    /// `path.parent`; the root and `.` are their own parent.
    pub fn parent(&self) -> Self {
        if self.parts.is_empty() {
            return self.clone();
        }
        Self {
            root: self.root.clone(),
            parts: self.parts[..self.parts.len() - 1].to_vec(),
        }
    }

    /// `(path, *path.parents)`, nearest first.
    pub fn self_and_parents(&self) -> Vec<Self> {
        let mut paths = vec![self.clone()];
        let mut current = self.clone();
        while !current.parts.is_empty() {
            current = current.parent();
            paths.push(current.clone());
        }
        paths
    }

    /// `"/".join(path.parts[len(closest.parts):])`, the part of this path that
    /// is not covered by `closest`.
    pub fn remainder_after(&self, closest: &PurePath) -> String {
        let skip = closest.parts.len();
        self.parts[skip.min(self.parts.len())..].join("/")
    }

    pub fn exists(&self) -> bool {
        std::path::Path::new(&self.to_string()).exists()
    }

    pub fn is_dir(&self) -> bool {
        std::path::Path::new(&self.to_string()).is_dir()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn basename_and_dirname_match_python() {
        assert_eq!(basename("/usr/bin/foo"), "foo");
        assert_eq!(basename("foo"), "foo");
        assert_eq!(basename("/usr/bin/"), "");
        assert_eq!(basename(""), "");
        assert_eq!(dirname("/usr/bin/foo"), "/usr/bin");
        assert_eq!(dirname("/usr/bin/"), "/usr/bin");
        assert_eq!(dirname("/usr"), "/");
        assert_eq!(dirname("//usr"), "//");
        assert_eq!(dirname("foo"), "");
        assert_eq!(dirname("foo/bar"), "foo");
    }

    #[test]
    fn join_matches_python() {
        assert_eq!(join("/usr/bin", "foo"), "/usr/bin/foo");
        assert_eq!(join("/usr/bin/", "foo"), "/usr/bin/foo");
        assert_eq!(join("/", "foo"), "/foo");
        assert_eq!(join(".", "foo"), "./foo");
        assert_eq!(join("", "foo"), "foo");
        assert_eq!(join("/usr/bin", ""), "/usr/bin/");
        assert_eq!(join("/", ""), "/");
        // An absolute tail replaces the base.
        assert_eq!(join("/usr/bin", "/etc/foo"), "/etc/foo");
    }

    #[test]
    fn splitext_matches_python() {
        let cases = [
            ("foo.txt", ("foo", ".txt")),
            ("foo", ("foo", "")),
            (".bashrc", (".bashrc", "")),
            ("..", ("..", "")),
            ("foo..txt", ("foo.", ".txt")),
            ("foo.tar.gz", ("foo.tar", ".gz")),
            ("dir.d/foo", ("dir.d/foo", "")),
            ("/a.b/c", ("/a.b/c", "")),
            ("/a.b/c.d", ("/a.b/c", ".d")),
            ("", ("", "")),
        ];
        for (input, expected) in cases {
            let (base, ext) = splitext(input);
            assert_eq!((base.as_str(), ext.as_str()), expected, "{input:?}");
        }
    }

    #[test]
    fn expand_vars_matches_python() {
        // The test process must not mutate the environment, so only variables
        // that are always set are used.
        let home = std::env::var("HOME").unwrap();
        assert_eq!(expand_vars("$HOME/x"), format!("{home}/x"));
        assert_eq!(expand_vars("${HOME}/x"), format!("{home}/x"));
        assert_eq!(expand_vars("a$NOT_SET_ANYWHERE_b"), "a$NOT_SET_ANYWHERE_b");
        assert_eq!(expand_vars("${NOT_SET_ANYWHERE}"), "${NOT_SET_ANYWHERE}");
        // Unterminated braces are left alone, `$` alone is literal.
        assert_eq!(expand_vars("${HOME"), "${HOME");
        assert_eq!(expand_vars("100$"), "100$");
        assert_eq!(expand_vars("$ HOME"), "$ HOME");
        assert_eq!(expand_vars("no variables"), "no variables");
        assert_eq!(expand_vars("$HOME$HOME"), format!("{home}{home}"));
    }

    #[test]
    fn expand_user_matches_python() {
        let home = std::env::var("HOME").unwrap();
        let home = home.trim_end_matches('/');
        assert_eq!(expand_user("~/x"), format!("{home}/x"));
        assert_eq!(expand_user("~"), home.to_string());
        assert_eq!(expand_user("/usr/bin"), "/usr/bin");
        assert_eq!(expand_user("~nosuchuser/x"), "~nosuchuser/x");
        // `~` only expands at the start.
        assert_eq!(expand_user("/a/~/b"), "/a/~/b");
    }

    #[test]
    fn pure_path_parses_like_python() {
        let path = PurePath::parse("/usr//bin/./foo/");
        assert_eq!(path.root.as_deref(), Some("/"));
        assert_eq!(path.parts, vec!["usr", "bin", "foo"]);
        assert_eq!(path.to_string(), "/usr/bin/foo");
        assert_eq!(path.parts_len(), 4);

        // POSIX keeps exactly two leading slashes as a distinct root.
        assert_eq!(PurePath::parse("//usr").to_string(), "//usr");
        assert_eq!(PurePath::parse("///usr").to_string(), "/usr");

        assert_eq!(PurePath::parse("").to_string(), ".");
        assert_eq!(PurePath::parse(".").to_string(), ".");
        assert_eq!(PurePath::parse("./a/b").to_string(), "a/b");
        assert_eq!(PurePath::parse("/").to_string(), "/");
        assert_eq!(PurePath::parse("/").parts_len(), 1);
        assert_eq!(PurePath::parse("a/../b").parts, vec!["a", "..", "b"]);
    }

    #[test]
    fn pure_path_parents_and_remainder() {
        let path = PurePath::parse("/usr/bin/foo");
        let parents: Vec<String> = path
            .self_and_parents()
            .iter()
            .map(PurePath::to_string)
            .collect();
        assert_eq!(parents, vec!["/usr/bin/foo", "/usr/bin", "/usr", "/"]);

        let relative = PurePath::parse("a/b");
        let parents: Vec<String> = relative
            .self_and_parents()
            .iter()
            .map(PurePath::to_string)
            .collect();
        assert_eq!(parents, vec!["a/b", "a", "."]);

        // The root and `.` are their own parent.
        assert_eq!(PurePath::parse("/").parent().to_string(), "/");
        assert_eq!(PurePath::parse(".").parent().to_string(), ".");

        assert_eq!(path.remainder_after(&PurePath::parse("/usr")), "bin/foo");
        assert_eq!(path.remainder_after(&path), "");
        assert_eq!(path.remainder_after(&PurePath::parse("/")), "usr/bin/foo");
    }
}
