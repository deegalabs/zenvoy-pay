#!/usr/bin/env bash
# Checks on tracked files that need no toolchain:
# - no phrase of banned-terms.txt, in any case, in any other tracked file. It matches within one
#   line; a claim in other words, or split over two lines, is left to review;
# - every action of every workflow is pinned by full commit SHA.
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"

list=.github/ci/banned-terms.txt
[ -s "$list" ] || { echo "$list is missing or empty"; exit 1; }
if grep -qE '^[[:space:]]*$' "$list"; then
  echo "$list has an empty line, which matches everything"
  exit 1
fi

fail=0

# git grep: 0 found, 1 not found, anything else is an error.
status=0
git grep -n -i -F -f "$list" -- . ":(exclude)$list" || status=$?
case $status in
  0) echo "banned phrase found (list: $list)"; fail=1 ;;
  1) ;;
  *) echo "git grep failed"; exit "$status" ;;
esac

status=0
# Every line that is not a comment and holds the word, so unusual YAML is refused, not missed.
uses=$(git grep -n -E '^[[:space:]]*([^#[:space:]].*)?\buses\b' -- '.github/*.yml' '.github/*.yaml') || status=$?
[ "$status" -eq 0 ] || { echo "no workflow action found"; exit 1; }
if grep -vE '^[^:]+:[0-9]+: +(- )?uses: [A-Za-z0-9_./-]+@[0-9a-f]{40} # v[0-9]+\.[0-9]+\.[0-9]+$' <<<"$uses"; then
  echo "action not pinned as 'uses: owner/name@<40 hex> # vX.Y.Z'"
  fail=1
fi

exit "$fail"
