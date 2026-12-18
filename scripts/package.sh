#!/usr/bin/env bash
# Package HyprRecal as one installable app (Rust-native GUI + embedded daemon).
#
# Usage:
#   ./scripts/package.sh                 # Linux tar.gz + app directory in dist/
#   ./scripts/package.sh --format deb   # forwarded to nsh package
#   ./scripts/package.sh --target tui   # any nsh package target
#
# Requires the NSH CLI (`nsh`) on PATH.

set -Eeuo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
APP="$ROOT/apps/desktop-native"
DIST="$ROOT/dist"
TARGET="linux"
FORMAT_ARGS=()

while [[ $# -gt 0 ]]; do
  case "$1" in
    --target) TARGET="${2:-}"; shift 2 ;;
    --target=*) TARGET="${1#*=}"; shift ;;
    --format) FORMAT_ARGS=(--format "${2:-}"); shift 2 ;;
    --format=*) FORMAT_ARGS=(--format "${1#*=}"); shift ;;
    -h|--help) sed -n '2,10p' "$0"; exit 0 ;;
    *) echo "unknown option: $1" >&2; exit 2 ;;
  esac
done

command -v nsh >/dev/null || { echo "nsh not found in PATH" >&2; exit 1; }

info() { printf '\033[1;36m[package]\033[0m %s\n' "$*"; }

mkdir -p "$DIST"
info "packaging apps/desktop-native for $TARGET..."
cd "$APP"
nsh package --target "$TARGET" --out "$DIST" --icon "$APP/icon.svg" "${FORMAT_ARGS[@]}"

info "artifacts:"
find "$DIST" -maxdepth 1 -mindepth 1 -printf '  %f\n' | sort
