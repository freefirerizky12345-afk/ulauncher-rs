//! Extension discovery, mirroring `ulauncher/modes/extensions/extension_finder.py`.

use std::path::{Path, PathBuf};

use crate::paths;

/// `is_extension(ext_path)`: a directory holding both `manifest.json` and `main.py`.
pub fn is_extension(ext_path: impl AsRef<Path>) -> bool {
    let ext_path = ext_path.as_ref();
    ext_path.join("manifest.json").is_file() && ext_path.join("main.py").is_file()
}

/// `is_manageable(ext_path, user_ext_path=paths.USER_EXTENSIONS)`: whether the
/// directory belongs to the user, so it can be updated or removed.
pub fn is_manageable(ext_path: impl AsRef<Path>) -> bool {
    is_manageable_in(ext_path, &paths::paths().user_extensions)
}

pub fn is_manageable_in(ext_path: impl AsRef<Path>, user_ext_path: &Path) -> bool {
    // `os.path.realpath` then compare the parent, so a symlink into the user
    // directory is manageable and one pointing elsewhere is not.
    let real = realpath(ext_path.as_ref());
    real.parent() == Some(user_ext_path) && is_extension(&real)
}

/// `os.path.realpath`: resolve every symlink and drop `..` segments.
pub fn realpath(path: &Path) -> PathBuf {
    match std::fs::canonicalize(path) {
        Ok(resolved) => resolved,
        Err(_) => {
            // `realpath` is happy with paths that do not exist: it normalizes
            // what it can and leaves the rest as is.
            let base = if path.is_absolute() {
                PathBuf::new()
            } else {
                std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"))
            };
            normalize(&base.join(path))
        }
    }
}

fn normalize(path: &Path) -> PathBuf {
    let mut result = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::ParentDir => {
                result.pop();
            }
            std::path::Component::CurDir => {}
            other => result.push(other.as_os_str()),
        }
    }
    result
}

/// `locate_iter(ext_id)`: every existing directory for `ext_id`, in search order.
pub fn locate_iter(ext_id: &str) -> Vec<PathBuf> {
    locate_iter_in(ext_id, &paths::paths().all_extensions_dirs)
}

pub fn locate_iter_in(ext_id: &str, ext_dirs: &[PathBuf]) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for exts_dir in ext_dirs {
        let ext_path = exts_dir.join(ext_id);
        if is_extension(&ext_path) {
            found.push(realpath(&ext_path));
        }
    }
    found
}

/// `locate(ext_id)`: the first directory `locate_iter` finds.
pub fn locate(ext_id: &str) -> Option<PathBuf> {
    locate_iter(ext_id).into_iter().next()
}

/// `iterate(ext_dirs, duplicates=False)`: `(ext_id, path)` pairs in search
/// order. Without `duplicates`, only the first copy of an id is returned.
pub fn iterate(ext_dirs: &[PathBuf], duplicates: bool) -> Vec<(String, PathBuf)> {
    let mut found = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for dir in ext_dirs {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        let mut names: Vec<String> = entries
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        // `os.scandir` follows readdir order, which is arbitrary; sort so the
        // result is stable across runs.
        names.sort();
        for ext_id in names {
            let ext_path = dir.join(&ext_id);
            if is_extension(&ext_path) && (duplicates || !seen.contains(&ext_id)) {
                seen.insert(ext_id.clone());
                found.push((ext_id, realpath(&ext_path)));
            }
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("ulauncher-rs-finder-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn make_extension(dir: &Path, ext_id: &str) -> PathBuf {
        let path = dir.join(ext_id);
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(path.join("manifest.json"), "{}").unwrap();
        std::fs::write(path.join("main.py"), "").unwrap();
        path
    }

    #[test]
    fn recognizes_extension_directories() {
        let root = temp_dir("recognize");
        let ext = make_extension(&root, "com.example.timer");
        assert!(is_extension(&ext));
        assert!(!is_extension(root.join("missing")));

        // Both files are required.
        std::fs::remove_file(ext.join("main.py")).unwrap();
        assert!(!is_extension(&ext));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn only_user_directories_are_manageable() {
        let root = temp_dir("manageable");
        let user_dir = root.join("user");
        let system_dir = root.join("system");
        std::fs::create_dir_all(&user_dir).unwrap();
        std::fs::create_dir_all(&system_dir).unwrap();
        let user_ext = make_extension(&user_dir, "ext");
        let system_ext = make_extension(&system_dir, "ext");

        assert!(is_manageable_in(&user_ext, &user_dir));
        assert!(!is_manageable_in(&system_ext, &user_dir));
        // A nested directory is not directly inside the user directory either.
        let nested = user_dir.join("nested");
        std::fs::create_dir_all(&nested).unwrap();
        assert!(!is_manageable_in(&nested, &user_dir));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn locate_follows_the_search_order() {
        let root = temp_dir("locate");
        let first = root.join("first");
        let second = root.join("second");
        std::fs::create_dir_all(&first).unwrap();
        std::fs::create_dir_all(&second).unwrap();
        make_extension(&second, "ext");

        let dirs = vec![first.clone(), second.clone()];
        assert_eq!(
            locate_iter_in("ext", &dirs),
            vec![realpath(&second.join("ext"))]
        );
        // A copy in the first directory wins.
        make_extension(&first, "ext");
        assert_eq!(
            locate_iter_in("ext", &dirs),
            vec![realpath(&first.join("ext")), realpath(&second.join("ext"))]
        );
        assert_eq!(locate_iter_in("missing", &dirs), Vec::<PathBuf>::new());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn iterate_reports_each_id_once_unless_asked() {
        let root = temp_dir("iterate");
        let first = root.join("first");
        let second = root.join("second");
        std::fs::create_dir_all(&first).unwrap();
        std::fs::create_dir_all(&second).unwrap();
        make_extension(&first, "alpha");
        make_extension(&first, "bravo");
        make_extension(&second, "alpha");
        make_extension(&second, "charlie");
        // A directory without the two files is not an extension.
        std::fs::create_dir_all(first.join("not-an-extension")).unwrap();

        let dirs = vec![first.clone(), second.clone()];
        let ids: Vec<String> = iterate(&dirs, false)
            .into_iter()
            .map(|(ext_id, _)| ext_id)
            .collect();
        assert_eq!(ids, vec!["alpha", "bravo", "charlie"]);

        let ids: Vec<String> = iterate(&dirs, true)
            .into_iter()
            .map(|(ext_id, _)| ext_id)
            .collect();
        assert_eq!(ids, vec!["alpha", "bravo", "alpha", "charlie"]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn realpath_keeps_missing_paths_normalized() {
        let root = temp_dir("realpath");
        let target = root.join("real");
        std::fs::create_dir_all(&target).unwrap();
        let link = root.join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert_eq!(realpath(&link), realpath(&target));
        // A missing path is normalized lexically instead of failing.
        assert_eq!(realpath(&root.join("missing/../other")), root.join("other"));
        let _ = std::fs::remove_dir_all(&root);
    }
}
