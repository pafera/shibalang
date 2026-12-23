#!/bin/sh
# Print the working tree's hash (tracked + untracked, not ignored) via a
# temp index; the real index is never touched. Fails with no output on error.
set -eu
tmp=$(mktemp) || exit 1
trap 'rm -f "$tmp"' EXIT
idx=$(git rev-parse --git-path index)
# -p keeps the mtime, else racy-clean trusts stat data and misses same-size edits.
[ -f "$idx" ] && cp -p "$idx" "$tmp"
GIT_INDEX_FILE=$tmp git add -A >/dev/null 2>&1 || exit 1
tree=$(GIT_INDEX_FILE=$tmp git write-tree 2>/dev/null) || exit 1
[ -n "$tree" ] || exit 1
printf '%s\n' "$tree"
