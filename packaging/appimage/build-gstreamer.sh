#!/usr/bin/env bash
# Builds GStreamer, GES and the plugin sets VODsmith uses from the GStreamer
# monorepo into a prefix, for the AppImage. The AppImage carries its own
# GStreamer so the engine sees one known release on every distribution
# (Ubuntu 26.04's 1.28.2 loses audio after edits; 24.04's 1.24 misbehaves,
# see #47).
#
# usage: build-gstreamer.sh PREFIX [VERSION]
# Needs the packages listed in packaging/appimage/README.md (Ubuntu 24.04).
set -euo pipefail

prefix="$1"
version="${2:-1.28.9}"
work="$(mktemp -d)"

git clone --quiet --depth 1 --branch "$version" \
  https://gitlab.freedesktop.org/gstreamer/gstreamer.git "$work/gstreamer"
cd "$work/gstreamer"

# Every feature defaults to "auto" (built if its dependency is installed);
# the plugins VODsmith needs are "enabled" so a missing dependency fails the
# build instead of quietly leaving the element out.
meson setup build \
  --prefix="$prefix" --libdir=lib --buildtype=release \
  -Dgpl=enabled -Dlibav=enabled -Dges=enabled \
  -Dbase=enabled -Dgood=enabled -Dbad=enabled -Dugly=enabled \
  -Dpython=disabled -Dintrospection=disabled -Ddoc=disabled \
  -Dtests=disabled -Dexamples=disabled -Ddevtools=disabled \
  -Drtsp_server=disabled -Dgst-examples=disabled -Dlibnice=disabled \
  -Dqt5=disabled -Dqt6=disabled -Dsharp=disabled \
  -Dorc=enabled -Dtls=disabled -Dwebrtc=disabled \
  -Dgst-plugins-base:pango=enabled \
  -Dgst-plugins-base:x11=disabled -Dgst-plugins-base:gl=disabled \
  -Dgst-plugins-good:pulse=enabled -Dgst-plugins-good:jpeg=enabled \
  -Dgst-plugins-good:png=enabled -Dgst-plugins-good:isomp4=enabled \
  -Dgst-plugins-good:matroska=enabled -Dgst-plugins-good:spectrum=enabled \
  -Dgst-plugins-good:audiofx=enabled -Dgst-plugins-good:videocrop=enabled \
  -Dgst-plugins-good:alpha=enabled -Dgst-plugins-good:imagefreeze=enabled \
  -Dgst-plugins-good:qt5=disabled -Dgst-plugins-good:qt6=disabled \
  -Dgst-plugins-bad:nvcodec=enabled -Dgst-plugins-bad:va=enabled \
  -Dgst-plugins-bad:frei0r=enabled -Dgst-plugins-bad:x265=enabled \
  -Dgst-plugins-bad:webrtcdsp=enabled -Dgst-plugins-bad:soundtouch=enabled \
  -Dgst-plugins-bad:videoparsers=enabled -Dgst-plugins-bad:gl=disabled \
  -Dgst-plugins-bad:vulkan=disabled -Dgst-plugins-bad:wayland=disabled \
  -Dgst-plugins-ugly:x264=enabled
meson compile -C build
meson install -C build --quiet
echo "GStreamer $version installed in $prefix"
