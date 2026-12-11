#!/bin/bash
# Temporarily foreground a small native window under the pointer. The fixture
# hides and restores its custom cursor. Stay on the built-in monitor.
set -euo pipefail
cd "$(dirname "$0")/../../.."
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
app="$work/Cursor Source Probe.app"
mkdir -p "$app/Contents/MacOS"
cat > "$app/Contents/Info.plist" <<'PLIST'
<?xml version="1.0"?>
<plist version="1.0"><dict>
<key>CFBundleExecutable</key><string>cursor-source</string>
<key>CFBundleIdentifier</key><string>local.localdisplay.benchmark.cursorsource</string>
<key>CFBundleName</key><string>Cursor Source Probe</string>
<key>CFBundlePackageType</key><string>APPL</string>
</dict></plist>
PLIST
xcrun clang -fobjc-arc -O2 -framework AppKit -framework CoreGraphics \
    tests/performance/macos/cursor-source.m crates/platform-macos/native/cursor.m \
    -o "$app/Contents/MacOS/cursor-source"
open -n -W --stdout "$work/result" --stderr "$work/errors" "$app"
cat "$work/result"
if ! grep -qx 'Cross-process cursor checks passed.' "$work/result"; then
    cat "$work/errors" >&2
    exit 1
fi
