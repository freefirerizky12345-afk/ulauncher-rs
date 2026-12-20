# ulauncher-rs

A Rust port of [Ulauncher](https://github.com/Ulauncher/ulauncher) v6 — the GTK
application launcher with extensions, shortcuts, calculator, file browser and
custom themes.

It tracks upstream release **6.0.0-beta35** and keeps the parts other software
depends on: the same D-Bus name (`io.ulauncher.Ulauncher`), the same settings,
state and extension data on disk, and the same extension protocol. Existing
Python extensions and your current configuration keep working.

> This is an unofficial port. It is not affiliated with, or endorsed by, the
> Ulauncher project.

## What changes, what does not

| | Ulauncher (Python) | ulauncher-rs |
| --- | --- | --- |
| Launcher itself | Python + GTK 3 | Rust + GTK 3 |
| Extensions | Python child processes | Python child processes (unchanged) |
| Extension API | bundled `ulauncher.api` | same API, shipped in `rust/python` |
| Config, state, themes | `~/.config/ulauncher`, `~/.local/share/ulauncher`, … | identical paths and formats |
| D-Bus name / CLI | `io.ulauncher.Ulauncher`, `ulauncher …` | identical |

Python is still needed on the machine for extensions, and for migrating data
written by Ulauncher v5.

## Memory usage

Measured on one machine (CachyOS, GNOME 51, Wayland) with fresh instances,
30 seconds after start, no extensions installed and the window closed:

| | Resident (VmRSS) | Private (RssAnon) |
| --- | --- | --- |
| Ulauncher 6.0.0-beta35 (Python) | 64 MB | 29 MB |
| ulauncher-rs | 34 MB | 8 MB |

A long-running ulauncher-rs instance on the same machine sat at 5 MB resident
after 40 minutes idle, with a 76 MB peak since it started.

Extensions are Python processes in both versions, so they cost the same on
either side. Reproduce the measurement with:

```sh
scripts/measure-memory.sh -- rust/bin/ulauncher start
```

The script runs the command on a private D-Bus session with throwaway XDG
directories, so it cannot disturb an instance that is already running.

## Requirements

**Build**

- Rust (stable, edition 2021)
- GTK 3.24 and GLib development files, plus `pkg-config`
- zlib development files (`build.rs` links `-lz` and `-lm`)
- A C linker

| | Arch | Debian / Ubuntu | Fedora |
| --- | --- | --- | --- |
| GTK 3 | `gtk3` | `libgtk-3-dev` | `gtk3-devel` |
| GLib | `glib2` | `libglib2.0-dev` | `glib2-devel` |
| zlib | `zlib` | `zlib1g-dev` | `zlib-devel` |

**Runtime**

- GTK 3.24 and GLib, including the `gapplication` and `gdbus` tools the
  `ulauncher` wrapper uses
- Python 3, for extensions
- systemd, if you want the user service

## Build

```sh
cd rust
cargo build --release
```

## Install

```sh
./install.sh                 # into ~/.local/ulauncher-rs, no root needed
./install.sh --enable        # …and enable + start the systemd user service
./install.sh --prefix /usr   # system-wide (needs root)
```

`install.sh` installs:

- `<prefix>/bin/ulauncher-rs` — the binary
- `<prefix>/bin/ulauncher` — the CLI wrapper
- `<prefix>/share/ulauncher/` — icons, themes, `preferences.css` and the
  bundled Python extension API
- the desktop entry, the D-Bus session service and the systemd user unit

Options: `--prefix DIR`, `--skip-build`, `--no-desktop`, `--no-dbus`,
`--no-systemd`, `--enable`. Run `./install.sh --help` for details.

Remove it again with `./uninstall.sh [--prefix DIR] [--purge]`. Without
`--purge`, your settings, extensions, themes and history are kept.

## Usage

```sh
ulauncher                 # show the window (starts the background process first)
ulauncher toggle          # toggle the window
ulauncher show "query"    # show the window with a query
ulauncher start           # start the background process

ulauncher extensions      # list installed extensions      (alias: e)
ulauncher themes          # list installed themes          (alias: t)
ulauncher install <url>   # install an extension or theme  (alias: i)
ulauncher uninstall <id>  # remove one                     (alias: rm)
ulauncher upgrade         # upgrade them                   (alias: up)
ulauncher preview <path>  # run a local extension          (alias: pr)
```

The global hotkey is configured in the preferences window; GNOME, XFCE and
Plasma are supported.

## Extensions

Extensions run exactly as before: Python child processes that talk to the
launcher over a Unix socket. The API (`ulauncher.api`, API version 3.0) ships
with the port and is installed to `<prefix>/share/ulauncher/python`, which the
runtime puts on each extension's `PYTHONPATH`.

## Environment variables

| Variable | Purpose |
| --- | --- |
| `ULAUNCHER_SYSTEM_PREFIX` | Install prefix the binary derives its asset path from |
| `ULAUNCHER_SYSTEM_DATA_DIR` | Asset directory (icons, themes, `preferences.css`) |
| `ULAUNCHER_EXTENSION_PYTHON_PATH` | Directory holding the bundled `ulauncher` Python package |
| `ULAUNCHER_PYTHON` | Interpreter used for extensions |

## Repository layout

```text
data/         assets from upstream Ulauncher (icons, themes, preferences.css)
packaging/    desktop entry and systemd unit, adapted by install.sh
rust/         the Cargo project
  src/        the port
  tests/      integration and parity tests, plus their fixtures
  bin/        the `ulauncher` CLI wrapper
  python/     the bundled extension API (ulauncher.api)
tests/        desktop-entry fixtures read by the unit tests
scripts/      measurement helpers
install.sh    build + install
uninstall.sh  remove an installation
```

## Development

```sh
cd rust
cargo test
```

The UI tests skip themselves when there is no display. The parity suites in
`rust/tests/fixtures` compare the port against behavior recorded from the
Python implementation; the `generate_*.py` scripts in that directory need a
checkout of the original Python implementation to regenerate the recordings.

## License

GPL-3.0-only — see [LICENSE](LICENSE).

This project is a derivative work of Ulauncher, Copyright (C) 2015
Aleksandr Gornostal and contributors. `data/`, `packaging/`,
`tests/modes/apps/mock_desktop_entries/` and `rust/python/` contain files from
upstream Ulauncher, redistributed under the same license.
