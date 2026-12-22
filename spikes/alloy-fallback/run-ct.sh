#!/usr/bin/env bash
# Spike #103, x86_64 only. Needs cargo and docker. Writes output/ct.txt.
set -euo pipefail
cd "$(dirname "$0")"
target=${CARGO_TARGET_DIR:-target}
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
docker build -q -t zenvoy-valgrind-spike . >/dev/null
run() { # name, how to group, VAR=value...
  local name=$1 group=$2; shift 2
  env "$@" cargo build -q --release --locked --bin ct
  cp "$target/release/ct" "$tmp/ct"
  for mode in control load loadhex sign; do
    docker run --rm --network none -v "$tmp:/b:ro" zenvoy-valgrind-spike \
      valgrind --error-limit=no --num-callers=20 /b/ct $mode >"$tmp/log" 2>&1
    grep -q "^done $mode" "$tmp/log"
    echo "## $name, $mode: $(grep -o 'ERROR SUMMARY.*contexts' "$tmp/log")"
    python3 -I sites.py "$tmp/log" $group
  done
}
{
  echo "# $(date -u +%FT%TZ)"
  rustc -Vv | grep -E '^rustc|^host|^LLVM' | sed 's/^/# /'
  docker run --rm zenvoy-valgrind-spike valgrind --version | sed 's/^/# /'
  cargo tree --locked -e normal --prefix none -f '{p} {f}' | grep -E '^(alloy-signer-local|k256|ecdsa|elliptic-curve|rfc6979|crypto-bigint) v' | sed 's/ (\*)//; s/^/# /' | sort -u
  echo "# count, kind, call stack from the innermost source line"
  run "opt-level 3" stacks CARGO_PROFILE_RELEASE_OPT_LEVEL=3
  run "opt-level 3, fat LTO, one codegen unit" stacks CARGO_PROFILE_RELEASE_LTO=fat CARGO_PROFILE_RELEASE_CODEGEN_UNITS=1
  run "opt-level s" stacks CARGO_PROFILE_RELEASE_OPT_LEVEL=s
  run "opt-level 3, overflow checks on (by file)" files CARGO_PROFILE_RELEASE_OVERFLOW_CHECKS=true
} >output/ct.txt
# The last build reports one branch at neg_mod.rs:10, the line of the subtraction. This shows which instruction it is.
objdump -d -C --no-show-raw-insn "$target/release/ct" |
  awk '/^[0-9a-f]+ <.*Scalar as core::ops::arith::Neg>::neg>:/{p=1} p&&/^$/{exit} p' | sed 's/[ \t]*$//' >output/neg-disassembly.txt
