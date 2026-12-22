#!/usr/bin/env bash
# Builds twice from clean output directories and fails unless the bytecode is identical. Prints the hashes, so two
# machines can compare. Needs the pinned Foundry on PATH.
set -euo pipefail
cd "$(dirname "$0")/.."

want="1.11.0"
got="$(forge --version | sed -n 's/^forge Version: \([0-9.]*\).*/\1/p')"
[ "$got" = "$want" ] || { echo "Foundry $want is pinned, found '$got'" >&2; exit 1; }

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
for run in a b; do
    forge build --force --out "$tmp/$run" --cache-path "$tmp/$run-cache" >/dev/null
    for name in Settlement MockStablecoin; do
        for kind in bytecode deployedBytecode; do
            code="$(jq -er ".$kind.object" "$tmp/$run/$name.sol/$name.json")"
            [ "${#code}" -gt 2 ] || { echo "empty $kind for $name" >&2; exit 1; }
            echo "$(printf %s "$code" | sha256sum | cut -d' ' -f1)  $name $kind"
        done
    done >"$tmp/$run.txt"
done
diff "$tmp/a.txt" "$tmp/b.txt" || { echo "the two builds differ" >&2; exit 1; }
cat "$tmp/a.txt"
