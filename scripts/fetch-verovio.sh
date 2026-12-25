#!/bin/bash
# Builds the pinned Verovio engraving library into target/verovio.
#
# Verovio publishes no prebuilt macOS library with its C interface, so this
# fetches the released source, checks it against the pinned SHA-256 and
# compiles it. The result is cached; a second run does nothing. Packaging runs
# this script, and developers run it once so tests can engrave.
#
#   target/verovio/libverovio.dylib   the engraving library
#   target/verovio/data/              its engraving fonts and glyph metadata
#   target/verovio/fonts/Bravura.otf  Bravura 1.392 for the SVG font database
#   target/verovio/licenses/          license texts of the library's components
set -euo pipefail
cd "$(dirname "$0")/.."

version="6.5.0"
url="https://files.pythonhosted.org/packages/source/v/verovio/verovio-$version.tar.gz"
sha="17b2cf51af782f7f03eb26c3ce367d09f1219c022d097ae595ea2bd8eed36c43"
bravura_sha="dca2d90c88437a701b1c2e71fa54e76f9fa41d7deee935d74dc871ea66ecfdd2"
# Bump the recipe when the build options below change.
stamp="$sha recipe-1"

cache="target/verovio"
if [[ "$(cat "$cache/verovio.stamp" 2>/dev/null)" == "$stamp" && -f "$cache/libverovio.dylib" ]]
then
    exit 0
fi
if ! command -v cmake >/dev/null
then
    echo "Building Verovio needs cmake (brew install cmake)" >&2
    exit 1
fi

echo "Building Verovio $version"
mkdir -p target
work=$(mktemp -d "$PWD/target/verovio-build.XXXXXX")
trap 'rm -rf "$work"' EXIT
curl -sfL "$url" -o "$work/verovio.tar.gz"
echo "$sha  $work/verovio.tar.gz" | shasum -a 256 -c -
mkdir "$work/source" "$work/build" "$work/out"
tar -xzf "$work/verovio.tar.gz" -C "$work/source" --strip-components 1
source="$work/source"
echo "$bravura_sha  $source/fonts/Bravura/Bravura.otf" | shasum -a 256 -c -

# Only MusicXML input is used, and 13.3 is the oldest macOS whose C++ library has
# what Verovio needs. The ceiling keeps Verovio's version stamp from
# picking up this repository's commit.
export GIT_CEILING_DIRECTORIES="$work"
cmake -S "$source/cmake" -B "$work/build" \
    -DCMAKE_BUILD_TYPE=Release \
    -DCMAKE_OSX_ARCHITECTURES=arm64 \
    -DCMAKE_OSX_DEPLOYMENT_TARGET=13.3 \
    -DCMAKE_INSTALL_PREFIX=/nonexistent \
    -DBUILD_AS_LIBRARY=ON \
    -DNO_HUMDRUM_SUPPORT=ON \
    -DNO_ABC_SUPPORT=ON \
    -DNO_GABC_SUPPORT=ON \
    -DNO_PAE_SUPPORT=ON \
    -DNO_MXL_SUPPORT=ON \
    > "$work/configure.log" || { cat "$work/configure.log" >&2; exit 1; }
cmake --build "$work/build" --parallel "$(sysctl -n hw.ncpu)" > "$work/build.log" 2>&1 \
    || { grep -E "error|Error" "$work/build.log" | head -40 >&2; exit 1; }

out="$work/out"
cp "$work/build/libverovio.dylib" "$out/libverovio.dylib"
strip -x "$out/libverovio.dylib"
install_name_tool -id @rpath/libverovio.dylib "$out/libverovio.dylib"
codesign --force --sign - "$out/libverovio.dylib"
cp -R "$source/data" "$out/data"
mkdir "$out/fonts" "$out/licenses"
cp "$source/fonts/Bravura/Bravura.otf" "$out/fonts/Bravura.otf"
cp "$source/COPYING" "$out/licenses/Verovio-GPL-3.0.txt"
cp "$source/COPYING.LESSER" "$out/licenses/Verovio-LGPL-3.0.txt"
cp "$source/data/fonts/Tinos-OFL.txt" "$out/licenses/Tinos-OFL.txt"
cp "$source/external/brotli/LICENSE" "$out/licenses/brotli-LICENSE.txt"
cp "$source/external/harfbuzz/COPYING" "$out/licenses/harfbuzz-COPYING.txt"
cp "$source/external/json/LICENSE.MIT" "$out/licenses/json-LICENSE.txt"
cp "$source/external/midifile/LICENSE.txt" "$out/licenses/midifile-LICENSE.txt"
cp "$source/external/pugixml/LICENSE.md" "$out/licenses/pugixml-LICENSE.txt"
cp "$source/external/tuning-library/LICENSE.md" "$out/licenses/tuning-library-LICENSE.txt"
cp "$source/external/woff2/LICENSE" "$out/licenses/woff2-LICENSE.txt"
printf '%s\n' "$stamp" > "$out/verovio.stamp"
rm -rf "$cache"
mv "$out" "$cache"
echo "$PWD/$cache/libverovio.dylib"
