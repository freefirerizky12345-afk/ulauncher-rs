"""Dump the Python app mode's behaviour for a corpus of desktop entries.

Run from the repository root with the Python source importable:

    PYTHONPATH=. python3 rust/tests/fixtures/generate_app_oracle.py

The Rust port cross-checks against the resulting JSON in
`rust/tests/app_parity.rs`, so drift from the Python implementation shows up as
a test failure instead of a silent behaviour change.

The corpus is written to a throwaway `XDG_DATA_HOME`, so `Gio.DesktopAppInfo`
sees exactly these entries and nothing from the host system. Every `Exec` binary
must exist in `PATH`: GIO refuses to load an entry whose binary is missing, and
refuses unparsable `Exec` lines outright, which is why the entries here use
`true`, `false`, `sh`, and `env`.
"""

import json
import os
import shlex
import tempfile
from pathlib import Path


def entry(fields: list[tuple[str, str]], groups: dict[str, list[tuple[str, str]]] | None = None) -> str:
    """Build a desktop entry, preserving field order."""
    lines = ["[Desktop Entry]"]
    lines.extend(f"{key}={value}" for key, value in fields)
    for group_name, group_fields in (groups or {}).items():
        lines.append("")
        lines.append(f"[{group_name}]")
        lines.extend(f"{key}={value}" for key, value in group_fields)
    return "\n".join(lines) + "\n"


ENTRIES: dict[str, str] = {
    "plainapp.desktop": entry(
        [
            ("Name", "Plain App"),
            ("Comment", "Does plain things"),
            ("Exec", "true --flag %U"),
            ("Icon", "plain-icon"),
            ("Type", "Application"),
            ("Keywords", "plain;simple;utility;"),
        ]
    ),
    # TryExec wins over Exec for the executable name.
    "tryexecapp.desktop": entry(
        [
            ("Name", "TryExec App"),
            ("Exec", "true --run %f"),
            ("TryExec", "false"),
            ("Icon", "dialog-information"),
            ("Type", "Application"),
        ]
    ),
    # GenericName is the description fallback.
    "genericapp.desktop": entry(
        [
            ("Name", "Generic App"),
            ("GenericName", "Generic description"),
            ("Exec", "true"),
            ("Icon", "dialog-question"),
            ("Type", "Application"),
        ]
    ),
    # No Icon key at all.
    "noiconapp.desktop": entry([("Name", "No Icon App"), ("Exec", "true"), ("Type", "Application")]),
    # NoDisplay.
    "hiddenapp.desktop": entry(
        [
            ("Name", "Hidden App"),
            ("Exec", "true"),
            ("Icon", "dialog-error"),
            ("Type", "Application"),
            ("NoDisplay", "true"),
        ]
    ),
    # OnlyShowIn a desktop that is not ours.
    "notforus.desktop": entry(
        [
            ("Name", "Not For Us"),
            ("Exec", "true"),
            ("Icon", "dialog-error"),
            ("Type", "Application"),
            ("OnlyShowIn", "KDE;"),
        ]
    ),
    "forus.desktop": entry(
        [
            ("Name", "For Us"),
            ("Exec", "true"),
            ("Icon", "dialog-error"),
            ("Type", "Application"),
            ("OnlyShowIn", "GNOME;"),
        ]
    ),
    # DBus activatable without an Exec line.
    "dbusapp.desktop": entry(
        [
            ("Name", "DBus App"),
            ("Icon", "dialog-information"),
            ("Type", "Application"),
            ("DBusActivatable", "true"),
        ]
    ),
    # A terminal app.
    "termapp.desktop": entry(
        [
            ("Name", "Term App"),
            ("Exec", "true --flag %F"),
            ("Icon", "utilities-terminal"),
            ("Type", "Application"),
            ("Terminal", "true"),
        ]
    ),
    # Entries with actions, one of them unnamed.
    "actionapp.desktop": entry(
        [
            ("Name", "Action App"),
            ("Exec", "true"),
            ("Icon", "dialog-information"),
            ("Type", "Application"),
            ("Actions", "window;private;unnamed;"),
        ],
        {
            "Desktop Action window": [("Name", "Open a window"), ("Exec", "true --wave")],
            "Desktop Action private": [("Name", "Private mode"), ("Exec", "true --private %U")],
            "Desktop Action unnamed": [("Exec", "true --unnamed")],
        },
    ),
    # StartupWMClass for the raise logic.
    "wmclassapp.desktop": entry(
        [
            ("Name", "WM Class App"),
            ("Exec", "true"),
            ("Icon", "dialog-information"),
            ("Type", "Application"),
            ("StartupWMClass", "WmBinary"),
            ("SingleMainWindow", "true"),
        ]
    ),
    # Quoting that shlex has to handle exactly, plus a literal `#`.
    "quotedapp.desktop": entry(
        [
            ("Name", "Quoted App"),
            ("Exec", "sh -c 'echo two words' --title \"#not-a-comment\" %k"),
            ("Icon", "dialog-information"),
            ("Type", "Application"),
        ]
    ),
    # Working directory.
    "pathapp.desktop": entry(
        [
            ("Name", "Path App"),
            ("Exec", "true"),
            ("Icon", "dialog-information"),
            ("Type", "Application"),
            ("Path", "/tmp"),
        ]
    ),
    # StartupNotify for the startup ID request.
    "notifyapp.desktop": entry(
        [
            ("Name", "Notify App"),
            ("Exec", "true"),
            ("Icon", "dialog-information"),
            ("Type", "Application"),
            ("StartupNotify", "true"),
        ]
    ),
    # Terminal emulators: the empty X-TerminalArgExec means "no flag".
    "termempty.desktop": entry(
        [
            ("Name", "TermEmptyArg"),
            ("Exec", "sh"),
            ("Icon", "utilities-terminal"),
            ("Type", "Application"),
            ("Categories", "System;TerminalEmulator;"),
            ("X-TerminalArgExec", ""),
        ]
    ),
    "termknown.desktop": entry(
        [
            ("Name", "TermKnownArg"),
            ("Exec", "false"),
            ("Icon", "utilities-terminal"),
            ("Type", "Application"),
            ("Categories", "System;TerminalEmulator;"),
        ]
    ),
    "termwitharg.desktop": entry(
        [
            ("Name", "TermWithArg"),
            ("Exec", "true --window"),
            ("Icon", "utilities-terminal"),
            ("Type", "Application"),
            ("Categories", "System;TerminalEmulator;"),
            ("X-TerminalArgExec", "--"),
        ]
    ),
    "termhidden.desktop": entry(
        [
            ("Name", "TermHidden"),
            ("Exec", "true --preferences"),
            ("Icon", "utilities-terminal"),
            ("Type", "Application"),
            ("Categories", "System;TerminalEmulator;"),
            ("NoDisplay", "true"),
        ]
    ),
    "termunknown.desktop": entry(
        [
            ("Name", "TermUnknown"),
            ("Exec", "env"),
            ("Icon", "utilities-terminal"),
            ("Type", "Application"),
            ("Categories", "System;TerminalEmulator;"),
        ]
    ),
    # Same Exec as another terminal, to exercise the deduplication.
    "termdupe.desktop": entry(
        [
            ("Name", "aTermDupe"),
            ("Exec", "true --window"),
            ("Icon", "utilities-terminal"),
            ("Type", "Application"),
            ("Categories", "System;TerminalEmulator;"),
            ("X-TerminalArgExec", "--"),
        ]
    ),
}

