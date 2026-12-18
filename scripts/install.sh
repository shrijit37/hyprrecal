#!/usr/bin/env bash
# Install HyprRecal as one app (Rust-native GUI + embedded daemon).
#
# Usage:
#   ./scripts/install.sh            # user install into ~/.local
#   ./scripts/install.sh --system   # system install into /usr/local (sudo)
#   ./scripts/install.sh --uninstall
#   ./scripts/install.sh --prefix /opt/hyprrecal --user
#   ./scripts/install.sh --dry-run
#
# The package is built with scripts/package.sh when dist/ has no artifact.

set -Eeuo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
DIST="$ROOT/dist"
PREFIX="$HOME/.local"
SUDO=()
MODE="install"
DRY=0
EXPLICIT_PREFIX=0

while [[ $# -gt 0 ]]; do
  case "$1" in
    --user)
      # An explicit --prefix wins regardless of flag order.
      [[ $EXPLICIT_PREFIX -eq 1 ]] || PREFIX="$HOME/.local"
      shift
      ;;
    --system)
      SUDO=(sudo)
      [[ $EXPLICIT_PREFIX -eq 1 ]] || PREFIX="/usr/local"
      shift
      ;;
    --prefix) PREFIX="${2:-}"; EXPLICIT_PREFIX=1; shift 2 ;;
    --prefix=*) PREFIX="${1#*=}"; EXPLICIT_PREFIX=1; shift ;;
    --uninstall) MODE="uninstall"; shift ;;
    --dry-run) DRY=1; shift ;;
    -h|--help) sed -n '2,12p' "$0"; exit 0 ;;
    *) echo "unknown option: $1" >&2; exit 2 ;;
  esac
done

info() { printf '\033[1;36m[install]\033[0m %s\n' "$*"; }
run() { if [[ $DRY -eq 1 ]]; then printf '  would: %s\n' "$*"; else "$@"; fi; }

BIN="$PREFIX/bin"
APPS="$PREFIX/share/applications"
META="$PREFIX/share/metainfo"
ICONS="$PREFIX/share/icons/hicolor/scalable/apps"
PNG_ICONS="$PREFIX/share/icons/hicolor/256x256/apps"
APP_BIN="$BIN/hyprrecal-desktop"

if [[ "$MODE" == "uninstall" ]]; then
  info "removing $APP_BIN and desktop entries"
  run "${SUDO[@]}" rm -f "$APP_BIN" "$APPS/dev.hyprrecal.desktop" "$META/dev.hyprrecal.metainfo.xml" "$ICONS/dev.hyprrecal.svg" "$PNG_ICONS/dev.hyprrecal.png"
  info "kept your config and data (remove ~/.config/hyprrecal and ~/.local/share/hyprrecal yourself)"
  exit 0
fi

if [[ ! -x "$DIST/HyprRecal/HyprRecal" ]]; then
  info "no package found; building one first"
  run "$ROOT/scripts/package.sh"
fi

SRC="$DIST/HyprRecal"
[[ -x "$SRC/HyprRecal" ]] || { echo "missing $SRC/HyprRecal (run scripts/package.sh)" >&2; exit 1; }

info "installing into $PREFIX"
run "${SUDO[@]}" mkdir -p "$BIN" "$APPS" "$META" "$ICONS" "$PNG_ICONS"
run "${SUDO[@]}" install -m 755 "$SRC/HyprRecal" "$APP_BIN"
# The package's desktop file names the packaged binary; point it at the
# installed name instead of shipping two copies of the app.
DESKTOP_TMP="$(mktemp)"
sed 's|^Exec=.*|Exec=hyprrecal-desktop|' "$SRC"/*.desktop > "$DESKTOP_TMP"
run "${SUDO[@]}" install -m 644 "$DESKTOP_TMP" "$APPS/dev.hyprrecal.desktop"
rm -f "$DESKTOP_TMP"
if compgen -G "$SRC/*.metainfo.xml" > /dev/null; then
  run "${SUDO[@]}" install -m 644 "$SRC"/*.metainfo.xml "$META/dev.hyprrecal.metainfo.xml"
fi
run "${SUDO[@]}" install -m 644 "$ROOT/apps/desktop-native/icon.svg" "$ICONS/dev.hyprrecal.svg"
if [[ -f "$SRC/dev.hyprrecal.png" ]]; then
  run "${SUDO[@]}" install -m 644 "$SRC/dev.hyprrecal.png" "$PNG_ICONS/dev.hyprrecal.png"
fi

info "installed: $APP_BIN"
info "one package: the app embeds the daemon and starts it when none is running"
info "run it from your launcher or: hyprrecal-desktop"
