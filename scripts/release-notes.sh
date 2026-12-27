#!/bin/bash
# Writes the release notes to stdout. Fails when a required target has no asset,
# so there is no release without it.
#   scripts/release-notes.sh VERSION ASSETS_DIR REPO_URL RUN_URL CHANGES_FILE [TARGETS_FILE]
set -euo pipefail
if [[ $# -lt 5 || $# -gt 6 ]]
then
    echo "Usage: $0 VERSION ASSETS_DIR REPO_URL RUN_URL CHANGES_FILE [TARGETS_FILE]" >&2
    exit 2
fi
version=$1
assets=$2
repo=$3
run=$4
changes=$5
targets=${6:-$(dirname "$0")/release-targets.tsv}
test -r "$changes"

table=""
checksums=""
linux=""
windows=""
while IFS=$'\t' read -r target status pattern reason
do
    [[ -z "$target" || "$target" == \#* ]] && continue
    asset=${pattern//\{version\}/$version}
    if [[ "$status" == blocked ]]
    then
        row="Blocked: $reason"
    elif [[ -s "$assets/$asset" && -s "$assets/$asset.sha256" ]]
    then
        row="Available: \`$asset\`"
        checksums+=$(cat "$assets/$asset.sha256")$'\n'
        case "$target" in
            *linux*) linux=$asset ;;
            *windows*) windows=$asset ;;
        esac
    elif [[ "$status" == required ]]
    then
        echo "No $asset: the required target $target is missing, so nothing is released" >&2
        exit 1
    else
        row="Failed: no build from [this run]($run)"
    fi
    table+="| \`$target\` | $row |"$'\n'
done < "$targets"

# How to install only what there is a download for.
others=""
if [[ -n "$linux" ]]
then
    others+="
## Install on Linux

1. Unpack it: \`tar -xzf $linux\`.
2. Run \`./omni-pane\` from the unpacked folder. Its \`README.txt\` names the packages it needs, among them a Vulkan driver and X11 or XWayland.
"
fi
if [[ -n "$windows" ]]
then
    others+="
## Install on Windows

1. Unzip the whole folder and start \`omni-pane.exe\`. There is no installer.
2. The build is not signed, so Windows may ask before the first start. Its \`README.txt\` names what it needs.
"
fi
if [[ -n "$others" ]]
then
    subject="The Linux and Windows builds have"
    [[ -z "$windows" ]] && subject="The Linux build has"
    [[ -z "$linux" ]] && subject="The Windows build has"
    others+="
$subject passed an automated launch check only, not a try on real hardware. Some macOS features are missing. See [platform support]($repo/blob/main/docs/platforms.md).
"
fi

cat <<NOTES
# Omni Pane $version

## Downloads

| Target | Status |
| --- | --- |
$table
## Checksums (SHA-256)

\`\`\`
$checksums\`\`\`

Verify a download with \`shasum -a 256 -c <file>.sha256\` on macOS or \`sha256sum -c <file>.sha256\` on Linux. On Windows, compare \`Get-FileHash <file>\` in PowerShell with the line above.

## Install on macOS

The build is not signed with a developer identity or notarized.

1. Unzip and move **Omni Pane.app** to Applications.
2. Open it once; macOS blocks it.
3. Open **System Settings > Privacy & Security** and choose **Open Anyway**.
$others
## Changes

$(cat "$changes")

[Changelog]($repo/blob/main/CHANGELOG.md)
NOTES
