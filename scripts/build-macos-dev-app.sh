#!/usr/bin/env bash
set -euo pipefail

cd "$(dirname "$0")/.."
root="$PWD"
target="$root/target"
dev="$target/dev"
app="$dev/Local Display.app"
requested_identity="${LOCAL_DISPLAY_CODESIGN_IDENTITY:--}"
identity="-"

if [[ "${1:-}" != '--with-bundle-lock' ]]; then
    mkdir -p "$dev"
    exec /usr/bin/lockf -k "$dev/.local-display.lock" "$root/scripts/build-macos-dev-app.sh" --with-bundle-lock
fi

# A missing shell variable must not silently replace a signed installation
# with an ad-hoc build. Keep intentional first-time ad-hoc builds available.
if [[ -z "${LOCAL_DISPLAY_CODESIGN_IDENTITY:-}" && -d "$app" ]] &&
   /usr/bin/codesign --verify --strict -R='anchor apple generic' "$app" 2>/dev/null; then
    printf '%s\n' 'Refusing to replace the Apple-signed app with ad-hoc code. Set LOCAL_DISPLAY_CODESIGN_IDENTITY to the original signing identity.' >&2
    exit 1
fi

if [[ "$requested_identity" != '-' ]]; then
    if ! identity="$(/usr/bin/security find-identity -v -p codesigning |
        /usr/bin/awk -v requested="$requested_identity" '
            /"(Apple Development|Developer ID Application): / {
                name = $0
                sub(/^[^"]*"/, "", name)
                sub(/".*$/, "", name)
                if ($2 == toupper(requested) || name == requested) {
                    identity = $2
                    matches++
                }
            }
            END {
                if (matches != 1) exit 1
                print identity
            }')"; then
        printf '%s\n' 'Set LOCAL_DISPLAY_CODESIGN_IDENTITY to the exact name or SHA-1 of one valid Apple Development or Developer ID Application identity.' >&2
        exit 1
    fi
fi

cargo build --locked --target-dir "$target" -p display-desktop -p display-platform-macos
source="$target/debug/display-desktop"
if ! /usr/bin/xcrun dwarfdump --uuid "$source" | grep -q '^UUID: '; then
    printf '%s\n' 'Missing executable UUID. macOS cannot reliably attribute Local Network access.' >&2
    exit 1
fi
source_digest="$(shasum -a 256 "$source")"
source_digest="${source_digest%% *}"
staging="$(mktemp -d "$dev/.local-display.XXXXXX")"
candidate="$staging/Local Display.app"
backup="$staging/previous.app"
cleanup() {
    if [[ -e "$backup" && ! -e "$app" ]]; then
        mv "$backup" "$app" || return
    fi
    find "$staging" -depth -delete
}
trap cleanup EXIT
mkdir -p "$candidate/Contents/MacOS"
plist="$candidate/Contents/Info.plist"

cat > "$plist" <<'PLIST'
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
    <key>NSBonjourServices</key>
    <array>
        <string>_ldpresence._udp</string>
        <string>_ldpair._tcp</string>
        <string>_ldisplay._udp</string>
    </array>
</dict>
</plist>
PLIST
/usr/bin/plutil -insert LocalDisplayDevelopmentSourceDigest -string "$source_digest" "$plist"
/usr/bin/plutil -insert LocalDisplayDevelopmentSigningIdentity -string "$identity" "$plist"

# Keep the exact signed bundle when Cargo and the signing inputs are unchanged.
if cmp -s "$plist" "$app/Contents/Info.plist" && /usr/bin/codesign --verify --strict "$app"; then
    printf '%s\n' "$app"
    exit 0
fi

if [[ "$identity" == '-' ]]; then
    printf '%s\n' 'Using ad-hoc signing. macOS may ask for Screen Recording or Local Network access again when this build changes.' >&2
fi

install -m 0755 "$source" "$candidate/Contents/MacOS/display-desktop"
/usr/bin/codesign --force --sign "$identity" --timestamp=none "$candidate"
/usr/bin/codesign --verify --strict "$candidate"

if [[ -e "$app" ]]; then
    mv "$app" "$backup"
fi
mv "$candidate" "$app"
printf '%s\n' "$app"
