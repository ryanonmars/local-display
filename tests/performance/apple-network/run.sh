#!/usr/bin/env bash
# Builds locally and measures authenticated media delivery at 60 deadlines/s.
# BENCH_SUITE=rates: flat 8/24/44 Mbps, then reverse.
# BENCH_SUITE=bursts: matched 44 Mbps flat/large/large/flat (one ~717 kB frame/s).
# BENCH_SUITE=cursor: two burst trials with independent 120 Hz synthetic updates.
# Both reports and the temporary public-certificate exchange are under target/.
# Requires Xcode, xcodegen, an unlocked paired development device, its local
# network permission, and rustup target add aarch64-apple-ios.
set -euo pipefail
if [[ $# != 2 || -z ${DEVELOPMENT_TEAM:-} ]]; then
    echo "Usage: DEVELOPMENT_TEAM=TEAM $0 PHYSICAL_DEVICE_UDID MAC_WIFI_IPV4" >&2
    exit 2
fi
suite=${BENCH_SUITE:-rates}
case "$suite" in rates|bursts|cursor) ;; *) echo "BENCH_SUITE must be rates, bursts or cursor" >&2; exit 2 ;; esac
device=$1
address="$2:${BENCH_PORT:-46158}"
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../../.." && pwd)
cd "$root"
bundle=com.ryanpoelker.localdisplay.networkbench
build="$root/target/performance/apple-network"
target_dir="${CARGO_TARGET_DIR:-$root/target}"
mkdir -p "$build"
target_dir=$(cd "$target_dir" && pwd)
bundle_dir="$build/DerivedData/Build/Products/Release-iphoneos/PhoneNetworkBench.app"
export IPHONEOS_DEPLOYMENT_TARGET=17.0
cargo build --release --locked -p display-transport --features media-probe --example phone-network-bench
cargo build --release --locked -p display-transport --features media-probe --target aarch64-apple-ios --example phone-network-bench-ios
xcodegen generate --spec "$here/project.yml" >&2
xcodebuild -quiet -project "$here/PhoneNetworkBench.xcodeproj" -scheme PhoneNetworkBench \
    -destination 'generic/platform=iOS' -configuration Release -derivedDataPath "$build/DerivedData" \
    NETWORK_BENCH_LIBRARY="$target_dir/aarch64-apple-ios/release/examples/libphone_network_bench_ios.a" \
    DEVELOPMENT_TEAM="$DEVELOPMENT_TEAM" CODE_SIGN_STYLE=Automatic build >&2
xcrun devicectl device install app --device "$device" "$bundle_dir" >&2
if [[ ${BENCH_INSTALL_ONLY:-0} == 1 ]]; then exit; fi

tag=$(uuidgen)
run="$build/$tag"
mkdir -m 700 "$run" "$run/exchange"
phone_pid=
host_pid=
cleanup() {
    if [[ -n $phone_pid ]]; then kill "$phone_pid" 2>/dev/null || true; fi
    if [[ -n $host_pid ]]; then kill "$host_pid" 2>/dev/null || true; fi
    rm -rf -- "$run/exchange"
}
trap cleanup EXIT
wait_file() {
    local file="$1" pid="$2"
    for ((attempt=0; attempt<80; attempt++)); do
        if [[ -s $file ]]; then return; fi
        kill -0 "$pid" || return 1
        sleep .25
    done
    echo "Timed out waiting for $file" >&2
    return 1
}
"$target_dir/release/examples/phone-network-bench" "$run/exchange" "$address" "$suite" > "$run/host.log" 2>&1 &
host_pid=$!
wait_file "$run/exchange/host.der" "$host_pid"
container=(--device "$device" --domain-type appDataContainer --domain-identifier "$bundle" --timeout 6)
xcrun devicectl device copy to "${container[@]}" --source "$run/exchange" --destination "Documents/$tag" >&2
echo "Allow Local Network on the iPhone if prompted. Reports: $run"
xcrun devicectl device process launch --device "$device" --terminate-existing --console --timeout 320 \
    "$bundle" -- --run "$tag" "$address" "$suite" > "$run/phone.log" 2>&1 &
phone_pid=$!
for ((attempt=0; attempt<60; attempt++)); do
    kill -0 "$phone_pid" || { cat "$run/phone.log" >&2; exit 1; }
    if xcrun devicectl device copy from "${container[@]}" --source "Documents/$tag/phone.der" \
        --destination "$run/exchange/download.tmp" >/dev/null 2>&1; then
        mv "$run/exchange/download.tmp" "$run/exchange/phone.der"
        break
    fi
    sleep .5
done
wait_file "$run/exchange/ready" "$host_pid"
xcrun devicectl device copy to "${container[@]}" --source "$run/exchange/ready" --destination "Documents/$tag/ready" >&2
wait "$phone_pid" || { cat "$run/phone.log" >&2; exit 1; }
phone_pid=
wait "$host_pid" || { cat "$run/host.log" >&2; exit 1; }
host_pid=
grep -Fq 'Transport suite exit 0' "$run/phone.log"
cat "$run/host.log" "$run/phone.log"
