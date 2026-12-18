#!/usr/bin/env bash
# Start hyprrecal-daemon in development mode.
#
# - builds the debug binary if needed (cargo build)
# - forces debug logging, human-readable (non-JSON) output
# - checks Hyprland/Wayland and screenshot prerequisites
# - uses a separate dev config/data directory so your real profile is untouched
# - streams logs to the terminal with timestamps and optional color
#
# Usage:
#   ./scripts/dev.sh
#   LOG_LEVEL=trace ./scripts/dev.sh
#   ./scripts/dev.sh --rebuild        # force cargo build first
#   ./scripts/dev.sh --interval 10    # capture every 10s for dev

set -Eeuo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
MANIFEST="$ROOT/apps/desktop-native/Cargo.toml"
BIN="$ROOT/apps/desktop-native/target/debug/hyprrecal-daemon"
DEV_ROOT="${HYPRRECAL_DEV_DIR:-$ROOT/.dev}"
CONFIG="$DEV_ROOT/config.json"
DATA="$DEV_ROOT/data"
LOG_FILE="$DEV_ROOT/dev.log"
PID_FILE="$DEV_ROOT/dev.pid"

REBUILD=0
INTERVAL=""
while [[ $# -gt 0 ]]; do
  case "$1" in
    --rebuild) REBUILD=1; shift ;;
    --interval) INTERVAL="${2:-}"; shift 2 ;;
    --interval=*) INTERVAL="${1#*=}"; shift ;;
    -h|--help)
      sed -n '2,14p' "$0"
      exit 0 ;;
    *) echo "unknown option: $1" >&2; exit 2 ;;
  esac
done

info() { printf '\033[1;36m[dev]\033[0m %s\n' "$*"; }
warn() { printf '\033[1;33m[dev]\033[0m %s\n' "$*" >&2; }
err()  { printf '\033[1;31m[dev]\033[0m %s\n' "$*" >&2; }

trap 'err "failed at line $LINENO"; exit 1' ERR

# --- preflight -------------------------------------------------------------
[[ -f "$MANIFEST" ]] || { err "missing $MANIFEST"; exit 1; }
command -v cargo >/dev/null || { err "cargo not found in PATH"; exit 1; }

if [[ -z "${WAYLAND_DISPLAY:-}" ]]; then
  warn "WAYLAND_DISPLAY is empty; Hyprland capture will likely fail"
fi
if [[ -z "${HYPRLAND_INSTANCE_SIGNATURE:-}" ]]; then
  warn "HYPRLAND_INSTANCE_SIGNATURE is empty; focus inference may fail"
fi
if [[ ! -S "${XDG_RUNTIME_DIR:-/run/user/$(id -u)}/hypr/${HYPRLAND_INSTANCE_SIGNATURE:-}/.socket.sock" ]]; then
  warn "Hyprland IPC socket not found; running without live focus data"
fi
command -v grim >/dev/null || warn "grim not found; screenshot_command will fail"

mkdir -p "$DATA"

# --- build -----------------------------------------------------------------
if [[ $REBUILD -eq 1 ]] || [[ ! -x "$BIN" ]] || find "$ROOT/apps/desktop-native/src" "$ROOT/apps/desktop-native/tests" "$MANIFEST" -newer "$BIN" -print -quit | grep -q .; then
  info "building debug binary..."
  (cd "$ROOT" && cargo build --manifest-path "$MANIFEST" --no-default-features --bin hyprrecal-daemon)
fi

# --- config ----------------------------------------------------------------
# Keep the dev config separate from ~/.config/hyprrecal/config.json.
if [[ ! -f "$CONFIG" ]]; then
  "$BIN" init-config > "$CONFIG"
  info "wrote dev config: $CONFIG"
fi

# Dev defaults: fast capture, human-readable logs, short retention.
python3 - "$CONFIG" "$DATA" "$INTERVAL" <<'PY'
import json, os, sys
path, data_dir, interval = sys.argv[1], sys.argv[2], sys.argv[3]
with open(path) as f:
    cfg = json.load(f)
cfg["daemon"]["log_json"] = False
cfg["daemon"]["log_level"] = "debug"
# The signature changes on every Hyprland restart; never pin a stale one.
if os.environ.get("HYPRLAND_INSTANCE_SIGNATURE"):
    cfg["daemon"]["instance"] = os.environ["HYPRLAND_INSTANCE_SIGNATURE"]
cfg["daemon"]["db_path"] = data_dir + "/leveldb"
cfg["capture"]["interval_secs"] = int(interval) if interval.isdigit() else 5
cfg["privacy"]["retention_days"] = 1
with open(path, "w") as f:
    json.dump(cfg, f, indent=2)
    f.write("\n")
PY

# --- run -------------------------------------------------------------------
LOG_LEVEL="${LOG_LEVEL:-debug}"
export RUST_LOG="$LOG_LEVEL"
export HYPRRECAL_CONFIG="$CONFIG"
export HYPRRECAL_DATA_DIR="$DATA"

info "config:  $CONFIG"
info "data:    $DATA"
info "logs:    $LOG_FILE (also streamed below)"
info "level:   $RUST_LOG"
info "interval: $(python3 -c 'import json,sys;print(json.load(open(sys.argv[1]))["capture"]["interval_secs"])' "$CONFIG")s"
info "press Ctrl-C to stop"

# tee keeps a human-readable log file while streaming to the terminal.
set +e
"$BIN" run 2>&1 | tee -a "$LOG_FILE"
status=${PIPESTATUS[0]}
set -e
rm -f "$PID_FILE"
exit "$status"
