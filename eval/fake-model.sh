#!/bin/sh
# A deterministic stand-in model for shiba-eval tests: answers with the
# canned file `$1/<task>.<lang>.<attempt>.md`, else `$1/<task>.<lang>.md`,
# keyed by the prompt's `[eval task=… lang=… attempt=…]` marker line.
dir=$1
set -- $(sed -n 's/^\[eval task=\([^ ]*\) lang=\([^ ]*\) attempt=\([0-9]*\)\]$/\1 \2 \3/p')
if [ $# -ne 3 ]; then
    echo "fake-model: no marker line" >&2
    exit 1
fi
for f in "$dir/$1.$2.$3.md" "$dir/$1.$2.md"; do
    if [ -f "$f" ]; then
        cat "$f"
        exit 0
    fi
done
echo "fake-model: no answer for $1 $2 attempt $3" >&2
exit 1
