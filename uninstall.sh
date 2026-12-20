#!/bin/sh
# Remove an ulauncher-rs installation made by install.sh.
#
#   ./uninstall.sh [--prefix DIR] [--purge] [--help]
#
# Only the installed program is removed. Extensions, themes, settings and
# history in the XDG directories stay until --purge is passed.

set -eu

PREFIX=${PREFIX:-"$HOME/.local/ulauncher-rs"}
PURGE=0

usage() {
  cat <<'EOF'
Usage: ./uninstall.sh [options]

  --prefix DIR    Remove the installation in DIR (default: ~/.local/ulauncher-rs)
  --purge         Also delete settings, extensions, themes and history
  -h, --help      Show this help
EOF
}

while [ $# -gt 0 ]; do
  case "$1" in
    --prefix)
      [ $# -ge 2 ] || { echo "uninstall.sh: --prefix needs a directory" >&2; exit 2; }
      PREFIX=$2
      shift 2
      ;;
    --prefix=*)
      PREFIX=${1#--prefix=}
      shift
      ;;
    --purge) PURGE=1; shift ;;
    -h|--help) usage; exit 0 ;;
    *) echo "uninstall.sh: unknown option: $1" >&2; usage >&2; exit 2 ;;
  esac
done

case "$PREFIX" in
  /*) ;;
  *) PREFIX=$(pwd)/$PREFIX ;;
esac

XDG_DATA_HOME=${XDG_DATA_HOME:-"$HOME/.local/share"}
XDG_CONFIG_HOME=${XDG_CONFIG_HOME:-"$HOME/.config"}
XDG_STATE_HOME=${XDG_STATE_HOME:-"$HOME/.local/state"}
XDG_CACHE_HOME=${XDG_CACHE_HOME:-"$HOME/.cache"}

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
# Stop the service before the files go away
# ---------------------------------------------------------------------------
# Only touch the user service when the installed unit really belongs to this
# prefix. A unit from another installation keeps running.
UNIT_FILE=$UNIT_DIR/ulauncher.service
if [ "$SYSTEM_INSTALL" -eq 0 ] && [ -f "$UNIT_FILE" ] && command -v systemctl >/dev/null 2>&1; then
  if grep -qF "ExecStart=$PREFIX/bin/ulauncher start" "$UNIT_FILE"; then
    systemctl --user disable --now ulauncher.service 2>/dev/null || true
  else
    echo "uninstall.sh: leaving the running ulauncher service alone; its unit points elsewhere"
  fi
fi

# ---------------------------------------------------------------------------
# Integration files
# ---------------------------------------------------------------------------
rm -f "$APP_DIR/io.ulauncher.Ulauncher.desktop"
rm -f "$DBUS_DIR/io.ulauncher.Ulauncher.service"

if [ -f "$UNIT_FILE" ]; then
  rm -f "$UNIT_FILE"
  if [ "$SYSTEM_INSTALL" -eq 0 ] && command -v systemctl >/dev/null 2>&1; then
    systemctl --user daemon-reload 2>/dev/null || true
  fi
fi

# ---------------------------------------------------------------------------
# Prefix
# ---------------------------------------------------------------------------
case "$PREFIX" in
  /|"$HOME")
    echo "uninstall.sh: refusing to remove $PREFIX" >&2
    exit 1
    ;;
esac

if [ -e "$PREFIX/bin/ulauncher-rs" ] || [ -e "$PREFIX/share/ulauncher" ]; then
  rm -rf "$PREFIX"
  echo "Removed $PREFIX"
else
  echo "Nothing installed in $PREFIX"
fi

# ---------------------------------------------------------------------------
# User data
# ---------------------------------------------------------------------------
if [ "$PURGE" -eq 1 ]; then
  rm -rf "$XDG_CONFIG_HOME/ulauncher" \
         "$XDG_DATA_HOME/ulauncher" \
         "$XDG_STATE_HOME/ulauncher" \
         "$XDG_CACHE_HOME/ulauncher"
  echo "Removed settings, extensions, themes and history"
else
  echo "Kept settings, extensions, themes and history (pass --purge to delete them)"
fi
