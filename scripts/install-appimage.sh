#!/usr/bin/env bash
# Installs the newest VODsmith AppImage release as
# ~/Applications/VODsmith.AppImage, with a launcher in the applications menu
# and on the desktop. After that the app updates itself (Settings > Updates).
# Re-running this script fetches the newest release again.
#
# usage: install-appimage.sh [--cuda]          (--cuda: GPU transcription)
#        install-appimage.sh FILE.AppImage     (install a local file instead)
set -euo pipefail

suffix=
if [[ "${1:-}" == --cuda ]]; then
  suffix=-cuda
  shift
fi

root="$(cd "$(dirname "$0")/.." && pwd)"
dest_dir="${VODSMITH_APPIMAGE_DIR:-$HOME/Applications}"
dest="$dest_dir/VODsmith.AppImage"
mkdir -p "$dest_dir"
part="$(mktemp -p "$dest_dir" .VODsmith-install.XXXXXX)"
trap 'rm -f "$part" "$part.sha256"' EXIT

if [[ $# -gt 0 ]]; then
  cp "$1" "$part"
else
  api=https://api.github.com/repos/hammackj/vodsmith/releases/latest
  urls="$(curl -fsSL -H 'Accept: application/vnd.github+json' "$api" |
    SUFFIX="$suffix" python3 -c 'import json,os,sys
end = "-x86_64" + os.environ["SUFFIX"] + ".AppImage"
for a in json.load(sys.stdin)["assets"]:
    n = a["name"]
    if n.startswith("VODsmith-") and (n.endswith(end) or n.endswith(end + ".sha256")):
        print(a["browser_download_url"])')"
  image_url="$(grep 'AppImage$' <<<"$urls")"
  sum_url="$(grep 'sha256$' <<<"$urls")"
  [[ -n "$image_url" && -n "$sum_url" ]] || { echo "no AppImage on the latest release" >&2; exit 1; }
  echo "downloading $image_url"
  curl -fL --progress-bar -o "$part" "$image_url"
  curl -fsSL -o "$part.sha256" "$sum_url"
  want="$(cut -d' ' -f1 "$part.sha256")"
  have="$(sha256sum "$part" | cut -d' ' -f1)"
  [[ "$want" == "$have" ]] || { echo "checksum mismatch: want $want, got $have" >&2; exit 1; }
fi

chmod 755 "$part"
mv -f "$part" "$dest"
echo "installed: $dest ($("$dest" --version 2>/dev/null || echo "version unknown"))"
"$root/scripts/install-desktop.sh" "$dest"
