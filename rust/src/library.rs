//! Small helper for lazily loading a system shared library.
//!
//! Ulauncher's Python code reaches for `ctypes.CDLL` in two places: the decimal
//! module (backed by `libmpdec`) and `libX11`, plus `libm` for the calc mode's
//! math functions. Repeating the `libloading` boilerplate at every call site
//! would scatter `unsafe` blocks across the calc mode, so this keeps one
//! thread-safe cache per library name.
//!
//! The handle is never closed: these libraries stay loaded for the life of the
//! process in the Python implementation too.

use std::collections::HashMap;
use std::ffi::CString;
use std::sync::{Mutex, OnceLock};

use libloading::Library;

fn registry() -> &'static Mutex<HashMap<&'static str, Option<&'static Library>>> {
    static REGISTRY: OnceLock<Mutex<HashMap<&'static str, Option<&'static Library>>>> =
        OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Load `soname` once and return the process-wide handle, or `None` if it is
/// unavailable. The error is logged the first time so callers can decide what
/// a missing library means for them.
pub fn library(soname: &'static str) -> Option<&'static Library> {
    {
        let registry = registry().lock().unwrap();
        if let Some(cached) = registry.get(soname) {
            return *cached;
        }
    }
    let loaded = match unsafe { Library::new(soname) } {
        Ok(library) => Some(Box::leak(Box::new(library)) as &'static Library),
        Err(error) => {
            log::debug!("Could not load {soname}: {error}");
            None
        }
    };
    let mut registry = registry().lock().unwrap();
    *registry.entry(soname).or_insert(loaded)
}

/// Resolve a symbol from `soname`, returning `None` if either the library or the
/// symbol is missing. Callers must know the real signature; this only frees them
/// from re-deriving the pointer.
///
/// # Safety
///
/// The caller is responsible for the signature of `T` matching the symbol.
pub unsafe fn symbol<T: Copy>(soname: &'static str, name: &str) -> Option<T> {
    let library = library(soname)?;
    let name = CString::new(name).ok()?;
    let symbol = unsafe { library.get::<T>(name.as_bytes_with_nul()) };
    match symbol {
        Ok(symbol) => Some(*symbol),
        Err(error) => {
            log::debug!("Missing symbol in {soname}: {error}");
            None
        }
    }
}

/// `which(name)` — resolve an executable through `PATH`, matching `shutil.which`.
///
/// Ulauncher calls this to decide whether `git`, `systemctl`, or a terminal
/// emulator can be run. Empty path entries resolve to the current directory,
/// like the C library does.
pub fn which(name: &str) -> Option<std::path::PathBuf> {
    if name.is_empty() {
        return None;
    }
    let candidate = std::path::Path::new(name);
    if candidate.components().count() > 1 {
        return is_executable(candidate).then(|| candidate.to_path_buf());
    }
    let path = std::env::var_os("PATH")?;
    for directory in std::env::split_paths(&path) {
        let directory = if directory.as_os_str().is_empty() {
            std::path::PathBuf::from(".")
        } else {
            directory
        };
        let full = directory.join(name);
        if is_executable(&full) {
            return Some(full);
        }
    }
    None
}

fn is_executable(path: &std::path::Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    match std::fs::metadata(path) {
        Ok(metadata) => metadata.is_file() && metadata.permissions().mode() & 0o111 != 0,
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_libm_and_resolves_a_symbol() {
        let library = library("libm.so.6");
        assert!(library.is_some());
        let sin: Option<unsafe extern "C" fn(f64) -> f64> = unsafe { symbol("libm.so.6", "sin") };
        let sin = sin.expect("sin should exist in libm");
        let value = unsafe { sin(std::f64::consts::FRAC_PI_2) };
        assert!((value - 1.0).abs() < 1e-12);
    }

    #[test]
    fn missing_library_is_none() {
        assert!(library("libdefinitely-not-real-ulauncher.so").is_none());
    }

    #[test]
    fn which_finds_sh_and_rejects_missing() {
        assert!(which("sh").is_some());
        assert!(which("definitely-not-a-real-binary-xyz").is_none());
        assert!(which("").is_none());
    }

    #[test]
    fn which_accepts_absolute_paths() {
        assert!(which("/bin/sh").is_some());
        assert!(which("/etc/passwd").is_none());
    }
}
