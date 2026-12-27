#!/bin/bash
# Unpacks a Windows package somewhere new and checks that it starts.
#   scripts/smoke-windows.sh ARCHIVE
set -euo pipefail
archive=${1:?Usage: $0 ARCHIVE}
for tool in python3 sha256sum timeout
do
    if ! command -v "$tool" >/dev/null
    then
        echo "The launch check needs $tool" >&2
        exit 1
    fi
done
(cd "$(dirname "$archive")" && sha256sum -c "$(basename "$archive").sha256")
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir "$work/data"
python3 -I -m zipfile -e "$archive" "$work"
app=$(echo "$work"/OmniPane-*/omni-pane.exe)

# Away from the source tree, so only the package's own library can be found.
cd "$work"
status=0
env -u OMNI_PDFIUM_PATH APPDATA="$work/data" OMNI_PANE_SMOKE=1 \
    timeout 120 "$app" 2>&1 | tee "$work/log" || status=$?
if (( status != 0 ))
then
    echo "The package did not start (exit $status)" >&2
    exit 1
fi
grep -q '^smoke: loaded .*pdfium\.dll' "$work/log"
grep -q '^smoke: passed' "$work/log"
if [[ -e "$work/data/Omni Pane" ]]
then
    echo "The check wrote to the user's data folder" >&2
    exit 1
fi
