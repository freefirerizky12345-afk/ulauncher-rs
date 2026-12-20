//! Session environment detection, mirroring `ulauncher/utils/environment.py`.

use std::env;
use std::sync::OnceLock;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Environment {
    pub xdg_session_type: String,
    pub desktop_name: String,
    pub distro: String,
    pub desktop_id: Option<String>,
    pub is_x11: bool,
}

fn detect_distro() -> String {
    let Ok(content) = std::fs::read_to_string("/etc/os-release") else {
        return "Unknown Distro".to_string();
    };
    for line in content.lines() {
        if let Some((key, value)) = line.split_once('=') {
            if key.trim() == "PRETTY_NAME" {
                return value.trim().trim_matches('"').to_string();
            }
        }
    }
    "Unknown Distro".to_string()
}

fn compute_environment() -> Environment {
    let xdg_session_type = env::var("XDG_SESSION_TYPE")
        .unwrap_or_default()
        .to_uppercase();
    let desktop_name = {
        let value = env::var("XDG_CURRENT_DESKTOP")
            .unwrap_or_default()
            .to_uppercase();
        if value.is_empty() {
            "Unknown Desktop".to_string()
        } else {
            value
        }
    };
    let desktop_id = if desktop_name.contains("XFCE") {
        Some("XFCE".to_string())
    } else if desktop_name.contains("GNOME") || desktop_name.contains("PANTHEON") {
        Some("GNOME".to_string())
    } else if desktop_name.contains("KDE") {
        Some("PLASMA".to_string())
    } else {
        None
    };
    Environment {
        is_x11: xdg_session_type == "X11",
        xdg_session_type,
        desktop_name,
        distro: detect_distro(),
        desktop_id,
    }
}

pub fn environment() -> &'static Environment {
    static ENVIRONMENT: OnceLock<Environment> = OnceLock::new();
    ENVIRONMENT.get_or_init(compute_environment)
}

pub fn is_x11() -> bool {
    environment().is_x11
}

pub fn desktop_id() -> Option<&'static str> {
    environment().desktop_id.as_deref()
}

/// X11 session or XWayland. Reads `GDK_BACKEND` live rather than freezing it
/// at startup because the CLI may force it after this module is first used.
pub fn is_x11_compatible() -> bool {
    is_x11()
        || env::var("GDK_BACKEND")
            .unwrap_or_default()
            .to_uppercase()
            .starts_with("X11")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn environment_is_consistent() {
        let env = environment();
        assert_eq!(env.is_x11, env.xdg_session_type == "X11");
        if env.desktop_name.contains("GNOME") {
            assert_eq!(env.desktop_id.as_deref(), Some("GNOME"));
        }
    }
}
