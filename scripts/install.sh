#!/usr/bin/env bash
# Install hyprrecal (NOT IMPLEMENTED YET).
#
# This is intentionally a placeholder. Mainstream release installation is
# planned for after the daemon + Tauri GUI are feature-complete.
#
# Future responsibilities:
#   - detect distro/package manager (Arch/pacman, Debian/apt, Fedora/dnf)
#   - install prebuilt release artifacts from GitHub Releases, verified by
#     SHA256 + signing key, never unpinned curl|sh
#   - install daemon binary to /usr/bin (or ~/.local/bin for user installs)
#   - install desktop entries and icons for the Tauri app
#   - install a systemd --user unit (hyprrecal-daemon.service) and enable it
#   - create default config in ~/.config/hyprrecal/config.json without
#     overwriting user edits; migration on version bump
#   - support --user, --system, --prefix, --uninstall, --version, --dry-run
#   - verify Hyprland socket access and screenshot backend (grim) at install
#
# Until then, use scripts/dev.sh for development builds.

set -Eeuo pipefail

echo "install.sh: not implemented yet; use scripts/dev.sh for development" >&2
echo "See comments in this file for the planned mainstream installer." >&2
exit 1
