#!/usr/bin/env bash
# Checks on tracked files that need only git and Python 3.11 or later:
# - no phrase of banned-terms.txt in any other tracked file;
# - every action of every workflow is pinned by full commit SHA;
# - nothing in the repository can replace a Zcash pin;
# - the vendored vectors and the vendored spec text are the files that were vendored;
# - every hash and address in a table of evidence/PROOF.md is in a file that its row links;
# - the project files that a reader looks for are tracked and not empty.
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"

fail=0

.github/ci/banned-phrases.py || fail=1
.github/ci/compare-pins.py . || fail=1
.github/ci/check-proof.py || fail=1

status=0
# Every line that is not a comment and holds the word, so unusual YAML is refused, not missed.
uses=$(git grep -n -E '^[[:space:]]*([^#[:space:]].*)?\buses\b' -- '.github/*.yml' '.github/*.yaml') || status=$?
[ "$status" -eq 0 ] || { echo "no workflow action found"; exit 1; }
if grep -vE '^[^:]+:[0-9]+: +(- )?uses: [A-Za-z0-9_./-]+@[0-9a-f]{40} # v[0-9]+\.[0-9]+\.[0-9]+$' <<<"$uses"; then
  echo "action not pinned as 'uses: owner/name@<40 hex> # vX.Y.Z'"
  fail=1
fi
# A coded character, or any escape in a quoted key, can spell a word that the search above does not see.
status=0
git grep -n -E '\\[uUx][0-9a-fA-F]|(^|[{,?-])[[:space:]]*"[^"]*\\' -- '.github/*.yml' '.github/*.yaml' || status=$?
case $status in
  0) echo "no coded character in a workflow, and no backslash in a quoted key"; fail=1 ;;
  1) ;;
  *) echo "git grep failed"; exit "$status" ;;
esac

vectors=$(cd spec/vectors && find x402 -type f -print0 | LC_ALL=C sort -z | xargs -0 sha256sum)
if ! diff spec/vectors/x402.sha256 - <<<"$vectors"; then
  echo "spec/vectors/x402 is not what spec/vectors/x402.sha256 lists"
  fail=1
fi
if ! (cd spec && sha256sum --check --strict --quiet x402-zcash-client.sha256); then
  echo "spec/x402-zcash-client.md is not the text that was vendored"
  fail=1
fi

for file in README.md CONTRIBUTING.md SECURITY.md LICENSE-MIT LICENSE-APACHE \
  .github/pull_request_template.md .gitattributes .gitignore .claude/settings.json; do
  # Tracked under exactly this name, a regular file, and holding more than white space.
  if [ "$(git ls-files -- "$file")" != "$file" ] || [ -L "$file" ] || ! [ -f "$file" ] ||
    ! grep -q '[^[:space:]]' "$file"; then
    echo "$file: missing or empty"
    fail=1
  fi
done

exit "$fail"
