#!/usr/bin/env python3
"""Fails when a tracked file holds a phrase of banned-terms.txt.

Case, line breaks, repeated spaces, comment markers and the kind of dash make no difference. A
claim in other words is left to review.
"""

import re
import subprocess
import sys
from pathlib import Path

LIST = ".github/ci/banned-terms.txt"


def plain(data: bytes) -> str:
    # Without its zero bytes, UTF-16 text reads as ASCII.
    text = data.replace(b"\0", b"").decode("utf-8", "replace").lower()
    text = re.sub("[\u00ad\u200b-\u200d\u2060\ufeff]", "", text)
    text = re.sub("[\u2010-\u2015\u2212]", "-", text)
    # A line break and the comment or quote marker that starts the next line.
    text = re.sub(r"\s*\n[ \t]*(?://[/!]?|#+|\*|>|--)?\s*", " ", text)
    return re.sub(r"- ", "-", re.sub(r"\s+", " ", text))


def main() -> None:
    terms = Path(LIST).read_text().splitlines()
    if not terms or any(not t.strip() for t in terms):
        sys.exit(f"{LIST} is empty or has an empty line")
    listed = subprocess.run(["git", "ls-files", "-z"], check=True, capture_output=True, text=True)
    found = False
    for name in filter(None, listed.stdout.split("\0")):
        path = Path(name)
        if name == LIST or not path.is_file():
            continue
        text = plain(path.read_bytes())
        for term in terms:
            if term in text:
                print(f"{name}: banned phrase: {term}")
                found = True
    if found:
        sys.exit(1)


if __name__ == "__main__":
    main()
