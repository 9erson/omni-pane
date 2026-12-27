#!/bin/bash
# Packages the Windows x86_64 build and its checksum into OUT_DIR. Runs in
# Git Bash on Windows; there is no installer and nothing is signed.
#   scripts/package-windows.sh OUT_DIR [release|debug]
# OMNI_PANE_TARGET picks another toolchain, such as x86_64-pc-windows-gnu. Off
# Windows only a debug build works, and it cannot draw: the shaders need
# fxc.exe, which the Windows SDK has.
# scripts/smoke-windows.sh checks that the result starts. Nothing here
# publishes; see docs/platforms.md.
set -euo pipefail
out=${1:?Usage: $0 OUT_DIR [release|debug]}
profile=${2:-release}
case "$profile" in
    release) options=(--release) ;;
    debug) options=() ;;
    *)
        echo "Usage: $0 OUT_DIR [release|debug]" >&2
        exit 2
        ;;
esac
mkdir -p "$out"
out=$(cd "$out" && pwd)
cd "$(dirname "$0")/.."

target=${OMNI_PANE_TARGET:-x86_64-pc-windows-msvc}
missing=()
for tool in cargo curl python3 rustc sha256sum tar
do
    command -v "$tool" >/dev/null || missing+=("$tool")
done
if command -v rustc >/dev/null
then
    libraries=$(rustc --print target-libdir --target "$target")
    [[ -d "$libraries" ]] || missing+=("the Rust target $target (rustup target add $target)")
fi
if [[ "$target" == *-gnu ]]
then
    for tool in x86_64-w64-mingw32-gcc x86_64-w64-mingw32-windres
    do
        command -v "$tool" >/dev/null || missing+=("$tool")
    done
fi
if (( ${#missing[@]} ))
then
    printf 'Packaging for Windows needs %s\n' "${missing[@]}" >&2
    exit 1
fi

version=$(scripts/release-version.sh)
name="OmniPane-$version-windows-x86_64"
scripts/check-icon.sh
pdfium=$(scripts/fetch-pdfium.sh win-x64)
OMNI_PANE_COMMIT=$(git rev-parse --short=12 HEAD 2>/dev/null || true)
export OMNI_PANE_COMMIT
[[ -n "$OMNI_PANE_COMMIT" ]] || unset OMNI_PANE_COMMIT

stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
root="$stage/$name"
mkdir -p "$root/licenses"

# The project's own converter draws the icon, so no other tool has to.
icons=()
for size in 16 24 32 48 64 128 256
do
    mkdir "$stage/$size"
    cargo run --locked ${options[@]+"${options[@]}"} --quiet -p omni-core --bin omni-convert -- \
        convert assets/icon.svg --to png --opt svg_size_by=size \
        --opt "svg_box=${size}x$size" --output-dir "$stage/$size" >&2
    icons+=("$stage/$size/icon.png")
done
resource="${CARGO_TARGET_DIR:-$PWD/target}/omni-pane-icon.res"
python3 -I scripts/windows-icon.py "$root/omni-pane.ico" "$resource" "${icons[@]}"
if [[ "$target" == *-gnu ]]
then
    x86_64-w64-mingw32-windres -J res -O coff "$resource" "$resource.o"
    resource="$resource.o"
fi
# MSVC's linker does not read the paths Git Bash writes.
if command -v cygpath >/dev/null
then
    resource=$(cygpath -m "$resource")
fi
OMNI_PANE_ICON_RES="$resource" cargo build --locked ${options[@]+"${options[@]}"} \
    -p omni-pane --target "$target"

cp "${CARGO_TARGET_DIR:-target}/$target/$profile/omni-pane.exe" "$root/"
cp "$pdfium/bin/pdfium.dll" "$root/"
cp packaging/windows/THIRD-PARTY.txt "$pdfium"/licenses/* "$root/licenses/"
cp "$pdfium/LICENSE" "$root/licenses/pdfium-binaries.txt"
cp packaging/windows/README.txt "$root/"

rm -f "$out/$name.zip"
python3 -I -m zipfile -c "$out/$name.zip" "$root"
(cd "$out" && sha256sum "$name.zip" > "$name.zip.sha256")
echo "$out/$name.zip"
