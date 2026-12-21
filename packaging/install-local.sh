#!/usr/bin/env bash
# Local installer for YouTube Studio (per-user, no sudo).
# Builds release binaries, installs them into ~/.local/bin, copies runtime resources
# into ~/.local/share/youtube-studio/app and installs the .desktop entry.
# System-level changes (systemd units, Hermes plugin) are NOT performed here.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BIN_DIR="$HOME/.local/bin"
DATA_DIR="${STUDIO_DATA_DIR:-$HOME/.local/share/youtube-studio}"
APP_DIR="$DATA_DIR/app"
DESKTOP_DIR="$HOME/.local/share/applications"

echo "==> Building release binaries (studio-daemon, youtube-studio)"
cd "$ROOT"
cargo build --release -p studio-server -p youtube-studio

echo "==> Installing binaries into $BIN_DIR"
mkdir -p "$BIN_DIR"
install -m 0755 target/release/studio-daemon "$BIN_DIR/studio-daemon"
install -m 0755 target/release/youtube-studio "$BIN_DIR/youtube-studio"

echo "==> Installing runtime resources into $APP_DIR"
mkdir -p "$APP_DIR"
rm -rf "$APP_DIR/frontend" "$APP_DIR/python" "$APP_DIR/assets" "$APP_DIR/icons"
cp -r "$ROOT/frontend" "$APP_DIR/frontend"
cp -r "$ROOT/python" "$APP_DIR/python"
cp -r "$ROOT/assets" "$APP_DIR/assets"
mkdir -p "$APP_DIR/icons"
cp "$ROOT/crates/desktop/icons/icon.png" "$APP_DIR/icons/icon.png"
cp "$ROOT/packaging/hermes-studio-bridge/README.md" "$APP_DIR/HERMES_BRIDGE_README.md" 2>/dev/null || true

echo "==> Installing desktop entry into $DESKTOP_DIR"
mkdir -p "$DESKTOP_DIR"
sed -e "s#/home/shrijan/.local/bin#$BIN_DIR#g" -e "s#/home/shrijan/.local/share/youtube-studio/app#$APP_DIR#g" \
    "$ROOT/packaging/youtube-studio.desktop" > "$DESKTOP_DIR/youtube-studio.desktop"
chmod 0644 "$DESKTOP_DIR/youtube-studio.desktop"
command -v update-desktop-database >/dev/null && update-desktop-database "$DESKTOP_DIR" >/dev/null 2>&1 || true

echo
echo "Installed:"
echo "  $BIN_DIR/studio-daemon"
echo "  $BIN_DIR/youtube-studio"
echo "  $DESKTOP_DIR/youtube-studio.desktop"
echo
echo "Start the daemon with: studio-daemon serve &   (or systemd --user, see packaging/studio-daemon.service)"
echo "Open the desktop app from your launcher ('YouTube Studio') or run: youtube-studio"
