//! Setting and finding global keyboard shortcuts, mirroring
//! `ulauncher/ui/helpers/hotkey_controller.py`.

use std::process::Command;

use gio::prelude::*;

use crate::data::Fallible;
use crate::environment::desktop_id;
use crate::launch_detached::launch_detached;
use crate::library::which;
use crate::systemd_controller::SystemdController;
use crate::ui::hotkey_dialog::HotkeyDialog;

/// Whether Ulauncher can create a shortcut on this desktop.
pub fn is_supported() -> bool {
    matches!(desktop_id(), Some("GNOME" | "XFCE" | "PLASMA"))
}

pub fn is_plasma() -> bool {
    desktop_id() == Some("PLASMA")
}

fn launch_command() -> String {
    format!("gapplication launch {}", crate::paths::application_id())
}

fn run_checked(mut command: Command) -> bool {
    match command.output() {
        Ok(output) if output.status.success() => true,
        Ok(output) => {
            log::error!(
                "Command {:?} failed: {}",
                command,
                String::from_utf8_lossy(&output.stderr).trim()
            );
            false
        }
        Err(error) => {
            log::error!("Could not run {:?}: {error}", command);
            false
        }
    }
}

/// Store `hotkey` in the desktop's own settings.
fn set_hotkey(hotkey: &str) {
    if hotkey.is_empty() {
        return;
    }

    match desktop_id() {
        Some("GNOME") => {
            let base_schema = "org.gnome.settings-daemon.plugins.media-keys";
            let spec_schema = format!("{base_schema}.custom-keybinding");
            let spec_path = format!("/{}s/ulauncher/", spec_schema.replace('.', "/"));

            let source = match gio::SettingsSchemaSource::default() {
                Some(source) => source,
                None => return,
            };
            let Some(spec) = source.lookup(&spec_schema, true) else {
                log::error!("Missing GSettings schema {spec_schema}");
                return;
            };
            let Some(base) = source.lookup(base_schema, true) else {
                log::error!("Missing GSettings schema {base_schema}");
                return;
            };

            let spec_settings =
                gio::Settings::new_full(&spec, None::<&gio::SettingsBackend>, Some(&spec_path));
            // GSettings only rejects a write when the key is not writable; a
            // failure here is a misconfigured desktop, not something to unwind.
            if let Err(error) = spec_settings.set_string("name", "Show Ulauncher") {
                log::error!("Could not set the GNOME shortcut name: {error}");
                return;
            }
            let _ = spec_settings.set_string("command", &launch_command());
            let _ = spec_settings.set_string("binding", hotkey);

            let keybindings = gio::Settings::new_full(&base, None::<&gio::SettingsBackend>, None);
            let value = keybindings.value("custom-keybindings");
            let current: Vec<String> = (0..value.n_children())
                .filter_map(|index| value.child_value(index).str().map(str::to_string))
                .collect();
            let mut enabled = current;
            if !enabled.iter().any(|path| path == &spec_path) {
                log::debug!("Enabling global shortcut for Gnome");
                enabled.push(spec_path);
            }

            log::debug!("Saving global shortcut '{hotkey}' for Gnome");
            let strings: Vec<&str> = enabled.iter().map(String::as_str).collect();
            let _ = keybindings.set_value("custom-keybindings", &strings.to_variant());
        }
        Some("XFCE") => {
            let prefix = ["xfconf-query", "--channel", "xfce4-keyboard-shortcuts"];
            let all_shortcuts = match Command::new(prefix[0])
                .args(&prefix[1..])
                .args(["--list", "--verbose"])
                .output()
            {
                Ok(output) if output.status.success() => {
                    String::from_utf8_lossy(&output.stdout).to_string()
                }
                Ok(output) => {
                    log::error!(
                        "Could not list XFCE shortcuts: {}",
                        String::from_utf8_lossy(&output.stderr).trim()
                    );
                    return;
                }
                Err(error) => {
                    log::error!("Could not run xfconf-query: {error}");
                    return;
                }
            };

            // Unset existing bindings pointing at Ulauncher.
            for shortcut in all_shortcuts.lines() {
                if shortcut.ends_with(&launch_command()) {
                    if let Some(prop) = shortcut.split_whitespace().next() {
                        run_checked({
                            let mut command = Command::new(prefix[0]);
                            command
                                .args(&prefix[1..])
                                .args(["--reset", "--property", prop]);
                            command
                        });
                    }
                }
            }

            let mut command = Command::new(prefix[0]);
            command.args(&prefix[1..]).args([
                "--property",
                &format!("/commands/custom/{hotkey}"),
                "--create",
                "--type",
                "string",
                "--set",
                &launch_command(),
            ]);
            log::debug!("Adding XFCE global shortcut: {command:?}");
            run_checked(command);
        }
        _ => {
            log::warn!(
                "Ulauncher doesn't support setting hotkey for Desktop environment '{}'",
                crate::environment::environment().desktop_name
            );
        }
    }
}

/// Open the desktop's own shortcut editor, or the dialog when there is none.
pub fn show_dialog() {
    if is_plasma() {
        // The command was renamed between Plasma releases.
        for alias in ["systemsettings", "systemsettings5"] {
            if which(alias).is_some() {
                launch_detached(vec![alias.to_string(), "kcm_keys".to_string()], None, None);
                return;
            }
        }
        return;
    }

    if is_supported() {
        set_hotkey(&HotkeyDialog::new().run());
    }
}

/// Add Ulauncher's default shortcut. Returns whether it was added.
pub fn setup_default(default_hotkey: &str) -> bool {
    if is_plasma() {
        let hotkey = "Ctrl+Space";
        let config_path = [
            "--file",
            "kglobalshortcutsrc",
            "--group",
            &format!("{}.desktop", crate::paths::application_id()),
            "--key",
        ];
        if which("kreadconfig5").is_none() {
            log::warn!("kreadconfig5 is not available");
            return false;
        }
        let output = match Command::new("kreadconfig5")
            .args(config_path)
            .arg("_launch")
            .output()
        {
            Ok(output) => output,
            Err(error) => {
                log::error!("Could not run kreadconfig5: {error}");
                return false;
            }
        };
        // Only proceed when it is not already set up (don't override user prefs).
        if !String::from_utf8_lossy(&output.stdout).trim().is_empty() {
            log::debug!("Ulauncher Plasma global shortcut already created");
            return false;
        }
        if default_hotkey != "<Primary>space" {
            // The hotkey is not converted; the Plasma default is used directly.
            log::warn!("Ignoring hotkey argument {default_hotkey} and using default '{hotkey}'");
        }
        log::debug!("Adding Plasma global shortcut for '{hotkey}'");
        for (key, value) in [
            ("_k_friendly_name", "Ulauncher".to_string()),
            ("_launch", format!("{hotkey},none,Ulauncher")),
        ] {
            run_checked({
                let mut command = Command::new("kwriteconfig5");
                command.args(config_path).args([key, &value]);
                command
            });
        }

        let controller = SystemdController::new("plasma-kglobalaccel");
        if let Fallible::Ok(status) = controller.status() {
            if status.can_start() {
                controller.restart(false);
            }
        }
        return true;
    }

    if is_supported() {
        set_hotkey(default_hotkey);
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn support_follows_the_desktop() {
        let supported = is_supported();
        let plasma = is_plasma();
        // Plasma is one of the supported desktops.
        assert!(!plasma || supported);
        assert_eq!(plasma, desktop_id() == Some("PLASMA"));
    }
}
