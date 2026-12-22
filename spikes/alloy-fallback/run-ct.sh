#!/usr/bin/env bash
# Spike #103, x86_64 only. Needs cargo and docker. Writes output/ct.txt.
set -euo pipefail
cd "$(dirname "$0")"
target=${CARGO_TARGET_DIR:-target}
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
docker build -q -t zenvoy-valgrind-spike . >/dev/null
run() { # name, lines to print, VAR=value...
  local name=$1 lines=$2; shift 2
  env "$@" cargo build -q --release --locked --bin ct
  cp "$target/release/ct" "$tmp/ct"
  for mode in control load sign; do
    docker run --rm --network none -v "$tmp:/b:ro" zenvoy-valgrind-spike \
      valgrind --error-limit=no --num-callers=20 /b/ct $mode >"$tmp/log" 2>&1
    grep -q "^done $mode" "$tmp/log"
    echo "## $name, $mode: $(grep -o 'ERROR SUMMARY.*contexts' "$tmp/log")"
    python3 -I sites.py "$tmp/log" "$lines"
  done
}
{
  echo "# $(date -u +%FT%TZ)"
  rustc -Vv | grep -E '^rustc|^host|^LLVM' | sed 's/^/# /'
  docker run --rm zenvoy-valgrind-spike valgrind --version | sed 's/^/# /'
  cargo tree --locked -e normal --prefix none | grep -E '^(alloy-signer-local|k256|ecdsa|elliptic-curve|rfc6979|crypto-bigint) v' | sed 's/ (\*)//; s/^/# /' | sort -u
  echo "# count, kind, innermost source lines"
  run "opt-level 3" 99 CARGO_PROFILE_RELEASE_OPT_LEVEL=3
  run "opt-level 3, fat LTO, one codegen unit" 99 CARGO_PROFILE_RELEASE_LTO=fat CARGO_PROFILE_RELEASE_CODEGEN_UNITS=1
  run "opt-level s" 99 CARGO_PROFILE_RELEASE_OPT_LEVEL=s
  run "opt-level 3, overflow checks on (first 5 lines only)" 5 CARGO_PROFILE_RELEASE_OVERFLOW_CHECKS=true
} >output/ct.txt