# GIO refuses a desktop entry whose `Exec` binary is not in `PATH`, and
# `get_terminal_emulators` probes `PATH` for known terminals. Stub binaries keep
# both behaviours hermetic: empty executable files are enough, because nothing is
# started here.
BINARIES = ["env", "false", "sh", "true"]

TERMINAL_COMMANDS = [
    "",
    "true -e",
    "ulauncher-test-missing-terminal -e",
    "unclosed 'quote",
    "false --",
]

SETTINGS = {
    "enable_application_mode": True,
    "disable_desktop_filters": False,
    "terminal_command": "",
}

SEARCH_QUERIES = ["plain", "app", "true", "simple", "does", "nothing", "plainapp"]

# Seed the recency rankings so the home results and the frequency weighting are
# exercised. `gone.desktop` no longer exists: `AppResult.from_id` has to drop it.
RANKINGS = {
    "plainapp.desktop": 3.0,
    "actionapp.desktop": 1.5,
    "noiconapp.desktop": 0.5,
    "gone.desktop": 9.0,
}


def write_entries(directory: Path) -> None:
    directory.mkdir(parents=True, exist_ok=True)
    for name, content in ENTRIES.items():
        (directory / name).write_text(content, encoding="utf-8")


def write_stub_binaries(directory: Path) -> None:
    directory.mkdir(parents=True, exist_ok=True)
    for name in BINARIES:
        path = directory / name
        path.write_bytes(b"")
        path.chmod(0o755)


def _strip_icon(rendered: dict) -> dict:
    return {key: value for key, value in rendered.items() if key != "icon"}


def collect_app_results() -> dict[str, object]:
    from ulauncher.gi import GioUnix
    from ulauncher.modes.apps.app_result import AppResult

    results: dict[str, object] = {}
    for name in ENTRIES:
        app_info = GioUnix.DesktopAppInfo.new(name)
        if app_info is None:
            results[name] = None
            continue
        result = AppResult(app_info)
        results[name] = {
            "json": _strip_icon(result),
            "icon": result.icon,
            "app_id": result.app_id,
            "keywords": result.keywords,
            "_executable": result["_executable"],
            "searchable_fields": result.get_searchable_fields(),
            "search_scores": {query: result.search_score(query) for query in SEARCH_QUERIES},
        }
    return results


