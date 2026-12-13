#!/bin/bash
# Build with LOCAL_DISPLAY_BUILD_ENCODER_TRIAL=1 scripts/build-macos-dev-app.sh
# to include encode variants. No sockets or peers in any arm.
# LOCAL_DISPLAY_CAPTURE_TAGS=0 is the explicit no-pixel-readback control.
set -euo pipefail
umask 077
if [[ $# -lt 1 || $# -gt 5 || $# -eq 4 || -e "$1" ]]; then
  echo "usage: $0 NEW_DIRECTORY [ARMS [SECONDS [WIDTH HEIGHT]]]" >&2
  exit 2
fi
arms=${2:-source,baseline,short,short,baseline,source}
seconds=${3:-12}
tags=${LOCAL_DISPLAY_CAPTURE_TAGS:-1}
width=${4:-1920}
height=${5:-1080}
arm="(source|baseline|short|short-depth2|depth2|depth5|interactive|bgra|unthrottled|retain|encode|encode-short|encode-short-depth5)"
if ! [[ "$tags" =~ ^[01]$ && "$arms" =~ ^$arm(,$arm)*$ &&
        "$seconds" =~ ^[1-9][0-9]{0,2}$ && "$width" =~ ^[0-9]{4}$ && "$height" =~ ^[0-9]{3,4}$ ]]; then
  echo "invalid capture matrix" >&2
  exit 2
fi
IFS=, read -ra phases <<< "$arms"
n=${#phases[@]}
if (( n > 10 || seconds < 5 || seconds > 120 || n * seconds > 180 )); then
  echo "Use up to ten phases of 5-120 seconds, 180 seconds total." >&2
  exit 2
fi
mkdir -p "$1"
out=$(cd "$1" && pwd)
here=$(cd "$(dirname "$0")" && pwd)
cd "$here/../../.."
app="$PWD/target/dev/Local Display Dev.app"
codesign --verify --strict "$app"
clang -O2 -Wall -Wextra -Werror -fobjc-arc -framework AppKit -framework Metal -framework QuartzCore \
  "$here/tagged-motion.m" -o "$out/tagged-motion"
# LaunchServices attributes screen-recording permission to the signed app.
# Only read the tag on its own leased secondary display.
/usr/bin/open -n -g -a "$app" --stdout "$out/cap" --stderr "$out/err" \
  --env "LOCAL_DISPLAY_CAPTURE_MATRIX=$arms" --env "LOCAL_DISPLAY_CAPTURE_TAGS=$tags" \
  --args --bench-capture "$width" "$height" "$seconds"
deadline=$((SECONDS+20))
until [[ -s "$out/cap" ]] && grep -q '^capture display=' "$out/cap"; do
  (( SECONDS < deadline )) || { echo "capture did not start, see $out/err" >&2; exit 1; }
  sleep .1
done
id=$(sed -n 's/^capture display=\([0-9]*\) .*/\1/p' "$out/cap")
target/debug/macos-probe inspect-display "$id" >"$out/mode"
grep -q "${width}x${height} at 60 Hz, mirror=no" "$out/mode" || { cat "$out/mode" >&2; exit 1; }
duration=$((n*(seconds+3)+15))
"$out/tagged-motion" "$id" "$duration" >"$out/source" 2>"$out/source.err"
deadline=$((SECONDS+10))
until grep -q "^capture display_removed=$id status=0" "$out/cap"; do
  (( SECONDS < deadline )) || { echo "unconfirmed cleanup or failed arm, see $out" >&2; exit 1; }
  sleep .2
done
options=(--expect "$arms")
if [[ $tags == 0 ]]; then options+=(--untagged); fi
python3 "$here/capture_matrix.py" "$out" "${options[@]}" >"$out/summary.csv"
echo "Results in $out/summary.csv"
