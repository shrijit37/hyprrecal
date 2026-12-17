#!/usr/bin/env bash
# Start hyprrecal-daemon and the Tauri GUI together, wired to the same config
# and data directory so the dashboard reads live daemon data over local IPC.
#
# - builds the daemon (and installs frontend deps) when needed
# - gives both processes the same HYPRRECAL_CONFIG / HYPRRECAL_DATA_DIR
# - waits for the daemon's read-only socket before launching the GUI
# - stops both processes (including the GUI's children) on Ctrl-C
#
# Usage:
#   ./scripts/start.sh
#   ./scripts/start.sh --interval 10
#   ./scripts/start.sh --rebuild
#   ./scripts/start.sh --release
#   HYPRRECAL_DEV_DIR=/tmp/my-dev ./scripts/start.sh

set -Eeuo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
MANIFEST="$ROOT/daemon/Cargo.toml"
DEV_ROOT="${HYPRRECAL_DEV_DIR:-$ROOT/.dev}"
CONFIG="$DEV_ROOT/config.json"
DATA="$DEV_ROOT/data"
DAEMON_LOG="$DEV_ROOT/start-daemon.log"
PROFILE="debug"
REBUILD=0
INTERVAL=""

while [[ $# -gt 0 ]]; do
  case "$1" in
    --rebuild) REBUILD=1; shift ;;
    --release) PROFILE="release"; shift ;;
    --interval) INTERVAL="${2:-}"; shift 2 ;;
    --interval=*) INTERVAL="${1#*=}"; shift ;;
    -h|--help)
      sed -n '2,15p' "$0"
      exit 0 ;;
    *) echo "unknown option: $1" >&2; exit 2 ;;
  esac
done

info() { printf '\033[1;36m[start]\033[0m %s\n' "$*"; }
warn() { printf '\033[1;33m[start]\033[0m %s\n' "$*" >&2; }
err()  { printf '\033[1;31m[start]\033[0m %s\n' "$*" >&2; }

command -v cargo >/dev/null || { err "cargo not found in PATH"; exit 1; }
command -v bun >/dev/null || { err "bun not found in PATH"; exit 1; }
command -v python3 >/dev/null || { err "python3 not found in PATH"; exit 1; }
[[ -f "$MANIFEST" ]] || { err "missing $MANIFEST"; exit 1; }

if [[ -z "${WAYLAND_DISPLAY:-}" ]]; then
  warn "WAYLAND_DISPLAY is empty; Hyprland capture will likely fail"
fi
command -v grim >/dev/null || warn "grim not found; screenshot_command will fail"

mkdir -p "$DATA"

# --- build -----------------------------------------------------------------
BIN="$ROOT/daemon/target/$PROFILE/hyprrecal-daemon"
BUILD_FLAG=()
if [[ "$PROFILE" == "release" ]]; then
  BUILD_FLAG=(--release)
fi
if [[ $REBUILD -eq 1 ]] || [[ ! -x "$BIN" ]] \
  || find "$ROOT/daemon/src" "$ROOT/daemon/tests" "$MANIFEST" -newer "$BIN" -print -quit | grep -q .; then
  info "building daemon ($PROFILE)..."
  (cd "$ROOT" && cargo build --manifest-path "$MANIFEST" "${BUILD_FLAG[@]}")
fi

if [[ ! -d "$ROOT/apps/desktop/node_modules" ]]; then
  info "installing frontend dependencies..."
  (cd "$ROOT/apps/desktop" && bun install --frozen-lockfile)
fi

# Vite refuses a second dev server for the same project; fail clearly rather
# than starting a daemon that nothing can talk to.
if command -v pgrep >/dev/null \
  && pgrep -f -- "$ROOT/apps/desktop/node_modules/.bin/vite" >/dev/null; then
  err "a Vite dev server for this project is already running; stop it first"
  exit 1
fi

# --- shared config ----------------------------------------------------------
# Both processes must resolve the same config file, data dir and socket path.
if [[ ! -f "$CONFIG" ]]; then
  "$BIN" init-config > "$CONFIG"
  info "wrote config: $CONFIG"
fi

python3 - "$CONFIG" "$DATA" "$INTERVAL" <<'PY'
import json, os, sys