def collect_commands() -> dict[str, object]:
    """`get_exec`, plus the raw app info accessors it depends on."""
    from ulauncher.gi import GioUnix
    from ulauncher.modes.apps.launch_app import get_exec

    commands: dict[str, object] = {}
    for name in ENTRIES:
        app_info = GioUnix.DesktopAppInfo.new(name)
        if app_info is None:
            continue
        commands[name] = {
            "exec": get_exec(app_info),
            "actions": {
                action_name: get_exec(app_info, action_name)
                for action_name in app_info.list_actions()
            },
            "commandline": app_info.get_commandline(),
            "display_name": app_info.get_display_name(),
            "description": app_info.get_description(),
            "generic_name": app_info.get_generic_name(),
            "executable": app_info.get_executable(),
            "filename": app_info.get_filename(),
            "id": app_info.get_id(),
            "keywords": app_info.get_keywords(),
            "categories": app_info.get_categories(),
            "show_in": app_info.get_show_in(),
            "nodisplay": app_info.get_nodisplay(),
            "startup_wm_class": app_info.get_string("StartupWMClass"),
            "string_icon": app_info.get_string("Icon"),
            "string_path": app_info.get_string("Path"),
            "boolean_terminal": app_info.get_boolean("Terminal"),
            "boolean_dbus": app_info.get_boolean("DBusActivatable"),
            "boolean_startup_notify": app_info.get_boolean("StartupNotify"),
            "boolean_single_main_window": app_info.get_boolean("SingleMainWindow"),
            "list_actions": app_info.list_actions(),
            "action_names": [app_info.get_action_name(action) for action in app_info.list_actions()],
        }
    return commands


def collect_spawn_plan() -> dict[str, object]:
    """Replicate `launch_app`'s command selection without spawning anything."""
    from ulauncher.gi import GioUnix
    from ulauncher.modes.apps import launch_app as module
    from ulauncher.utils.settings import Settings

    settings = Settings.load()

    def resolve(name: str, action_name: str | None, terminal_command: str) -> object:
        app = GioUnix.DesktopAppInfo.new(name)
        if app is None:
            return {"error": "no-app"}
        app_id = Path(name).stem if name.endswith(".desktop") else name
        is_dbus = app.get_boolean("DBusActivatable")
        is_terminal = app.get_boolean("Terminal")
        argv = (
            module._split_runnable_terminal_command(terminal_command)
            if is_terminal and terminal_command
            else None
        )
        app_exec = module.get_exec(app, action_name)
        if action_name is not None and (is_dbus or not app_exec or (is_terminal and argv is None)):
            return {"branch": "launch_action", "app_id": app_id}
        raise_app_id = None
        if action_name is None and (settings.get("raise_if_started") or app.get_boolean("SingleMainWindow")):
            wm_id = app.get_string("StartupWMClass") or (Path(app_exec).name if app_exec else app_id)
            raise_app_id = wm_id.lower()
        # `launch_detached` always gets the entry's `Path` and `StartupNotify`,
        # whichever branch produced the command.
        tail = {
            "working_dir": app.get_string("Path"),
            "startup_notify": app.get_boolean("StartupNotify"),
            "raise_app_id": raise_app_id,
        }
        if is_dbus:
            return {"branch": "gapplication", "cmd": ["gapplication", "launch", app_id], **tail}
        if is_terminal and argv is None:
            return {"branch": "gtk-launch", "cmd": ["gtk-launch", app_id], **tail}
        if app_exec:
            try:
                app_argv = shlex.split(app_exec)
            except ValueError:
                return {"branch": "exec-unparsable", "app_id": app_id}
            return {
                "branch": "spawn",
                "cmd": [*argv, *app_argv] if argv else app_argv,
                "terminal_argv": argv,
                **tail,
            }
        return {"branch": "no-exec", "app_id": app_id}

    plan: dict[str, object] = {}
    for raise_if_started in [False, True]:
        settings["raise_if_started"] = raise_if_started
        for terminal_command in TERMINAL_COMMANDS:
            key = f"raise={raise_if_started}|terminal={terminal_command}"
            entries: dict[str, object] = {}
            for name in ENTRIES:
                app = GioUnix.DesktopAppInfo.new(name)
                if app is None:
                    continue
                for action in [None, *app.list_actions()]:
                    entries[f"{name}|{action or ''}"] = resolve(name, action, terminal_command)
            plan[key] = entries
    settings["raise_if_started"] = False
    return plan


