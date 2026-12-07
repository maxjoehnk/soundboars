#!/usr/bin/env bash
# Builds SoundBoars.app in target/. The bundle carries the Info.plist with the microphone and
# system-audio usage descriptions macOS requires, so permissions stick to the app.
#
# Usage: scripts/macos-bundle.sh [release|debug]
set -euo pipefail
cd "$(dirname "$0")/.."

profile="${1:-release}"
case "$profile" in
    release) binary="target/release/soundboars" ;;
    debug) binary="target/debug/soundboars" ;;
    *)
        echo "usage: $0 [release|debug]" >&2
        exit 2
        ;;
esac

cargo build --locked --profile "$profile"

app="target/SoundBoars.app"
resources="$app/Contents/Resources"
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$resources"
cp "$binary" "$app/Contents/MacOS/soundboars"
cp assets/Info.plist "$app/Contents/Info.plist"

iconset="$(mktemp -d)/SoundBoars.iconset"
mkdir -p "$iconset"
for size in 16 32 128 256 512; do
    sips -z "$size" "$size" assets/icon-256.png --out "$iconset/icon_${size}x${size}.png" >/dev/null
    doubled=$((size * 2))
    sips -z "$doubled" "$doubled" assets/icon-256.png \
        --out "$iconset/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil -c icns "$iconset" -o "$resources/SoundBoars.icns"
rm -rf "$(dirname "$iconset")"

# Ad-hoc signing gives the bundle a stable identity for TCC; a rebuild changes the cdhash, so
# macOS may ask for microphone/system-audio access again.
if ! codesign --force --sign - "$app" >/dev/null 2>&1; then
    echo "warning: ad-hoc signing failed; the app is unsigned" >&2
fi

echo "$app"
