# Port status

Rust port of Ulauncher **6.0.0-beta35**. The Python implementation is no longer
part of this repository; it remains the reference for behavior, and the parity
suites in `tests/` compare the port against recordings made from it.

## Coverage

| Area | Status |
| --- | --- |
| Search primitives — Unicode normalization, matching, ranking | Ported, with parity tests |
| Shared data and persistence — results, settings, migrations, atomic JSON writes, themes, query history | Ported |
| Application shell — CLI, single-instance activation, GTK 3 window, hotkeys, tray icon, systemd | Ported |
| Query modes — apps, calculator, shortcuts, file browser, result actions, streaming | Ported, with parity tests |
| Extensions — JSON-lines Unix-socket protocol, manifests, registry, dependencies, install and upgrade | Ported; extensions still run as Python child processes |
| Preferences and distribution — preferences window, theme installer, desktop entry, service integration | Ported; packaging is `install.sh` |

## How behavior is checked

- `tests/fixtures/*.json` hold recordings of what the Python implementation did.
  The `generate_*.py` scripts next to them produced those recordings and need a
  checkout of the original Python implementation to run again.
- `tests/*_parity.rs` replay the recordings against the port: app mode,
  calculator, CLI, file browser, the `bin/ulauncher` wrapper and its bootstrap
  flags.
- `tests/ui_*.rs` cover the GTK side: icons, themes, the result widget and view,
  the tray icon and a preferences smoke test. They skip themselves without a
  display.

## Boundaries

- Extensions are not ported. They stay Python, and the bundled API
  (`python/ulauncher`) is the upstream one.
- Reading data written by Ulauncher v5 still shells out to `python3`
  (`ULAUNCHER_PYTHON` overrides the interpreter).
- The crate version and `ulauncher --version` are independent: the CLI reports
  the upstream release the port tracks, not the crate version.
