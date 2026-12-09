#!/bin/bash
set -euo pipefail

cd "$(dirname "$0")/.."
profile="${1:-release}"
case "$profile" in
    release|dev) ;;
    *) echo "Usage: $0 [release|dev]" >&2; exit 2 ;;
esac

export IPHONEOS_DEPLOYMENT_TARGET=17.0
output="$PWD/apps/ios/build"
target_root="${CARGO_TARGET_DIR:-$PWD/target}"
mkdir -p "$output"
staging="$(mktemp -d "$output/engine.XXXXXXXX")"
trap 'rm -rf "$staging"' EXIT

cargo build --locked --profile "$profile" --package display-ios \
    --target aarch64-apple-ios --target aarch64-apple-ios-sim
if [[ "$profile" == dev ]]; then profile=debug; fi
xcodebuild -create-xcframework \
    -library "$target_root/aarch64-apple-ios/$profile/libdisplay_ios.a" \
    -headers "$PWD/crates/app-ios/include" \
    -library "$target_root/aarch64-apple-ios-sim/$profile/libdisplay_ios.a" \
    -headers "$PWD/crates/app-ios/include" \
    -output "$staging/LocalDisplayEngine.xcframework"
rm -rf "$output/LocalDisplayEngine.xcframework"
mv "$staging/LocalDisplayEngine.xcframework" "$output/LocalDisplayEngine.xcframework"
