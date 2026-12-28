#!/usr/bin/env bash
# Checks AppRun's plugin links with stand-ins for the image's mounts: a copy
# that runs keeps its own link whatever other copies start and exit.
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
T=$(mktemp -d)
trap 'find "$T" -delete' EXIT
export XDG_CACHE_HOME="$T/cache"
cache="$T/cache/vodsmith"
echo one > "$T/one.AppImage"
echo another > "$T/two.AppImage"

fail() { echo "FAIL: $*"; exit 1; }

# A mount: what the AppImage runtime makes at a new place for every start.
mount() {
  mkdir -p "$T/$1/usr/bin"
  cp "$here/AppRun" "$T/$1/AppRun"
  printf '#!/bin/sh\necho "$GST_PLUGIN_SYSTEM_PATH_1_0 $GST_REGISTRY_1_0"\n' > "$T/$1/usr/bin/vodsmith"
  chmod +x "$T/$1/AppRun" "$T/$1/usr/bin/vodsmith"
}
unmount() { find "$T/$1" -delete; }
# Starts the copy mounted at $1 from image $2; prints its link and registry.
start() { mount "$1"; APPIMAGE="$T/$2.AppImage" "$T/$1/AppRun"; }
link_of() { local p=${1%% *}; echo "${p%/usr/lib/gstreamer-1.0}"; }
leads_to() { [[ "$(readlink "$1")" == "$T/$2" && -e "$1/usr" ]]; }

editor=$(start editor one)
link=$(link_of "$editor")
[[ "$link" == "$cache"/appimage-* ]] || fail "no link: $editor"
leads_to "$link" editor || fail "the editor's link leads elsewhere"

# A command runs next to the editor, and exits.
cli=$(start cli one)
[[ "$(link_of "$cli")" != "$link" ]] || fail "two running copies share a link"
[[ "${cli##* }" != "${editor##* }" ]] || fail "two running copies share a registry"
leads_to "$link" editor || fail "a command took the editor's link"
unmount cli
leads_to "$link" editor || fail "a command that exited broke the editor's link"

# The next command has the paths of the last one, so nothing is rescanned.
[[ "$(start cli2 one)" == "$cli" ]] || fail "the freed link was not used again"
unmount cli2

# Copies that start at the same moment.
for i in 1 2 3 4 5 6 7 8; do mount "p$i"; done
for i in 1 2 3 4 5 6 7 8; do
  APPIMAGE="$T/one.AppImage" "$T/p$i/AppRun" > "$T/out$i" &
done
wait
[[ "$(cat "$T"/out? | sort -u | wc -l)" == 8 ]] || fail "copies started together share a link"
leads_to "$link" editor || fail "copies started together took the editor's link"
for i in 1 2 3 4 5 6 7 8; do unmount "p$i"; done

# Another image cleans up after this one, but not what still runs.
touch -h -d '10 days ago' "$cache"/appimage-*
: > "$cache/appimage-old.bin"
touch -d '10 days ago' "$cache/appimage-old.bin"
start newer two > /dev/null
leads_to "$link" editor || fail "a newer image removed a running copy's link"
[[ ! -e "$cache/appimage-old.bin" ]] || fail "an old registry was left"
[[ ! -L "$(link_of "$cli")" ]] || fail "a dead link of an older image was left"

# Without a cache it can write, the app starts all the same.
got=$(XDG_CACHE_HOME=/dev/null/no start nocache one)
[[ "$got" == "$T/nocache/usr/lib/gstreamer-1.0 "* ]] || fail "no start without a cache: $got"

echo "AppRun: ok"
