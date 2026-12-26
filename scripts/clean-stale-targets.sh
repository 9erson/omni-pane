#!/bin/bash
# Reclaim build caches of this repository's idle linked worktrees.
# Dry run by default:  scripts/clean-stale-targets.sh [--apply] [--days N]
set -euo pipefail

apply=0
days=2
while [ $# -gt 0 ]; do
    case "$1" in
        --apply) apply=1 ;;
        --days) days=${2:?--days needs a number}; shift ;;
        *) echo "usage: $0 [--apply] [--days N]" >&2; exit 2 ;;
    esac
    shift
done
case "$days" in '' | *[!0-9]*) echo "--days needs a whole number" >&2; exit 2 ;; esac

current=$(git rev-parse --show-toplevel)
main=$(git worktree list --porcelain | sed -n '1s/^worktree //p')

busy() {
    local lock
    for lock in "$1"/target/*/.cargo*lock; do
        if [ -e "$lock" ] && lsof "$lock" >/dev/null 2>&1; then return 0; fi
    done
    return 1
}

git worktree list --porcelain | sed -n 's/^worktree //p' | while IFS= read -r tree; do
    [ "$tree" != "$main" ] && [ "$tree" != "$current" ] && [ -d "$tree/target" ] || continue
    # Any file written lately, source or build output, counts as in use.
    if [ -n "$(find "$tree" -name .git -prune -o -type f -mtime "-$days" -print 2>/dev/null | head -n 1)" ] || busy "$tree"; then
        echo "keep    $tree"
        continue
    fi
    size=$(du -sh "$tree/target" | cut -f1)
    if [ "$apply" = 1 ]; then
        rm -rf "$tree/target"
        echo "removed $size $tree/target"
    else
        echo "stale   $size $tree/target"
    fi
done
[ "$apply" = 1 ] || echo "Dry run; pass --apply to delete the stale targets."
