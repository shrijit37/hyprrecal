#!/usr/bin/env bash
# Start the Rust-native HyprRecal desktop app in development mode through the
# NSH development host (`nsh run`), which rebuilds and restarts on changes.
#
# One process, one package: the app embeds the daemon (it starts it when no
# daemon is running). Use scripts/dev.sh instead for the headless daemon only.
#
# Usage:
#   ./scripts/start.sh
#   ./scripts/start.sh --interval 10
#   ./scripts/start.sh --release
#   HYPRRECAL_DEV_DIR=/tmp/my-dev ./scripts/start.sh

set -Eeuo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
APP="$ROOT/apps/desktop-native"
DEV_ROOT="${HYPRRECAL_DEV_DIR:-$ROOT/.dev}"
CONFIG="$DEV_ROOT/config.json"
DATA="$DEV_ROOT/data"
PROFILE="debug"
INTERVAL=""

while [[ $# -gt 0 ]]; do
  case "$1" in
    --rebuild) shift ;; # the NSH dev host rebuilds what changed anyway
    --release) PROFILE="release"; shift ;;
    --interval) INTERVAL="${2:-}"; shift 2 ;;
    --interval=*) INTERVAL="${1#*=}"; shift ;;
    -h|--help) sed -n '2,12p' "$0"; exit 0 ;;
    *) echo "unknown option: $1" >&2; exit 2 ;;
  esac
done

info() { printf '\033[1;36m[start]\033[0m %s\n' "$*"; }
warn() { printf '\033[1;33m[start]\033[0m %s\n' "$*" >&2; }

command -v cargo >/dev/null || { echo "cargo not found in PATH" >&2; exit 1; }
command -v nsh >/dev/null || { echo "nsh not found in PATH" >&2; exit 1; }
[[ -f "$APP/Cargo.toml" ]] || { echo "missing $APP/Cargo.toml" >&2; exit 1; }

if [[ -z "${WAYLAND_DISPLAY:-}" ]]; then
  warn "WAYLAND_DISPLAY is empty; Hyprland capture will likely fail"
fi
command -v grim >/dev/null || warn "grim not found; screenshot_command will fail"

mkdir -p "$DATA"

if [[ ! -f "$CONFIG" ]]; then
  (cd "$APP" && cargo run --quiet -- --print-default-config > "$CONFIG")
  info "wrote dev config: $CONFIG"
fi

python3 - "$CONFIG" "$DATA" "$INTERVAL" <<'PY'
import json, os, sys

path, data_dir, interval = sys.argv[1], sys.argv[2], sys.argv[3]
with open(path) as f:
    cfg = json.load(f)
cfg.setdefault("daemon", {})
cfg["daemon"]["log_json"] = False
cfg["daemon"]["log_level"] = "debug"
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

info "config: $CONFIG"
info "data:   $DATA"
info "profile: $PROFILE (single package: GUI + embedded daemon)"
info "press Ctrl-C to stop"

cd "$APP"
if [[ "$PROFILE" == "release" ]]; then
  exec nsh run --release
else
  exec nsh run
fi
