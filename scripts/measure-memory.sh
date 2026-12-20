#!/bin/sh
# Measure the memory of a launcher instance in isolation.
#
#   scripts/measure-memory.sh [--seconds N] -- COMMAND [ARGS...]
#
#   scripts/measure-memory.sh -- rust/target/release/ulauncher-rs start
#   PYTHONPATH=/path/to/ulauncher ULAUNCHER_SYSTEM_DATA_DIR=/path/to/ulauncher/data \
#     scripts/measure-memory.sh -- python3 -m ulauncher start
#
# The command runs on a private D-Bus session with throwaway XDG directories,
# so it cannot clash with an instance that is already running and never touches
# your configuration. The script waits for it to settle, prints the memory
# figures from /proc, and cleans everything up.

set -eu

SECONDS_TO_WAIT=30

usage() {
  cat <<'EOF'
Usage: scripts/measure-memory.sh [--seconds N] -- COMMAND [ARGS...]

  --seconds N   Wait N seconds before measuring (default: 30)
  -h, --help    Show this help
EOF
}

while [ $# -gt 0 ]; do
  case "$1" in
    --seconds)
      [ $# -ge 2 ] || { echo "measure-memory.sh: --seconds needs a number" >&2; exit 2; }
      SECONDS_TO_WAIT=$2
      shift 2
      ;;
    -h|--help) usage; exit 0 ;;
    --) shift; break ;;
    *) echo "measure-memory.sh: unexpected argument: $1" >&2; usage >&2; exit 2 ;;
  esac
done

[ $# -gt 0 ] || { echo "measure-memory.sh: no command given" >&2; usage >&2; exit 2; }

command -v dbus-daemon >/dev/null 2>&1 || {
  echo "measure-memory.sh: dbus-daemon is required" >&2
  exit 1
}

WORK_DIR=$(mktemp -d)
DAEMON_PID=""
CHILD_PID=""

cleanup() {
  if [ -n "$CHILD_PID" ]; then
    kill "$CHILD_PID" 2>/dev/null || true
    # Give it a moment to go away, then insist.
    waited=0
    while kill -0 "$CHILD_PID" 2>/dev/null && [ "$waited" -lt 20 ]; do
      sleep 0.1 2>/dev/null || sleep 1
      waited=$((waited + 1))
    done
    kill -9 "$CHILD_PID" 2>/dev/null || true
  fi
  if [ -n "$DAEMON_PID" ]; then
    kill "$DAEMON_PID" 2>/dev/null || true
  fi
  rm -rf "$WORK_DIR"
}
trap cleanup EXIT INT TERM

mkdir -p "$WORK_DIR/config" "$WORK_DIR/data" "$WORK_DIR/state" "$WORK_DIR/cache"

dbus-daemon --session --address="unix:path=$WORK_DIR/bus" --fork --print-pid \
  > "$WORK_DIR/bus.pid"
DAEMON_PID=$(cat "$WORK_DIR/bus.pid")

DBUS_SESSION_BUS_ADDRESS="unix:path=$WORK_DIR/bus" \
XDG_CONFIG_HOME="$WORK_DIR/config" \
XDG_DATA_HOME="$WORK_DIR/data" \
XDG_STATE_HOME="$WORK_DIR/state" \
XDG_CACHE_HOME="$WORK_DIR/cache" \
  "$@" > "$WORK_DIR/stdout.log" 2>&1 &
CHILD_PID=$!

sleep "$SECONDS_TO_WAIT"

if ! kill -0 "$CHILD_PID" 2>/dev/null; then
  echo "measure-memory.sh: the command exited before it could be measured" >&2
  sed 's/^/  /' "$WORK_DIR/stdout.log" >&2
  exit 1
fi

echo "pid $CHILD_PID ($*)"
awk '
  /^VmRSS:/   { rss = $2 }
  /^RssAnon:/ { anon = $2 }
  /^VmHWM:/   { hwm = $2 }
  END {
    printf "  resident (VmRSS)   %6.1f MB\n", rss / 1024
    printf "  private  (RssAnon) %6.1f MB\n", anon / 1024
    printf "  peak     (VmHWM)   %6.1f MB\n", hwm / 1024
  }
' "/proc/$CHILD_PID/status"
