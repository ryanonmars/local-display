#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/.."
root="$PWD"
target="$root/target"
app="$target/dev/Local Display.app"

cargo build --locked --target-dir "$target" -p display-desktop -p display-platform-macos
mkdir -p "$app/Contents/MacOS"

cat > "$app/Contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleExecutable</key><string>display-desktop</string>
    <key>CFBundleIdentifier</key><string>local.localdisplay.development</string>
    <key>CFBundleName</key><string>Local Display</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleShortVersionString</key><string>0.1.0</string>
    <key>CFBundleVersion</key><string>1</string>
    <key>LSMinimumSystemVersion</key><string>12.3</string>
    <key>NSScreenCaptureUsageDescription</key>
    <string>Send the display you choose to your paired receiver.</string>
    <key>NSLocalNetworkUsageDescription</key>
    <string>Find and connect directly to your paired display on the local network.</string>
</dict>
</plist>
PLIST

install -m 0755 "$target/debug/display-desktop" "$app/Contents/MacOS/display-desktop"
codesign --force --sign - "$app"
codesign --verify --strict "$app"
printf '%s\n' "$app"