def collect_notifications() -> dict[str, object]:
    """The warning `_split_runnable_terminal_command` emits, per command."""
    from ulauncher.modes.apps import launch_app as module

    recorded: dict[str, object] = {}
    emitted: list[tuple[str, tuple]] = []
    original = module.events.emit

    def capture(event_name: str, *args: object) -> None:
        emitted.append((event_name, args))

    module.events.emit = capture  # type: ignore[method-assign]
    try:
        for terminal_command in TERMINAL_COMMANDS:
            emitted.clear()
            argv = module._split_runnable_terminal_command(terminal_command)
            recorded[terminal_command] = {
                "argv": argv,
                "emitted": [[name, [str(arg) for arg in args]] for name, args in emitted],
            }
    finally:
        module.events.emit = original  # type: ignore[method-assign]
    return recorded


def collect_terminal_emulators() -> list[dict[str, str]]:
    from ulauncher.modes.apps.terminal_emulators import get_terminal_emulators

    return [
        {
            "name": terminal.name,
            "executable_name": terminal.executable_name,
            "command": terminal.command,
        }
        for terminal in get_terminal_emulators()
    ]


def collect_app_mode() -> dict[str, object]:
    from ulauncher.modes.apps.app_mode import AppMode

    mode = AppMode()

    def render(results: object) -> list[dict]:
        return [_strip_icon(result) for result in results]

    triggers = list(mode.get_triggers())
    return {
        "trigger_ids": [trigger.app_id for trigger in triggers],
        "trigger_names": [trigger.name for trigger in triggers],
        "home_results": render(mode.get_home_results(5)),
    }


def collect_shlex() -> dict[str, object]:
    cases = [
        "",
        "plain-binary --flag",
        "sh -c 'echo two words' --title \"#not-a-comment\"",
        "bad-binary 'unterminated",
        "true %U",
        "true -e",
        "unclosed 'quote",
        "a\\ b",
        "\"\"",
        "''",
        "a # b",
        "foo\\",
    ]
    result: dict[str, object] = {}
    for case in cases:
        try:
            result[case] = shlex.split(case)
        except ValueError as error:
            result[case] = f"ValueError:{error}"
    return result


def _scrub_paths(value: object, prefix: str) -> object:
    """Replace every occurrence of the temp dir with `<data-home>`."""
    if isinstance(value, str):
        return value.replace(prefix, "<data-home>")
    if isinstance(value, list):
        return [_scrub_paths(item, prefix) for item in value]
    if isinstance(value, dict):
        return {key: _scrub_paths(item, prefix) for key, item in value.items()}
    return value


def main() -> None:
    data_home = tempfile.mkdtemp(prefix="ulauncher-rs-app-oracle-")
    write_entries(Path(data_home) / "applications")
    write_stub_binaries(Path(data_home) / "bin")
    os.environ["PATH"] = str(Path(data_home) / "bin")
    os.environ["XDG_DATA_HOME"] = data_home
    os.environ["XDG_DATA_DIRS"] = str(Path(data_home) / "empty-system")
    # `AppRankings` reads `<state>/ulauncher/app_rankings.json`; seed it so the
    # home results and the frequency weighting are reproducible.
    os.environ["XDG_STATE_HOME"] = str(Path(data_home) / "state")
    state_dir = Path(data_home) / "state" / "ulauncher"
    state_dir.mkdir(parents=True, exist_ok=True)
    (state_dir / "app_rankings.json").write_text(json.dumps(RANKINGS), encoding="utf-8")
    os.environ["XDG_CONFIG_HOME"] = str(Path(data_home) / "config")
    os.environ["XDG_CACHE_HOME"] = str(Path(data_home) / "cache")
    # `get_show_in()` consults this; fix it so OnlyShowIn/NotShowIn are stable.
    os.environ["XDG_CURRENT_DESKTOP"] = "GNOME"

    payload = {
        "data_home": data_home,
        "entries": ENTRIES,
        "settings": SETTINGS,
        "search_queries": SEARCH_QUERIES,
        "terminal_commands": TERMINAL_COMMANDS,
        "binaries": BINARIES,
        "rankings": RANKINGS,
        "apps": collect_app_results(),
        "commands": collect_commands(),
        "spawn_plan": collect_spawn_plan(),
        "notifications": collect_notifications(),
        "terminal_emulators": collect_terminal_emulators(),
        "app_mode": collect_app_mode(),
        "shlex": collect_shlex(),
    }
    # The data home is a temp dir whose name varies; the Rust side creates its own,
    # so record it as a stable placeholder.
    payload = _scrub_paths(payload, data_home)
    payload["data_home"] = "<data-home>"
    target = Path(__file__).parent / "app_oracle.json"
    target.write_text(json.dumps(payload, indent=1, sort_keys=True) + "\n", encoding="utf-8")
    print(f"wrote {target}: {len(ENTRIES)} entries")


if __name__ == "__main__":
    main()
