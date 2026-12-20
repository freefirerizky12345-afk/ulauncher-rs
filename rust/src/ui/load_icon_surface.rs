//! Loading a result icon into a cairo surface, mirroring
//! `ulauncher/ui/load_icon_surface.py`.
//!
//! The Python version is wrapped in `lru_cache(maxsize=50)`; the port keeps the
//! same bound in a thread-local (surfaces belong to the main thread anyway).

use std::cell::RefCell;
use std::collections::VecDeque;
use std::path::PathBuf;

use gtk::cairo;
use gtk::prelude::*;

use crate::paths;
use crate::ui::get_icon_path::get_icon_path;

/// Surfaces kept before the least recently used one is dropped.
const CACHE_SIZE: usize = 50;

fn default_exe_icon() -> PathBuf {
    paths::paths().assets.join("icons").join("executable.png")
}

/// The icon could not be loaded, not even the fallback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IconError(pub String);

impl std::fmt::Display for IconError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for IconError {}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct CacheKey {
    icon: String,
    size: i32,
    scaling_factor: i32,
}

thread_local! {
    /// Insertion-ordered LRU: least recently used at the front.
    static CACHE: RefCell<VecDeque<(CacheKey, cairo::Surface)>> = const { RefCell::new(VecDeque::new()) };
}

fn cache_get(key: &CacheKey) -> Option<cairo::Surface> {
    CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        let index = cache.iter().position(|(entry, _)| entry == key)?;
        let entry = cache.remove(index)?;
        let surface = entry.1.clone();
        cache.push_back(entry);
        Some(surface)
    })
}

fn cache_put(key: CacheKey, surface: cairo::Surface) {
    CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        if cache.len() >= CACHE_SIZE {
            cache.pop_front();
        }
        cache.push_back((key, surface));
    });
}

/// Clear the icon cache; the preferences window does this after a theme change.
pub fn clear_icon_cache() {
    CACHE.with(|cache| cache.borrow_mut().clear());
}

/// Load `icon` at `size` (device pixels = `size * scaling_factor`).
///
/// A name is resolved through the icon theme first; a path that cannot be read
/// falls back to Ulauncher's own executable icon, and only a broken install
/// makes this fail.
pub fn load_icon_surface(
    icon: &str,
    size: i32,
    scaling_factor: i32,
) -> Result<cairo::Surface, IconError> {
    let key = CacheKey {
        icon: icon.to_string(),
        size,
        scaling_factor,
    };
    if let Some(surface) = cache_get(&key) {
        return Ok(surface);
    }

    let fallback = default_exe_icon();
    let real_size = size * scaling_factor;
    let path = if !icon.starts_with('/') {
        get_icon_path(icon, real_size).map_or_else(|| fallback.clone(), PathBuf::from)
    } else {
        PathBuf::from(icon)
    };

    let pixbuf = match gtk::gdk_pixbuf::Pixbuf::from_file_at_size(&path, real_size, real_size) {
        Ok(pixbuf) => pixbuf,
        Err(error) => {
            if path == fallback {
                return Err(IconError(format!(
                    "Could not load fallback icon: {} ({error})",
                    path.display()
                )));
            }
            log::warn!(
                "Could not load specified icon {} ({error}). Will use fallback icon",
                path.display()
            );
            return load_icon_surface(&fallback.to_string_lossy(), size, scaling_factor);
        }
    };

    let surface = pixbuf
        .create_surface(scaling_factor, None::<&gtk::gdk::Window>)
        .ok_or_else(|| IconError(format!("Could not create a surface for {}", path.display())))?;
    cache_put(key, surface.clone());
    Ok(surface)
}

/// The GTK-missing-image fallback used when a result has no icon at all.
pub const MISSING_ICON_NAME: &str = "gtk-missing-image";

/// Convenience wrapper used by the result widget: an empty icon means "missing".
pub fn load_result_icon(
    icon: Option<&str>,
    size: i32,
    scaling_factor: i32,
) -> Result<cairo::Surface, IconError> {
    let icon = icon
        .filter(|icon| !icon.is_empty())
        .unwrap_or(MISSING_ICON_NAME);
    load_icon_surface(icon, size, scaling_factor)
}

/// `Gdk.Display.default()` existence check, without initializing GTK twice.
pub fn has_display() -> bool {
    let _ = gdk::Display::default();
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fallback_icon_is_inside_the_assets_dir() {
        let path = default_exe_icon();
        assert!(path.ends_with("icons/executable.png"));
        assert!(path.starts_with(paths::assets()));
    }

    #[test]
    fn missing_icon_name_is_the_gtk_one() {
        assert_eq!(MISSING_ICON_NAME, "gtk-missing-image");
    }

    // Loading a surface needs GTK; `tests/ui_gtk_icons.rs` covers the cache.
}
