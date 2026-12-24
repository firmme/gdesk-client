#!/bin/sh
# No network, account, screenshot, audible playback, or remote desktop used.
# ffmpeg/ffprobe are fixture generators only, never app dependencies.
set -eu
here="$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)"
tmp="$(mktemp -d -t gdesk-media-replay)"
trap 'rm -rf "$tmp"' EXIT INT TERM
for tool in ffmpeg ffprobe swiftc; do command -v "$tool" >/dev/null || { echo "missing $tool" >&2; exit 2; }; done
for spec in '1920x1080:120:wide' '540x960:3:tall'; do
  size="${spec%%:*}"; rest="${spec#*:}"; count="${rest%%:*}"; name="${rest#*:}"
  ffmpeg -hide_banner -loglevel error -f lavfi -i "testsrc2=size=$size:rate=60" \
    -frames:v "$count" -threads 3 -c:v libx264 -pix_fmt yuv420p -preset ultrafast \
    -tune zerolatency -x264-params 'aud=1:repeat-headers=1:bframes=0:scenecut=0:keyint=60' -f h264 "$tmp/$name.h264"
  ffprobe -v error -f h264 -show_packets -select_streams v \
    -show_entries packet=pos,size -of json "$tmp/$name.h264" > "$tmp/$name.json"
done
cp "$here/MediaReplay.swift.fixture" "$tmp/MediaReplay.swift"
swiftc -O -swift-version 6 "$here"/../../GDesk/Media/*.swift "$tmp/MediaReplay.swift" -o "$tmp/check"
"$tmp/check" "$tmp"
