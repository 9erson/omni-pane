#!/bin/bash
# Runs the release version gate and notes generator against fixtures.
set -euo pipefail
scripts=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cd "$work"
failures=0

check() { # NAME EXPECTED_STATUS PATTERN COMMAND...
    local name=$1 expected=$2 pattern=$3 status=0
    shift 3
    "$@" > out 2>&1 || status=$?
    if [[ "$status" == "$expected" ]] && grep -qF -- "$pattern" out
    then
        echo "ok   $name"
    else
        echo "FAIL $name (status $status, wanted $expected and '$pattern')"
        cat out
        failures=$((failures + 1))
    fi
}

printf '[workspace.package]\nversion = "1.2.3"\n' > Cargo.toml
plist() {
    printf '<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict><key>CFBundleShortVersionString</key><string>%s</string><key>CFBundleVersion</key><string>%s</string></dict></plist>\n' "$1" "$2" > Info.plist
}
gate() { "$scripts/release-version.sh" "$1" Cargo.toml Info.plist; }

plist 1.2.3 1.2.3
check "matching tag" 0 "1.2.3" gate v1.2.3
check "dry run without a tag" 0 "1.2.3" gate ""
check "mismatched tag" 1 "tag is v1.2.4" gate v1.2.4
plist 1.2.2 1.2.3
check "stale short version" 1 "CFBundleShortVersionString is 1.2.2" gate ""
plist 1.2.3 1
check "stale bundle version" 1 "CFBundleVersion is 1" gate v1.2.3

printf '%s\t%s\t%s\t%s\n' \
    mac required 'app-{version}-mac.zip' - \
    linux supported 'app-{version}-linux.tar.gz' - \
    windows blocked 'app-{version}-windows.zip' 'not ported' > targets.tsv
echo "- a change" > changes.md
asset() { mkdir -p "$1"; echo data > "$1/$2"; echo "abc123  $2" > "$1/$2.sha256"; }
notes() { "$scripts/release-notes.sh" 1.2.3 "$1" https://example.test/repo https://example.test/run changes.md targets.tsv; }

asset all app-1.2.3-mac.zip
asset all app-1.2.3-linux.tar.gz
check "all targets: available" 0 '| `linux` | Available: `app-1.2.3-linux.tar.gz` |' notes all
check "all targets: blocked reason" 0 '| `windows` | Blocked: not ported |' notes all
check "all targets: checksums" 0 "abc123  app-1.2.3-mac.zip" notes all
check "all targets: change list" 0 "- a change" notes all
check "all targets: changelog link" 0 "https://example.test/repo/blob/main/CHANGELOG.md" notes all
asset partial app-1.2.3-mac.zip
check "one missing" 0 '| `linux` | Failed: no build from [this run](https://example.test/run) |' notes partial
asset nomac app-1.2.3-linux.tar.gz
check "macOS missing" 1 "required target mac is missing" notes nomac
check "nothing built" 1 "required target mac is missing" notes absent

[[ "$failures" == 0 ]]
