#!/bin/bash
# Packages the Linux x86_64 build and its checksum into OUT_DIR.
#   scripts/package-linux.sh OUT_DIR
# Honors CARGO_TARGET_DIR. scripts/smoke-linux.sh checks that the result
# starts. Nothing here publishes; see docs/platforms.md.
set -euo pipefail
out=${1:?Usage: $0 OUT_DIR}
mkdir -p "$out"
out=$(cd "$out" && pwd)
cd "$(dirname "$0")/.."

missing=()
for tool in cargo curl objdump python3 rsvg-convert sha256sum strip tar
do
    command -v "$tool" >/dev/null || missing+=("$tool")
done
if command -v pkg-config >/dev/null
then
    for library in alsa fontconfig xcb xkbcommon xkbcommon-x11
    do
        pkg-config --exists "$library" || missing+=("the development files of $library")
    done
else
    missing+=(pkg-config)
fi
[[ "$(uname -sm)" == "Linux x86_64" ]] || missing+=("Linux on x86_64")
if (( ${#missing[@]} ))
then
    printf 'Packaging for Linux needs %s\n' "${missing[@]}" >&2
    exit 1
fi

version=$(scripts/release-version.sh)
name="OmniPane-$version-linux-x86_64"
scripts/check-icon.sh
pdfium=$(scripts/fetch-pdfium.sh linux-x64)
OMNI_PANE_COMMIT=$(git rev-parse --short=12 HEAD 2>/dev/null || true)
export OMNI_PANE_COMMIT
[[ -n "$OMNI_PANE_COMMIT" ]] || unset OMNI_PANE_COMMIT
cargo build --locked --release -p omni-pane

stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
root="$stage/$name"
mkdir -p "$root/licenses"
install -m 755 "${CARGO_TARGET_DIR:-target}/release/omni-pane" "$root/omni-pane"
strip "$root/omni-pane"
install -m 644 "$pdfium/lib/libpdfium.so" "$root/libpdfium.so"
install -m 644 packaging/linux/omni-pane.desktop "$root/omni-pane.desktop"
for size in 16 24 32 48 64 128 256 512
do
    icons="$root/icons/hicolor/${size}x$size/apps"
    mkdir -p "$icons"
    rsvg-convert -w "$size" -h "$size" assets/icon.svg -o "$icons/omni-pane.png"
done
install -m 644 packaging/linux/THIRD-PARTY.txt "$pdfium"/licenses/* "$root/licenses/"
install -m 644 "$pdfium/LICENSE" "$root/licenses/pdfium-binaries.txt"
# What the binary asks of the system's C library, from the binary itself.
glibc=$(objdump -T "$root/omni-pane" | grep -o 'GLIBC_[0-9.]*' | sort -Vu | tail -1)
sed "s/@GLIBC@/${glibc#GLIBC_}/" packaging/linux/README.txt > "$root/README.txt"

tar -C "$stage" --owner=0 --group=0 --numeric-owner -czf "$out/$name.tar.gz" "$name"
(cd "$out" && sha256sum "$name.tar.gz" > "$name.tar.gz.sha256")
echo "$out/$name.tar.gz"