path, data_dir, interval = sys.argv[1], sys.argv[2], sys.argv[3]
with open(path) as f:
    cfg = json.load(f)
cfg.setdefault("daemon", {})
cfg["daemon"]["log_json"] = False
cfg["daemon"]["log_level"] = "debug"
# The signature changes on every Hyprland restart; never pin a stale one.
if os.environ.get("HYPRLAND_INSTANCE_SIGNATURE"):
    cfg["daemon"]["instance"] = os.environ["HYPRLAND_INSTANCE_SIGNATURE"]
cfg["daemon"]["db_path"] = data_dir + "/leveldb"
cfg["daemon"]["sock_path"] = data_dir + "/ipc.sock"
cfg.setdefault("capture", {})["interval_secs"] = int(interval) if interval.isdigit() else 5
cfg.setdefault("privacy", {})["retention_days"] = 1
with open(path, "w") as f:
    json.dump(cfg, f, indent=2)
    f.write("\n")
PY

export HYPRRECAL_CONFIG="$CONFIG"
export HYPRRECAL_DATA_DIR="$DATA"
export RUST_LOG="${RUST_LOG:-debug}"

SOCKET="$DATA/ipc.sock"
DAEMON_PID=""
GUI_PID=""
GUI_SESSION=""

# `bun run tauri dev` fans out to cargo/vite/the app; kill the whole tree.
kill_tree() {
  local pid="$1" child
  if command -v pgrep >/dev/null; then
    for child in $(pgrep -P "$pid" 2>/dev/null || true); do
      kill_tree "$child"
    done
  fi
  kill -TERM "$pid" 2>/dev/null || true
}

cleanup() {
  trap - EXIT INT TERM
  if [[ -n "$GUI_PID" ]]; then
    if [[ -n "${GUI_SESSION:-}" ]]; then
      # setsid made the GUI a session leader: stop its whole group at once.
      kill -TERM -- "-$GUI_PID" 2>/dev/null || true
      sleep 0.5
      kill -KILL -- "-$GUI_PID" 2>/dev/null || true
    else
      kill_tree "$GUI_PID"
    fi
  fi
  if [[ -n "$DAEMON_PID" ]] && kill -0 "$DAEMON_PID" 2>/dev/null; then
    kill -TERM "$DAEMON_PID" 2>/dev/null || true
  fi
  # No bare `wait` here: a stubborn child would hang the trap forever.
  rm -f "$SOCKET"
}
trap cleanup EXIT INT TERM

info "config: $CONFIG"
info "data:   $DATA"
info "ipc:    $SOCKET"
info "daemon log: $DAEMON_LOG"

# --- daemon ----------------------------------------------------------------
info "starting daemon..."
: > "$DAEMON_LOG"
"$BIN" run >> "$DAEMON_LOG" 2>&1 &
DAEMON_PID=$!

# Only launch the GUI once the daemon can actually answer queries.
for _ in $(seq 1 100); do
  if [[ -S "$SOCKET" ]]; then
    break
  fi
  if ! kill -0 "$DAEMON_PID" 2>/dev/null; then
    err "daemon exited during startup; last log lines:"
    tail -n 20 "$DAEMON_LOG" >&2 || true
    exit 1
  fi
  sleep 0.2
done
if [[ ! -S "$SOCKET" ]]; then
  err "daemon IPC socket did not appear: $SOCKET"
  tail -n 20 "$DAEMON_LOG" >&2 || true
  exit 1
fi
info "daemon ready (pid $DAEMON_PID)"

# --- GUI -------------------------------------------------------------------
info "starting GUI (bun run tauri dev)..."
if command -v setsid >/dev/null; then
  # A new session means one signal stops bun, cargo, vite and the app together.
  GUI_SESSION=1
  (
    cd "$ROOT/apps/desktop"
    exec setsid bun run tauri dev
  ) &
else
  (
    cd "$ROOT/apps/desktop"
    exec bun run tauri dev
  ) &
fi
GUI_PID=$!

info "both running; press Ctrl-C to stop"
# Exit with the status of whichever process dies first (e.g. a failed GUI
# build must not look like a clean run). cleanup still runs via the EXIT trap.
set +e
wait -n "$DAEMON_PID" "$GUI_PID"
status=$?
set -e
exit "$status"
