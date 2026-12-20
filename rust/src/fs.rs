//! Filesystem helpers mirroring `ulauncher/utils/fs.py`.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Remove a directory tree, ignoring errors.
pub fn rmtree_ignore_errors(path: impl AsRef<Path>) {
    let _ = fs::remove_dir_all(path.as_ref());
}

/// Move a directory, falling back to copy-and-delete across filesystems.
///
/// `std::fs::rename` fails with `EXDEV` when the source and destination are on
/// different mounts (e.g. a tarball extracted under `/tmp` being installed into
/// `~/.local/share`). Python's `shutil.move` transparently copies in that case.
pub fn move_dir(src: impl AsRef<Path>, dst: impl AsRef<Path>) -> io::Result<()> {
    move_dir_with(src.as_ref(), dst.as_ref(), |src, dst| fs::rename(src, dst))
}

fn move_dir_with(
    src: &Path,
    dst: &Path,
    rename: fn(&Path, &Path) -> io::Result<()>,
) -> io::Result<()> {
    match rename(src, dst) {
        Ok(()) => Ok(()),
        Err(error) if error.raw_os_error() == Some(libc::EXDEV) => {
            if let Err(error) = copy_tree(src, dst) {
                let _ = fs::remove_dir_all(dst);
                return Err(error);
            }
            fs::remove_dir_all(src)
        }
        Err(error) => Err(error),
    }
}

fn copy_tree(src: &Path, dst: &Path) -> io::Result<()> {
    let metadata = fs::symlink_metadata(src)?;
    let file_type = metadata.file_type();
    if file_type.is_symlink() {
        let target = fs::read_link(src)?;
        std::os::unix::fs::symlink(target, dst)?;
        return Ok(());
    }
    if file_type.is_dir() {
        fs::create_dir(dst)?;
        for entry in fs::read_dir(src)? {
            let entry = entry?;
            copy_tree(&entry.path(), &dst.join(entry.file_name()))?;
        }
        // Apply directory permissions last so a read-only source dir doesn't
        // block creating its children.
        fs::set_permissions(dst, metadata.permissions())?;
        return Ok(());
    }
    if file_type.is_file() {
        fs::copy(src, dst)?;
        return Ok(());
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidData,
        format!("cannot copy unsupported file type: {}", src.display()),
    ))
}

/// Replace `target` with `new_dir`, rolling back to the original on failure.
/// Returns whether the swap succeeded.
pub fn swap_dir(new_dir: impl AsRef<Path>, target: impl AsRef<Path>) -> bool {
    let new_dir = new_dir.as_ref();
    let target = target.as_ref();
    let previous = PathBuf::from(format!("{}.bak", new_dir.display()));
    // A stale .bak would be an existing dir, so rename() nests target inside it
    // instead of replacing it.
    rmtree_ignore_errors(&previous);
    let mut backed_up = false;
    if target.exists() {
        if move_dir(target, &previous).is_err() {
            log::error!(
                "Could not back up the current version of {}; keeping it in place",
                target.display()
            );
            rmtree_ignore_errors(new_dir);
            return false;
        }
        backed_up = true;
    }
    if let Err(error) = move_dir(new_dir, target) {
        log::error!(
            "Could not swap extension into {}; keeping the previous version: {}",
            target.display(),
            error
        );
        // A cross-device move can fail after partially creating target; clear it
        // before restoring.
        rmtree_ignore_errors(target);
        if backed_up && move_dir(&previous, target).is_err() {
            log::error!(
                "Could not restore the previous version of {}; it remains at {}",
                target.display(),
                previous.display()
            );
        }
        rmtree_ignore_errors(new_dir);
        return false;
    }
    rmtree_ignore_errors(&previous);
    true
}

/// Fixed per-install staging dir with a shared prepare/use/discard lifecycle.
pub struct StagingDir {
    pub path: PathBuf,
    committed: bool,
}

impl StagingDir {
    pub fn new(root: impl AsRef<Path>, name: &str) -> Self {
        Self {
            path: root.as_ref().join(name),
            committed: false,
        }
    }

    /// Clear any leftover from a prior failed install and recreate the dir.
    pub fn prepare(&mut self) -> std::io::Result<PathBuf> {
        rmtree_ignore_errors(&self.path);
        fs::create_dir_all(&self.path)?;
        Ok(self.path.clone())
    }

    /// Mark the staging as consumed so `discard()` becomes a no-op.
    pub fn commit(&mut self) {
        self.committed = true;
    }

    /// Remove the staging dir unless it was committed. Never fails.
    pub fn discard(&self) {
        if !self.committed {
            rmtree_ignore_errors(&self.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn temp_dir(name: &str) -> PathBuf {
        let id = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "ulauncher-rs-fs-{}-{}-{name}",
            std::process::id(),
            id
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn swap_dir_replaces_target() {
        let root = temp_dir("swap");
        let new_dir = root.join("new");
        let target = root.join("target");
        fs::create_dir_all(&new_dir).unwrap();
        fs::create_dir_all(&target).unwrap();
        fs::write(new_dir.join("marker"), "new").unwrap();
        fs::write(target.join("marker"), "old").unwrap();

        assert!(swap_dir(&new_dir, &target));
        assert_eq!(fs::read_to_string(target.join("marker")).unwrap(), "new");
        assert!(!new_dir.exists());
        assert!(!PathBuf::from(format!("{}.bak", new_dir.display())).exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn staging_dir_commit_prevents_discard() {
        let root = temp_dir("staging");
        let mut staging = StagingDir::new(&root, "theme");
        let path = staging.prepare().unwrap();
        assert!(path.is_dir());
        staging.commit();
        staging.discard();
        assert!(path.is_dir());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn staging_dir_discard_removes_uncommitted() {
        let root = temp_dir("staging-discard");
        let mut staging = StagingDir::new(&root, "theme");
        let path = staging.prepare().unwrap();
        staging.discard();
        assert!(!path.exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn move_dir_moves_within_filesystem() {
        let root = temp_dir("move");
        let src = root.join("src");
        let dst = root.join("dst");
        fs::create_dir_all(src.join("nested")).unwrap();
        fs::write(src.join("nested").join("file"), "data").unwrap();

        move_dir(&src, &dst).unwrap();
        assert!(!src.exists());
        assert_eq!(fs::read(dst.join("nested").join("file")).unwrap(), b"data");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn move_dir_copies_across_devices() {
        let root = temp_dir("move-exdev");
        let src = root.join("src");
        let dst = root.join("dst");
        fs::create_dir_all(src.join("dir")).unwrap();
        fs::write(src.join("top"), "one").unwrap();
        fs::write(src.join("dir").join("nested"), "two").unwrap();
        std::os::unix::fs::symlink("top", src.join("link")).unwrap();

        move_dir_with(&src, &dst, |_src, _dst| {
            Err(io::Error::from_raw_os_error(libc::EXDEV))
        })
        .unwrap();
        assert!(!src.exists());
        assert_eq!(fs::read(dst.join("top")).unwrap(), b"one");
        assert_eq!(fs::read(dst.join("dir").join("nested")).unwrap(), b"two");
        assert_eq!(
            fs::read_link(dst.join("link")).unwrap(),
            PathBuf::from("top")
        );
        let _ = fs::remove_dir_all(&root);
    }
}
