//! Picking the monitor the launcher opens on, mirroring
//! `ulauncher/ui/helpers/monitor.py`.

use gdk::{Display, Monitor, Rectangle};
use gtk::prelude::*;

/// Compositors can report zero-sized monitors for disabled outputs, e.g. the
/// primary one on Hyprland.
fn valid_geometry(display: &Display, geometry: &Rectangle) -> bool {
    if geometry.width() > 0 && geometry.height() > 0 {
        return true;
    }
    log::warn!(
        "Invalid monitor geometry {}x{} at {},{} (n_monitors={})",
        geometry.width(),
        geometry.height(),
        geometry.x(),
        geometry.y(),
        display.n_monitors()
    );
    false
}

/// The monitor to use: under the pointer when asked and on X11, else the
/// primary one, else the first one.
pub fn get_monitor(use_mouse_position: bool) -> Option<Monitor> {
    let display = match Display::default() {
        Some(display) => display,
        None => {
            log::warn!("Could not get default display");
            return None;
        }
    };

    let mut monitor = None;
    if use_mouse_position {
        // On Wayland the pointer position reads `(0, 0)`, so this is X11 only.
        if display.type_().name() == "GdkX11Display" {
            if let Some(pointer) = display.default_seat().and_then(|seat| seat.pointer()) {
                let (_, x, y) = pointer.position();
                monitor = display.monitor_at_point(x, y);
            }
        } else {
            log::debug!(
                "Could not get mouse position (requires X11). Defaulting to primary or first monitor"
            );
        }
    }

    let monitor = monitor
        .or_else(|| display.primary_monitor())
        .or_else(|| display.monitor(0));
    match monitor {
        Some(monitor) if valid_geometry(&display, &monitor.geometry()) => Some(monitor),
        _ => None,
    }
}

/// Every usable monitor geometry.
pub fn get_monitor_geometries() -> Vec<Rectangle> {
    let display = match Display::default() {
        Some(display) => display,
        None => {
            log::warn!("Could not get default display");
            return Vec::new();
        }
    };
    let mut geometries = Vec::new();
    for index in 0..display.n_monitors() {
        let Some(monitor) = display.monitor(index) else {
            continue;
        };
        let geometry = monitor.geometry();
        if valid_geometry(&display, &geometry) {
            geometries.push(geometry);
        }
    }
    geometries
}

/// Font scaling. GTK already compensates for monitor scaling, so this is only
/// the `text-scaling-factor` setting.
pub fn get_text_scaling_factor() -> f64 {
    gio::Settings::new("org.gnome.desktop.interface").double("text-scaling-factor")
}
