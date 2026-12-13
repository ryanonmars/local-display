#!/bin/bash
# Build the signed development app first. LaunchServices attributes Screen Recording
# to that app. The probe samples timing metadata exclusively on its own new display.
set -euo pipefail
if [[ $# -lt 1 || $# -gt 3 || -e "$1" ]]; then
    echo "Usage: $0 NEW_OUTPUT_DIRECTORY [MOTION_SECONDS=20] [REPEATS=3]" >&2
    exit 2
fi
# LaunchServices does not inherit the caller's benchmark settings.
variant="${LOCAL_DISPLAY_CAPTURE_PROBE:-baseline}"
case "$variant" in
    baseline|interactive|unthrottled|depth5) ;;
    *) echo "Unknown LOCAL_DISPLAY_CAPTURE_PROBE configuration: $variant" >&2; exit 2 ;;
esac
seconds="${2:-20}"
repeats="${3:-3}"
if ! [[ "$seconds" =~ ^[1-9][0-9]{0,2}$ && "$repeats" =~ ^[1-9][0-9]?$ ]] ||
        (( seconds < 5 || seconds > 120 || repeats > 10 )); then
    echo "Use 5–120 seconds of motion and 1–10 repetitions." >&2
    exit 2
fi
root="$(cd "$(dirname "$0")/../../.." && pwd)"
app="$root/target/dev/Local Display Dev.app"
inspect="$root/target/debug/macos-probe"
if [[ ! -d "$app" || ! -x "$inspect" ]]; then
    echo "Build the development bundle with scripts/build-macos-dev-app.sh first." >&2
    exit 1
fi
mkdir -p "$1"
output="$(cd "$1" && pwd)"
sw_vers > "$output/machine.txt"
sysctl -n machdep.cpu.brand_string >> "$output/machine.txt"
for ((repeat=1; repeat<=repeats; repeat++)); do
    for mode in '1280 720' '1920 1080' '2560 1440'; do
        read -r width height <<< "$mode"
        prefix="$output/${height}p-run${repeat}"
        /usr/bin/open -n -g -a "$app" --stdout "$prefix.log" --stderr "$prefix.err" \
            --env "LOCAL_DISPLAY_CAPTURE_PROBE=$variant" --args --bench-capture "$width" "$height" "$seconds"
        deadline=$((SECONDS + 20))
        id=""
        until [[ -n "$id" ]]; do
            if [[ -s "$prefix.log" ]]; then
                id="$(sed -n 's/^capture display=\([0-9][0-9]*\) .*/\1/p' "$prefix.log")"
            fi
            if (( SECONDS >= deadline )); then
                cat "$prefix.err" >&2
                echo "Capture did not start." >&2
                exit 1
            fi
            sleep 0.1
        done
        # A fresh process avoids CoreGraphics' per-process mode cache.
        "$inspect" inspect-display "$id" > "$prefix.topology"
        deadline=$((SECONDS + seconds + 30))
        until grep -q "^capture display_removed=$id status=0$" "$prefix.log"; do
            if grep -Eq "^capture display_removed=$id status=[1-9]" "$prefix.log" || (( SECONDS >= deadline )); then
                cat "$prefix.log" "$prefix.err" >&2
                exit 1
            fi
            sleep 0.25
        done
        cat "$prefix.topology" "$prefix.log"
    done
done
