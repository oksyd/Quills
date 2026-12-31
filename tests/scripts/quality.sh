#!/bin/sh
# Replay the entire original acceptance suite with no personal or neural data.
set -eu
if [ "$#" -ne 2 ]; then
    echo "usage: $0 path/to/quills-tools directory-containing-evaluation-tsvs" >&2
    exit 2
fi
q=$(realpath "$1")
work=$(realpath "$2")
repo=$(CDPATH='' cd "$(dirname "$0")/../.." && pwd)
(
    cd "$work"
    sha256sum -c - <<'SUMS'
d9ade10490ebbcae9085e5030c58a2c110b01641707b502da090b65ef3c031a3  samples.tsv
b18cc076c6f8406cc392bd5eb61d3c83542fbcad972bfb835c4be3280d4b34f4  independent.tsv
SUMS
)
(
    cd "$repo/resources"
    awk '$2 ~ /^(dictionaries|models)\// {print}' manifest.txt | sha256sum -c -
)
root=$(mktemp -d)
trap 'rm -rf -- "$root"' EXIT
export HOME="$root" XDG_DATA_HOME="$root/data" XDG_STATE_HOME="$root/state"
export XDG_CONFIG_HOME="$root/config" XDG_CACHE_HOME="$root/cache"
export XDG_RUNTIME_DIR="$root" XDG_DATA_DIRS="$root/share"
mkdir -p "$root/share/quills/models"
cp -R "$repo/resources/dictionaries" "$root/share/quills/"
cp "$repo/resources/models/zh.qlm" "$root/share/quills/models/"
"$q" --version
"$q" tools ambiguity "$work/samples.tsv"
"$q" tools ambiguity "$work/independent.tsv"
grep -v '^sentence' "$work/samples.tsv" > "$root/wordslot.tsv"
grep '^sentence' "$work/samples.tsv" > "$root/sentence.tsv"
# These are disjoint classes. Always finish all three even if one fails.
"$q" tools evaluate "$root/wordslot.tsv" --require-targets >"$root/words" &
words=$!
"$q" tools evaluate "$root/sentence.tsv" --require-targets >"$root/sentences" &
sentences=$!
"$q" tools evaluate "$work/independent.tsv" --require-targets >"$root/independent" &
independent=$!
status=0
for pid in "$words" "$sentences" "$independent"; do
    wait "$pid" || status=1
done
cat "$root/words" "$root/sentences" "$root/independent"
exit "$status"
