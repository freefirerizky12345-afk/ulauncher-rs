#!/bin/sh
# Build and install ulauncher-rs.
#
#   ./install.sh [--prefix DIR] [--skip-build] [--no-desktop] [--no-dbus]
#                [--no-systemd] [--enable] [--help]
#
# The default prefix is ~/.local/ulauncher-rs, which needs no root. Point
# --prefix at /usr or /usr/local for a system-wide install (that one does need
# root, and the desktop, D-Bus and systemd files go to the matching system
# directories instead of the user's XDG ones).

set -eu

REPO_ROOT=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)

PREFIX=${PREFIX:-"$HOME/.local/ulauncher-rs"}
SKIP_BUILD=0
WITH_DESKTOP=1
WITH_DBUS=1
WITH_SYSTEMD=1
ENABLE_SERVICE=0

usage() {
  cat <<'EOF'
Usage: ./install.sh [options]

  --prefix DIR    Install into DIR (default: ~/.local/ulauncher-rs)
  --skip-build    Install the binary already in rust/target/release
  --no-desktop    Do not install the .desktop entry
  --no-dbus       Do not install the D-Bus session service
  --no-systemd    Do not install the systemd user unit
  --enable        Enable and start the systemd user unit after installing
  -h, --help      Show this help
EOF
}

while [ $# -gt 0 ]; do
  case "$1" in
    --prefix)
      [ $# -ge 2 ] || { echo "install.sh: --prefix needs a directory" >&2; exit 2; }
      PREFIX=$2
      shift 2
      ;;
    --prefix=*)
      PREFIX=${1#--prefix=}
      shift
      ;;
    --skip-build) SKIP_BUILD=1; shift ;;
    --no-desktop) WITH_DESKTOP=0; shift ;;
    --no-dbus) WITH_DBUS=0; shift ;;
    --no-systemd) WITH_SYSTEMD=0; shift ;;
    --enable) ENABLE_SERVICE=1; shift ;;
    -h|--help) usage; exit 0 ;;
    *) echo "install.sh: unknown option: $1" >&2; usage >&2; exit 2 ;;
  esac
done

