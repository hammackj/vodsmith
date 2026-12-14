#!/usr/bin/env bash
# Builds the VODsmith AppImage: the release binary, the GStreamer built by
# build-gstreamer.sh, frei0r, ffmpeg and ffprobe, and every library they
# need. Run on Ubuntu 24.04 (its glibc is the oldest the AppImage runs on).
#
# usage: build-appimage.sh GST_PREFIX OUT_DIR
# Env: VODSMITH_FLAVOR: "cpu" (default) or "cuda". The cuda image
#      transcribes on the GPU and needs the host's CUDA 13 runtime
#      (libcudart, libcublas), which it does not carry.
#      TOOLS_DIR (default: a temporary folder) where linuxdeploy and
#      appimagetool are downloaded.
set -euo pipefail

gst="$1"
out="$2"
here="$(cd "$(dirname "$0")" && pwd)"
root="$(cd "$here/../.." && pwd)"
flavor="${VODSMITH_FLAVOR:-cpu}"
case "$flavor" in
  cpu) features=transcribe,nox,eq-logs suffix= ;;
  cuda) features=transcribe-cuda,nox,eq-logs suffix=-cuda ;;
  *) echo "unknown flavor $flavor" >&2; exit 2 ;;
esac
tools="${TOOLS_DIR:-$(mktemp -d)}"
version="$(cargo metadata --no-deps --format-version 1 --manifest-path "$root/Cargo.toml" |
  python3 -c 'import json,sys; print(next(p["version"] for p in json.load(sys.stdin)["packages"] if p["name"] == "vodsmith-app"))')"
name="VODsmith-$version-x86_64$suffix.AppImage"
# AppImageUpdate and the app's own updater look for the newest release's
# .zsync and AppImage of the same flavor by this pattern.
update_info="gh-releases-zsync|hammackj|vodsmith|latest|VODsmith-*-x86_64$suffix.AppImage.zsync"

export PKG_CONFIG_PATH="$gst/lib/pkgconfig${PKG_CONFIG_PATH:+:$PKG_CONFIG_PATH}"
export LD_LIBRARY_PATH="$gst/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
# whisper.cpp: the generic x86-64 build (AVX2), not one tuned to the CPU
# that happens to build it.
export GGML_NATIVE=OFF
# The cuda image: kernels for Turing to Blackwell (RTX 20 to 50 series).
[[ "$flavor" == cuda ]] && export CMAKE_CUDA_ARCHITECTURES="${CMAKE_CUDA_ARCHITECTURES:-75;86;89;120}"

cargo build --release --locked -p vodsmith-app --features "$features" \
  --manifest-path "$root/Cargo.toml"
bin="$root/target/release/vodsmith"

fetch() {
  [[ -x "$tools/$1" ]] || { curl -fsSL -o "$tools/$1" "$2"; chmod +x "$tools/$1"; }
}
mkdir -p "$tools"
fetch linuxdeploy https://github.com/linuxdeploy/linuxdeploy/releases/download/continuous/linuxdeploy-x86_64.AppImage
fetch appimagetool https://github.com/AppImage/appimagetool/releases/download/continuous/appimagetool-x86_64.AppImage
# The tools are AppImages themselves; CI runners have no FUSE.
export APPIMAGE_EXTRACT_AND_RUN=1

app="$(mktemp -d)/AppDir"
mkdir -p "$app/usr/lib/gstreamer-1.0" "$app/usr/libexec/gstreamer-1.0" \
  "$app/usr/lib/frei0r-1" "$app/usr/share/metainfo"
cp "$gst"/lib/gstreamer-1.0/*.so "$app/usr/lib/gstreamer-1.0/"
cp "$gst/libexec/gstreamer-1.0/gst-plugin-scanner" "$app/usr/libexec/gstreamer-1.0/"
frei0r="$(pkg-config --variable=libdir frei0r 2>/dev/null || true)/frei0r-1"
[[ -d "$frei0r" ]] || frei0r=/usr/lib/frei0r-1
cp "$frei0r"/*.so "$app/usr/lib/frei0r-1/"
cp "$here/vodsmith.appdata.xml" "$app/usr/share/metainfo/"

"$tools/linuxdeploy" --appdir "$app" \
  -e "$bin" -e "$(command -v ffmpeg)" -e "$(command -v ffprobe)" \
  -e "$gst/bin/gst-launch-1.0" -e "$gst/bin/gst-inspect-1.0" \
  --deploy-deps-only "$app/usr/lib/gstreamer-1.0" \
  --deploy-deps-only "$app/usr/libexec/gstreamer-1.0" \
  --deploy-deps-only "$app/usr/lib/frei0r-1" \
  -d "$here/vodsmith.desktop" \
  -i "$root/crates/vodsmith-app/assets/icon/vodsmith.svg" \
  -i "$root/crates/vodsmith-app/assets/icon/vodsmith-256.png" \
  --custom-apprun "$here/AppRun" \
  --exclude-library 'libcuda.so*' --exclude-library 'libcudart.so*' \
  --exclude-library 'libcublas.so*' --exclude-library 'libcublasLt.so*' \
  --exclude-library 'libnvidia-*' 

mkdir -p "$out"
(cd "$out" && ARCH=x86_64 "$tools/appimagetool" --no-appstream -u "$update_info" "$app" "$name")
(cd "$out" && sha256sum "$name" > "$name.sha256")
echo "$out/$name"
