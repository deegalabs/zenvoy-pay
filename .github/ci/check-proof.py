#!/usr/bin/env python3
"""Fails when evidence/PROOF.md and the files it links disagree.

A table row that holds a hash or an address must link a file that holds it too. Outside the tables,
it must be one of the rows. Every linked file must exist. No network is asked: whether a transaction
is on the chain is for the commands of that file.
"""

import re
import sys
from pathlib import Path

PROOF = Path("evidence/PROOF.md")


def main() -> None:
    errors, in_rows, outside = [], set(), []
    lines = PROOF.read_text().splitlines()
    for number, line in enumerate(lines, 1):
        cited = ""
        for target in re.findall(r"\]\(([^)#]+)[^)]*\)", line):
            path = PROOF.parent / target
            if path.resolve() == PROOF.resolve():
                errors.append(f"{number}: links this file as its own proof")
            elif path.is_file():
                cited += path.read_text().lower()
            elif not path.is_dir():
                errors.append(f"{number}: {target} does not exist")
        # Any long run, so that a hash cut short or with a digit too many is not skipped.
        for value in re.findall(r"\b(?:0x)?[0-9a-f]{16,}\b", line.lower()):
            if not line.startswith("|"):
                outside.append((number, value))
                continue
            in_rows.add(value)
            if not re.search(rf"\b{value}\b", cited):
                errors.append(f"{number}: no file linked in this row holds {value}")
    errors += [f"{n}: {value} is in no row" for n, value in outside if value not in in_rows]
    if not in_rows:
        errors.append("no hash found")
    if errors:
        sys.exit("\n".join(f"{PROOF}:{e}" for e in errors))


if __name__ == "__main__":
    main()
