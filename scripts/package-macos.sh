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
if [[ "$profile" == check ]]
then
    echo "Icon round trip passed"
    exit 0
fi

args=(build --locked -p omni-pane --target-dir target)
if [[ "$profile" == release ]]
then
    args+=(--release)
fi
cargo "${args[@]}"
install -m 755 "target/$profile/omni-pane" "$contents/MacOS/omni-pane"
codesign --force --sign - "$stage/Omni Pane.app"
codesign --verify --strict "$stage/Omni Pane.app"
rm -rf "target/Omni Pane.app"
mv "$stage/Omni Pane.app" target/
echo "$PWD/target/Omni Pane.app"
