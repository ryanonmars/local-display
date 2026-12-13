#!/usr/bin/env bash
# Run from an unlocked graphical session, with other benchmarks stopped.
# Mac: ./run.sh mac FIXTURE_DIR
# Physical iPhone: DEVELOPMENT_TEAM=TEAM ./run.sh DEVICE_UDID FIXTURE_DIR
# Set BENCH_SECONDS to change sample duration or BENCH_PAIRED_ARRIVALS=1
# to test short bursts in presentation stages.
# Set BENCH_HEIGHTS or BENCH_STAGES to run selected trials, e.g. BENCH_STAGES=surface.
# For the surface stage, set BENCH_CURSOR_OVERLAY=1, BENCH_TWO_DRAWABLES=1,
# or BENCH_IMMEDIATE_DRAW=1 for isolated A/B trials. BENCH_REFRESH=60 or
# 120 holds a display link for the probe. BENCH_REFRESH=motion exercises
# the idle-expiring path instead. Input is always 60 Hz.
# Generate the three synthetic fixtures with scripts/build-receiver-bench-fixtures.sh.
# ios uses a separate development-only application and existing provisioning.
set -euo pipefail
if [[ $# != 2 ]]; then
    echo "Usage: $0 mac|DEVICE_UDID FIXTURE_DIR" >&2
    exit 2
fi

device=$1
fixtures=$(cd "$2" && pwd)
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../../.." && pwd)
project="$here/ReceiverBench.xcodeproj"
build="$root/target/performance/apple-receiver-$device"
bundle=com.ryanpoelker.localdisplay.receiverbench
for height in 720 1080 1440; do
    [[ -s "$fixtures/${height}p60.h264" ]] || { echo "Missing ${height}p60.h264 fixture" >&2; exit 2; }
done

xcodegen generate --spec "$here/project.yml" >&2
build_args=(-quiet -project "$project" -configuration Release -derivedDataPath "$build")
if [[ $device == mac ]]; then
    xcodebuild "${build_args[@]}" -scheme MacReceiverBench -destination 'platform=macOS' CODE_SIGNING_ALLOWED=NO build >&2
else
    : "${DEVELOPMENT_TEAM:?Set the Apple development team for local signing}"
    xcodebuild "${build_args[@]}" -scheme PhoneReceiverBench -destination 'generic/platform=iOS' \
        DEVELOPMENT_TEAM="$DEVELOPMENT_TEAM" CODE_SIGN_STYLE=Automatic build >&2
    xcrun devicectl device install app --device "$device" \
        "$build/Build/Products/Release-iphoneos/PhoneReceiverBench.app" >&2
    for height in 720 1080 1440; do
        clip="${height}p60.h264"
        xcrun devicectl device copy to --device "$device" --domain-type appDataContainer \
            --domain-identifier "$bundle" --source "$fixtures/$clip" --destination "Documents/$clip" >&2
    done
fi

default_heights="720 1080 1440"
default_stages="decode present"
if [[ $device != mac ]]; then default_stages+=" surface"; fi
read -r -a heights <<< "${BENCH_HEIGHTS:-$default_heights}"
read -r -a stages <<< "${BENCH_STAGES:-$default_stages}"
seconds="${BENCH_SECONDS:-10}"
if [[ ! $seconds =~ ^[1-9][0-9]*$ ]] || (( seconds < 5 || seconds > 120 )); then
    echo "BENCH_SECONDS must be an integer between 5 and 120" >&2
    exit 2
fi
for height in "${heights[@]}"; do
    for stage in "${stages[@]}"; do
        if [[ $device == mac ]]; then
            "$build/Build/Products/Release/MacReceiverBench.app/Contents/MacOS/MacReceiverBench" \
                --fixtures "$fixtures" --height "$height" --stage "$stage" --seconds "$seconds"
        else
            flags=(--stage "$stage" --height "$height" --seconds "$seconds" --exit-after-report)
            if [[ $stage == present && -n "${BENCH_DRAWABLE_HEIGHT:-}" ]]; then
                flags+=(--drawable-height "$BENCH_DRAWABLE_HEIGHT")
            fi
            if [[ $stage != decode && ${BENCH_PAIRED_ARRIVALS:-0} == 1 ]]; then
                flags+=(--paired-arrivals)
            fi
            if [[ $stage == surface ]]; then
                [[ ${BENCH_CURSOR_OVERLAY:-0} == 1 ]] && flags+=(--cursor-overlay)
                [[ ${BENCH_TWO_DRAWABLES:-0} == 1 ]] && flags+=(--two-drawables)
                [[ ${BENCH_IMMEDIATE_DRAW:-0} == 1 ]] && flags+=(--immediate-draw)
                case "${BENCH_REFRESH:-default}" in
                    default) ;;
                    60) flags+=(--probe-refresh) ;;
                    120) flags+=(--probe-refresh --high-refresh) ;;
                    motion)
                        if [[ ${BENCH_IMMEDIATE_DRAW:-0} == 1 ]]; then
                            echo "Motion controls immediate drawing itself" >&2
                            exit 2
                        fi
                        flags+=(--fresh-drawables)
                        ;;
                    *) echo "BENCH_REFRESH must be default, 60, 120 or motion" >&2; exit 2 ;;
                esac
            fi
            xcrun devicectl device process launch --timeout "$((seconds + 35))" --device "$device" --terminate-existing \
                --console "$bundle" -- "${flags[@]}"
        fi
    done
done
