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
    elif [[ "$status" == required ]]
    then
        echo "No $asset: the required target $target is missing, so nothing is released" >&2
        exit 1
    else
        row="Failed: no build from [this run]($run)"
    fi
    table+="| \`$target\` | $row |"$'\n'
done < "$targets"

cat <<NOTES
# Omni Pane $version

## Downloads

| Target | Status |
| --- | --- |
$table
## Checksums (SHA-256)

\`\`\`
$checksums\`\`\`

Verify a download with \`shasum -a 256 -c <file>.sha256\`.

## Install on macOS

The build is not signed with a developer identity or notarized.

1. Unzip and move **Omni Pane.app** to Applications.
2. Open it once; macOS blocks it.
3. Open **System Settings > Privacy & Security** and choose **Open Anyway**.

## Changes

$(cat "$changes")

[Changelog]($repo/blob/main/CHANGELOG.md)
NOTES
