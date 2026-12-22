#!/usr/bin/env bash
# Builds twice from clean output directories and fails unless the bytecode is identical. Prints the hashes, so two
# machines can compare. Needs the pinned Foundry on PATH.
set -euo pipefail
cd "$(dirname "$0")/.."

# Foundry lets FOUNDRY_* and DAPP_* variables override foundry.toml, evm_version included.
for var in $(compgen -e | grep -E '^(FOUNDRY|DAPP)_' || true); do unset "$var"; done

want="a85487150c92bfc121bd8e574288c60373253c0c" # v1.11.0
got="$(forge --version | sed -n 's/^Commit SHA: //p')"
[ "$got" = "$want" ] || { echo "Foundry v1.11.0 ($want) is pinned, found '$got'" >&2; exit 1; }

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
