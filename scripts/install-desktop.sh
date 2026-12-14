#!/usr/bin/env bash
# Installs a desktop launcher for the release build: icons in the hicolor
# theme, vodsmith.desktop in the applications menu and on the desktop.
# The launcher runs target/release/vodsmith from this checkout, so rebuild
# (see README) to update the app, or the program given as the first
# argument (scripts/install-appimage.sh passes the AppImage). Re-running
# this script is safe.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
bin="$(realpath "${1:-$root/target/release/vodsmith}")"
svg="$root/crates/vodsmith-app/assets/icon/vodsmith.svg"
data="${XDG_DATA_HOME:-$HOME/.local/share}"
desktop_dir="$(xdg-user-dir DESKTOP 2>/dev/null || echo "$HOME/Desktop")"

if [[ ! -x "$bin" ]]; then
  echo "no program at $bin; build it first (cargo build --release)" >&2
  exit 1
fi

# The app was called Cutline before: take down its launcher and icons, so
# the menu does not show both.
rm -f "$data/applications/cutline.desktop" "$desktop_dir/cutline.desktop" \
  "$data/icons/hicolor/scalable/apps/cutline.svg" \
  "$data"/icons/hicolor/*/apps/cutline.png

for size in 16 24 32 48 64 128 256 512; do
  dir="$data/icons/hicolor/${size}x${size}/apps"
  mkdir -p "$dir"
  rsvg-convert -w "$size" -h "$size" "$svg" -o "$dir/vodsmith.png"
done
mkdir -p "$data/icons/hicolor/scalable/apps"
cp "$svg" "$data/icons/hicolor/scalable/apps/vodsmith.svg"

entry="$(mktemp)"
cat > "$entry" <<EOF
[Desktop Entry]
Type=Application
Name=VODsmith
GenericName=Video Editor
Comment=Edit gameplay videos for YouTube
Exec="$bin"
TryExec=$bin
Icon=vodsmith
Terminal=false
Categories=AudioVideo;Video;AudioVideoEditing;
StartupWMClass=vodsmith
EOF

mkdir -p "$data/applications"
install -m 644 "$entry" "$data/applications/vodsmith.desktop"
if [[ -d "$desktop_dir" ]]; then
  # KDE and GNOME only launch desktop-folder entries that are executable.
  install -m 755 "$entry" "$desktop_dir/vodsmith.desktop"
  gio set "$desktop_dir/vodsmith.desktop" metadata::trusted true 2>/dev/null || true
fi
rm -f "$entry"

update-desktop-database "$data/applications" 2>/dev/null || true
gtk-update-icon-cache -q -t "$data/icons/hicolor" 2>/dev/null || true
command -v kbuildsycoca6 >/dev/null && kbuildsycoca6 --noincremental >/dev/null 2>&1 || true
# KDE keeps icons cached in running programs (the desktop, the menu): tell
# them the icon theme changed so a new icon shows without logging out.
if command -v dbus-send >/dev/null; then
  for group in 0 1 2 3 4 5; do
    dbus-send --session --type=signal /KIconLoader org.kde.KIconLoader.iconChanged "int32:$group" 2>/dev/null || true
  done
fi

echo "installed: $data/applications/vodsmith.desktop"
[[ -d "$desktop_dir" ]] && echo "installed: $desktop_dir/vodsmith.desktop"
