#!/bin/bash
# Clone the main checkout's build cache into a fresh worktree (APFS clonefile:
# seconds, and no extra disk until files diverge). Run from the new worktree,
# before its first build. A no-op when there is nothing safe to clone.
set -euo pipefail

root=$(git rev-parse --show-toplevel)
main=$(git worktree list --porcelain | sed -n '1s/^worktree //p')

skip() { echo "seed-target: $1; nothing cloned"; exit 0; }
[ "$root" != "$main" ] || skip "this is the main checkout"
[ ! -e "$root/target" ] || skip "target/ already exists"
[ -d "$main/target/debug" ] || skip "the main checkout has no debug build"
[ "$(stat -f %d "$main")" = "$(stat -f %d "$root")" ] || skip "different volumes cannot share clones"
for lock in "$main"/target/debug/.cargo*lock; do
    if [ -e "$lock" ] && lsof "$lock" >/dev/null 2>&1; then skip "a build is running in the main checkout"; fi
done

# Clone beside the destination and rename, so an interrupted run leaves no half cache.
tmp="$root/target.seeding.$$"
trap 'rm -rf "$tmp"' EXIT
mkdir "$tmp"
for part in debug pdfium verovio CACHEDIR.TAG .rustc_info.json; do
    if [ -e "$main/target/$part" ]; then cp -cR "$main/target/$part" "$tmp/"; fi
done
mv "$tmp" "$root/target"

# Cargo judges workspace crates by mtime, so the main checkout's artifacts could
# pass as current for this branch's sources. Drop them; dependencies stay.
cargo clean --quiet --manifest-path "$root/Cargo.toml" --target-dir "$root/target" -p omni-core -p omni-pane
echo "seed-target: cloned dependencies from $main"
