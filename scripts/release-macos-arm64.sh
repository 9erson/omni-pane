#!/bin/bash
# Packages the macOS arm64 release asset and its checksum into OUT_DIR.
#   scripts/release-macos-arm64.sh OUT_DIR
set -euo pipefail
out=${1:?Usage: $0 OUT_DIR}
mkdir -p "$out"
out=$(cd "$out" && pwd)
cd "$(dirname "$0")/.."

version=$(scripts/release-version.sh)
name="OmniPane-$version-macos-arm64.zip"
scripts/package-macos.sh release
ditto -c -k --keepParent "target/Omni Pane.app" "$out/$name"
(cd "$out" && shasum -a 256 "$name" > "$name.sha256")
echo "$out/$name"
