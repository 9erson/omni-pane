#!/bin/bash
# Fetches the pinned PDFium library for a package, checks its SHA-256 and
# prints the folder that holds it and its licenses.
#   scripts/fetch-pdfium.sh linux-x64|win-x64
# scripts/package-macos.sh pins the macOS build of the same release itself.
set -euo pipefail
cd "$(dirname "$0")/.."

tag="chromium/8206"
platform=${1:-}
case "$platform" in
    linux-x64)
        library="lib/libpdfium.so"
        sha="d9a0530e58ba813240eb699ad47c1c699e4dd6f967941b4a76ca1e9e61f38d89"
        ;;
    win-x64)
        library="bin/pdfium.dll"
        sha="6b24b1d1247e2471ef90042546ec8500bffc3d6948b03c367bc148e87dd45489"
        ;;
    *)
        echo "Usage: $0 linux-x64|win-x64" >&2
        exit 2
        ;;
esac
for tool in curl sha256sum tar
do
    if ! command -v "$tool" >/dev/null
    then
        echo "Fetching PDFium needs $tool" >&2
        exit 1
    fi
done

cache="${CARGO_TARGET_DIR:-target}/pdfium-$platform"
if [[ "$(cat "$cache/pdfium.sha256" 2>/dev/null)" != "$sha" || ! -f "$cache/$library" ]]
then
    echo "Fetching PDFium $tag for $platform" >&2
    mkdir -p "$(dirname "$cache")"
    work=$(mktemp -d "$cache.XXXXXX")
    trap 'rm -rf "$work"' EXIT
    curl -sSfL "https://github.com/bblanchon/pdfium-binaries/releases/download/$tag/pdfium-$platform.tgz" \
        -o "$work/pdfium.tgz"
    echo "$sha  $work/pdfium.tgz" | sha256sum -c - >&2
    mkdir "$work/out"
    tar -xzf "$work/pdfium.tgz" -C "$work/out" "$library" LICENSE licenses
    printf '%s\n' "$sha" > "$work/out/pdfium.sha256"
    rm -rf "$cache"
    mv "$work/out" "$cache"
fi
echo "$cache"
