#!/bin/bash
# Unpacks a Linux package somewhere new and checks that it starts: under a
# virtual display, drawn by Mesa's software Vulkan driver.
#   scripts/smoke-linux.sh ARCHIVE
set -euo pipefail
archive=${1:?Usage: $0 ARCHIVE}
missing=()
for tool in sha256sum tar xvfb-run
do
    command -v "$tool" >/dev/null || missing+=("$tool")
done
drivers=(/usr/share/vulkan/icd.d/lvp_icd*.json)
[[ -f "${drivers[0]}" ]] || missing+=("Mesa's software Vulkan driver (mesa-vulkan-drivers)")
if (( ${#missing[@]} ))
then
    printf 'The launch check needs %s\n' "${missing[@]}" >&2
    exit 1
fi

(cd "$(dirname "$archive")" && sha256sum -c "$(basename "$archive").sha256")
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir "$work/home"
tar -xzf "$archive" -C "$work"
app=$(echo "$work"/OmniPane-*/omni-pane)

# Away from the source tree, so only the package's own library can be found.
cd "$work"
status=0
env -u WAYLAND_DISPLAY -u OMNI_PDFIUM_PATH -u XDG_DATA_HOME HOME="$work/home" \
    VK_DRIVER_FILES="${drivers[0]}" OMNI_PANE_SMOKE=1 \
    timeout 120 xvfb-run -a -s "-screen 0 1280x800x24" "$app" | tee "$work/log" || status=$?
if (( status != 0 ))
then
    echo "The package did not start (exit $status)" >&2
    exit 1
fi
grep -q "^smoke: loaded $(dirname "$app")/libpdfium.so$" "$work/log"
grep -q '^smoke: passed$' "$work/log"
if [[ -e "$work/home/.local/share/Omni Pane" ]]
then
    echo "The check wrote to the user's data folder" >&2
    exit 1
fi
