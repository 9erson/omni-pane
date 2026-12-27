#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")/.."

profile=${1:-release}
if [[ $# -gt 1 || ! "$profile" =~ ^(debug|release|check)$ ]]
then
    echo "Usage: $0 [debug|release|check]" >&2
    exit 2
fi

stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
icons="$stage/OmniPane.iconset"
contents="$stage/Omni Pane.app/Contents"
mkdir -p "$icons" "$contents/MacOS" "$contents/Resources"
cp packaging/Info.plist "$contents/Info.plist"
plutil -lint "$contents/Info.plist"
scripts/check-icon.sh
for size in 16 32 128 256 512
do
    name="$icons/icon_${size}x${size}"
    rsvg-convert -w "$size" -h "$size" assets/icon.svg -o "$name.png"
    rsvg-convert -w "$((size*2))" -h "$((size*2))" assets/icon.svg -o "$name@2x.png"
done
icon="$contents/Resources/OmniPane.icns"
iconutil -c icns "$icons" -o "$icon"
iconutil -c iconset "$icon" -o "$stage/verified.iconset"
test -s "$stage/verified.iconset/icon_512x512@2x.png"
# Notices kept in the repository; the engraving build adds its components'.
for notice in packaging/licenses/THIRD-PARTY.txt packaging/licenses/Bravura-OFL.txt
do
    test -s "$notice"
done
if [[ "$profile" == check ]]
then
    bash -n scripts/fetch-verovio.sh
    echo "Icon round trip passed"
    exit 0
fi

pdfium_tag="chromium/8206"
pdfium_url="https://github.com/bblanchon/pdfium-binaries/releases/download/$pdfium_tag/pdfium-mac-arm64.tgz"
pdfium_sha="ff8b91a67548f723170700a4b6ca68d4facf40c12996b503f33b7a8b440fbc45"
cache="target/pdfium"
dylib="$cache/libpdfium.dylib"
if [[ ! -f "$dylib" || "$(cat "$cache/pdfium.sha256" 2>/dev/null)" != "$pdfium_sha" ]]
then
    echo "Fetching pdfium $pdfium_tag"
    mkdir -p "$cache"
    archive="$cache/pdfium-mac-arm64.tgz"
    curl -sfL "$pdfium_url" -o "$archive"
    echo "$pdfium_sha  $archive" | shasum -a 256 -c -
    rm -rf "$cache/lib"
    tar -xzf "$archive" -C "$cache" lib/libpdfium.dylib
    mv "$cache/lib/libpdfium.dylib" "$dylib"
    rmdir "$cache/lib"
    printf '%s\n' "$pdfium_sha" > "$cache/pdfium.sha256"
fi

scripts/fetch-verovio.sh
verovio="target/verovio"

args=(build --locked -p omni-pane --target-dir target)
if [[ "$profile" == release ]]
then
    args+=(--release)
    # Logged at startup and with a panic. Release only: it is a build input,
    # so setting it for debug would rebuild the app on every commit.
    OMNI_PANE_COMMIT=$(git describe --always --dirty --exclude '*')
    export OMNI_PANE_COMMIT
fi
cargo "${args[@]}"
install -m 755 "target/$profile/omni-pane" "$contents/MacOS/omni-pane"
mkdir -p "$contents/Frameworks"
install -m 644 "$dylib" "$contents/Frameworks/libpdfium.dylib"
codesign --force --sign - "$contents/Frameworks/libpdfium.dylib"
install -m 644 "$verovio/libverovio.dylib" "$contents/Frameworks/libverovio.dylib"
codesign --force --sign - "$contents/Frameworks/libverovio.dylib"
cp -R "$verovio/data" "$contents/Resources/verovio"
mkdir -p "$contents/Resources/fonts" "$contents/Resources/licenses"
install -m 644 "$verovio/fonts/Bravura.otf" "$contents/Resources/fonts/Bravura.otf"
install -m 644 packaging/licenses/*.txt "$verovio"/licenses/*.txt "$contents/Resources/licenses/"
codesign --force --sign - "$stage/Omni Pane.app"
codesign --verify --strict "$stage/Omni Pane.app"
rm -rf "target/Omni Pane.app"
mv "$stage/Omni Pane.app" target/
echo "$PWD/target/Omni Pane.app"