case "$PREFIX" in
  /*) ;;
  *) PREFIX=$(pwd)/$PREFIX ;;
esac

XDG_DATA_HOME=${XDG_DATA_HOME:-"$HOME/.local/share"}
XDG_CONFIG_HOME=${XDG_CONFIG_HOME:-"$HOME/.config"}

case "$PREFIX" in
  /usr|/usr/local)
    SYSTEM_INSTALL=1
    APP_DIR=$PREFIX/share/applications
    DBUS_DIR=$PREFIX/share/dbus-1/services
    UNIT_DIR=$PREFIX/lib/systemd/user
    ;;
  *)
    SYSTEM_INSTALL=0
    APP_DIR=$XDG_DATA_HOME/applications
    DBUS_DIR=$XDG_DATA_HOME/dbus-1/services
    UNIT_DIR=$XDG_CONFIG_HOME/systemd/user
    ;;
esac

# ---------------------------------------------------------------------------
# Build
# ---------------------------------------------------------------------------
if [ "$SKIP_BUILD" -eq 0 ]; then
  command -v cargo >/dev/null 2>&1 || {
    echo "install.sh: cargo not found. Install Rust, or pass --skip-build." >&2
    exit 1
  }
  cargo build --release --manifest-path "$REPO_ROOT/rust/Cargo.toml"
fi

BINARY=$REPO_ROOT/rust/target/release/ulauncher-rs
[ -x "$BINARY" ] || {
  echo "install.sh: $BINARY is missing. Run without --skip-build." >&2
  exit 1
}

# ---------------------------------------------------------------------------
# Prefix: binary, wrapper, assets, bundled Python extension API
# ---------------------------------------------------------------------------
mkdir -p "$PREFIX/bin" "$PREFIX/share/ulauncher"
install -m 0755 "$BINARY" "$PREFIX/bin/ulauncher-rs"
install -m 0755 "$REPO_ROOT/rust/bin/ulauncher" "$PREFIX/bin/ulauncher"

# The prefix holds read-only system assets, so replace them wholesale and let
# upgrades drop files that no longer ship. User-installed themes and extensions
# live in the XDG directories and are never touched here.
rm -rf "$PREFIX/share/ulauncher/icons" \
       "$PREFIX/share/ulauncher/themes" \
       "$PREFIX/share/ulauncher/python" \
       "$PREFIX/share/ulauncher/preferences.css"
cp -R "$REPO_ROOT/data/." "$PREFIX/share/ulauncher/"
cp -R "$REPO_ROOT/rust/python" "$PREFIX/share/ulauncher/python"

# ---------------------------------------------------------------------------
# Desktop entry
# ---------------------------------------------------------------------------
if [ "$WITH_DESKTOP" -eq 1 ]; then
  mkdir -p "$APP_DIR"
  DESKTOP_FILE=$APP_DIR/io.ulauncher.Ulauncher.desktop
  if [ "$WITH_DBUS" -eq 1 ]; then
    # D-Bus activation works, so keep the upstream entry and only point it at
    # this prefix.
    sed -e "s|^TryExec=.*|TryExec=$PREFIX/bin/ulauncher|" \
        -e "s|^Icon=.*|Icon=$PREFIX/share/ulauncher/icons/system/apps/ulauncher.svg|" \
        "$REPO_ROOT/packaging/io.ulauncher.Ulauncher.desktop" > "$DESKTOP_FILE"
  else
    # Without the session service nothing can activate the app over D-Bus, so
    # the entry starts the background process directly instead.
    sed -e "s|^TryExec=.*|TryExec=$PREFIX/bin/ulauncher|" \
        -e "s|^Icon=.*|Icon=$PREFIX/share/ulauncher/icons/system/apps/ulauncher.svg|" \
        -e "s|^Exec=.*|Exec=$PREFIX/bin/ulauncher start|" \
        -e "/^DBusActivatable=/d" \
        "$REPO_ROOT/packaging/io.ulauncher.Ulauncher.desktop" > "$DESKTOP_FILE"
  fi
  chmod 0644 "$DESKTOP_FILE"
fi

# ---------------------------------------------------------------------------
# D-Bus session service (activates the app for `gapplication launch`)
# ---------------------------------------------------------------------------
if [ "$WITH_DBUS" -eq 1 ]; then
  mkdir -p "$DBUS_DIR"
  sed -e "s|^Exec=.*|Exec=$PREFIX/bin/ulauncher start|" \
      "$REPO_ROOT/packaging/io.ulauncher.Ulauncher.service" \
      > "$DBUS_DIR/io.ulauncher.Ulauncher.service"
  chmod 0644 "$DBUS_DIR/io.ulauncher.Ulauncher.service"
fi

# ---------------------------------------------------------------------------
# systemd user unit
# ---------------------------------------------------------------------------
if [ "$WITH_SYSTEMD" -eq 1 ]; then
  mkdir -p "$UNIT_DIR"
  if [ -f "$UNIT_DIR/ulauncher.service" ] &&
     ! grep -qF "ExecStart=$PREFIX/bin/ulauncher start" "$UNIT_DIR/ulauncher.service"; then
    echo "note: replacing $UNIT_DIR/ulauncher.service, which currently starts another installation."
    echo "      Two instances cannot share the io.ulauncher.Ulauncher bus name."
  fi
  sed -e "s|^ExecStart=.*|ExecStart=$PREFIX/bin/ulauncher start|" \
      "$REPO_ROOT/packaging/ulauncher.service" > "$UNIT_DIR/ulauncher.service"
  chmod 0644 "$UNIT_DIR/ulauncher.service"

  if [ "$SYSTEM_INSTALL" -eq 0 ] && command -v systemctl >/dev/null 2>&1; then
    systemctl --user daemon-reload || true
    if [ "$ENABLE_SERVICE" -eq 1 ]; then
      systemctl --user enable --now ulauncher.service
    fi
  fi
fi

# ---------------------------------------------------------------------------
# Summary
# ---------------------------------------------------------------------------
echo "Installed ulauncher-rs into $PREFIX"

case ":$PATH:" in
  *":$PREFIX/bin:"*) ;;
  *)
    echo "note: $PREFIX/bin is not on PATH."
    echo "      Add it, or call $PREFIX/bin/ulauncher directly."
    ;;
esac

if [ "$WITH_SYSTEMD" -eq 1 ] && [ "$ENABLE_SERVICE" -eq 0 ] && [ "$SYSTEM_INSTALL" -eq 0 ]; then
  echo "Start it on login with: systemctl --user enable --now ulauncher.service"
fi

echo "Show the window with: $PREFIX/bin/ulauncher"
