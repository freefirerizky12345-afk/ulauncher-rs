//! Fold a user's home directory prefix into `~`, matching
//! `ulauncher/utils/fold_user_path.py`.

use std::path::Path;

use crate::paths::home;

pub fn fold_user_path(path: &str) -> String {
    let user_dir = home();
    let user_dir = user_dir.to_string_lossy();
    let user_dir = user_dir.trim_end_matches('/');
    if path.is_empty() || user_dir.is_empty() {
        return path.to_string();
    }
    if path == user_dir {
        return "~".to_string();
    }
    if let Some(rest) = path.strip_prefix(&format!("{user_dir}/")) {
        return format!("~/{rest}");
    }
    path.to_string()
}

pub fn expand_user(path: &str) -> String {
    if path == "~" {
        return home().to_string_lossy().into_owned();
    }
    if let Some(rest) = path.strip_prefix("~/") {
        return home().join(rest).to_string_lossy().into_owned();
    }
    path.to_string()
}

pub fn fold_path(path: &Path) -> String {
    fold_user_path(&path.to_string_lossy())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folds_home_prefix() {
        // `home()` is cached per process, so this uses the real home rather than
        // mutating `HOME` (which would race other test threads).
        let home = home().to_string_lossy().trim_end_matches('/').to_string();
        assert_eq!(
            fold_user_path(&format!("{home}/icons/custom.png")),
            "~/icons/custom.png"
        );
        assert_eq!(fold_user_path(&home), "~");
        assert_eq!(fold_user_path("/usr/bin/foo"), "/usr/bin/foo");
        assert_eq!(fold_user_path(""), "");
        assert_eq!(expand_user("~/x"), format!("{home}/x"));
        assert_eq!(expand_user("~"), home);
        assert_eq!(expand_user("/x"), "/x");
    }
}
