#!/usr/bin/env bash
# Generate the reproducible, synthetic H.264 clips shipped with the receiver probe.
set -euo pipefail

if [[ $# != 1 ]]; then
    printf 'Usage: %s OUTPUT_DIRECTORY\n' "$0" >&2
    exit 2
fi

mkdir -p -- "$1"
generate_clip() {
    local resolution="$1" rate="$2" mode="$3"
    ffmpeg -nostdin -hide_banner -loglevel error -n \
        -f lavfi -i "testsrc2=size=$resolution:rate=60,drawgrid=width=48:height=32:thickness=1:color=white@0.25" \
        -frames:v 360 -c:v libx264 -preset veryfast -tune zerolatency \
        -b:v "$rate" -maxrate "$rate" -bufsize "$rate" -pix_fmt yuv420p \
        -x264-params 'aud=1:repeat-headers=1:keyint=60:min-keyint=60:scenecut=0:bframes=0' \
        -an -f h264 "$4/$mode.h264"
}

generate_clip 1280x720 8M 720p60 "$1"
generate_clip 1920x1080 14M 1080p60 "$1"
generate_clip 2560x1440 24M 1440p60 "$1"
