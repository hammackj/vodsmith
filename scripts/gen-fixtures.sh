#!/usr/bin/env bash
# Generate small synthetic test clips for automated tests.
#
#   a.mov    6 s 640x360p60 DNxHR LB, frame-code base 100000, game tone 220 Hz
#   b.mov    6 s 640x360p60 DNxHR LB, frame-code base 300000, game tone 330 Hz
#   hevc.mkv 4 s 640x360p60 HEVC + 2 AAC streams
#
# .mov clips carry 3 PCM 24-bit audio streams titled Mix, Game, Voice; Voice has
# a 50 ms 1 kHz beep at every whole second. A 20-bit frame code strip (top-left,
# W/2 x W/40, LSB first, white = 1) encodes BASE + frame number.
#
# Usage: gen-fixtures.sh [outdir]   (default: target/fixtures). Idempotent.
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
out=${1:-$root/target/fixtures}
mkdir -p "$out"

FF=(ffmpeg -hide_banner -loglevel error -y)

gen_mov() {
  local name=$1 w=$2 h=$3 dur=$4 base=$5 game_hz=$6
  local cell=$((w / 40)) sw=$((w / 2))
  local f="$out/$name.mov"
  [[ -f $f ]] && { echo "exists: $f"; return; }
  echo "generating $f (${w}x${h}@60, ${dur}s, base $base)"
  "${FF[@]}" \
    -f lavfi -i "testsrc2=size=${w}x${h}:rate=60:duration=${dur}" \
    -f lavfi -i "color=black:size=${sw}x${cell}:rate=60:duration=${dur}" \
    -f lavfi -i "aevalsrc=0.3*sin(2*PI*${game_hz}*t):s=48000:c=stereo:d=${dur}" \
    -f lavfi -i "aevalsrc=if(lt(mod(t\,1)\,0.05)\,0.5*sin(2*PI*1000*t)\,0):s=48000:c=stereo:d=${dur}" \
    -filter_complex "\
[1]format=gray,geq=lum='255*mod(floor((${base}+N)/pow(2\,floor(X/${cell})))\,2)'[s];\
[0][s]overlay=0:0,format=yuv422p[v];\
[2][3]amix=inputs=2:normalize=0[mix]" \
    -map '[v]' -map '[mix]' -map 2:a -map 3:a \
    -c:v dnxhd -profile:v dnxhr_lb -pix_fmt yuv422p \
    -c:a pcm_s24le \
    -metadata:s:a:0 title=Mix -metadata:s:a:1 title=Game -metadata:s:a:2 title=Voice \
    -metadata:s:a:0 handler_name=Mix -metadata:s:a:1 handler_name=Game -metadata:s:a:2 handler_name=Voice \
    "$f.tmp.mov"
  # ffmpeg tags DNxHR video 'AVdh', which older GStreamer (1.24 on Ubuntu
  # 24.04, as in CI) cannot map to a decoder. 'AVdn', the DNxHD tag, decodes the
  # same stream on every version; the tag is the first sample entry's type,
  # 12 bytes after the 'stsd' atom name.
  perl -0777 -pi -e 's/(stsd.{12})AVdh/${1}AVdn/s or die "no AVdh sample entry\n"' "$f.tmp.mov"
  mv "$f.tmp.mov" "$f"
}

gen_hevc() {
  local f="$out/hevc.mkv"
  [[ -f $f ]] && { echo "exists: $f"; return; }
  echo "generating $f (640x360@60, 4s, HEVC + 2 AAC)"
  "${FF[@]}" \
    -f lavfi -i "testsrc2=size=640x360:rate=60:duration=4" \
    -f lavfi -i "sine=frequency=220:sample_rate=48000:duration=4" \
    -f lavfi -i "sine=frequency=440:sample_rate=48000:duration=4" \
    -map 0:v -map 1:a -map 2:a \
    -c:v libx265 -preset ultrafast -crf 28 -pix_fmt yuv420p -x265-params log-level=error \
    -c:a aac -b:a 96k \
    -metadata:s:a:0 title=Game -metadata:s:a:1 title=Voice \
    "$f.tmp.mkv"
  mv "$f.tmp.mkv" "$f"
}

gen_mov a 640 360 6 100000 220
gen_mov b 640 360 6 300000 330
gen_hevc
