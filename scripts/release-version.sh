#!/bin/bash
# Release version gate. Prints the version when the workspace version, both
# bundle version values and, if given, the tag agree; fails otherwise.
#   scripts/release-version.sh [TAG] [CARGO_TOML] [INFO_PLIST]
# An empty TAG compares only the three version values (dry run).
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)

python3 -I - "${1:-}" "${2:-$root/Cargo.toml}" "${3:-$root/packaging/Info.plist}" <<'PY'
import plistlib, re, sys

tag, cargo, plist = sys.argv[1:]
with open(cargo, encoding="utf-8") as file:
    section = re.search(r"^\[workspace\.package\]$(.*?)(?=^\[|\Z)", file.read(), re.M | re.S)
found = section and re.search(r'^version\s*=\s*"([^"]+)"', section[1], re.M)
if not found:
    sys.exit(f"no [workspace.package] version in {cargo}")
version = found[1]
with open(plist, "rb") as file:
    info = plistlib.load(file)

values = {key: info.get(key) for key in ("CFBundleShortVersionString", "CFBundleVersion")}
wrong = [f"{key} is {value}" for key, value in values.items() if value != version]
if tag and tag != f"v{version}":
    wrong.append(f"tag is {tag}")
if not re.fullmatch(r"\d+\.\d+\.\d+", version):
    wrong.append("it is not X.Y.Z")
if wrong:
    sys.exit(f"version mismatch: workspace version is {version}, but " + ", ".join(wrong))
print(version)
PY
