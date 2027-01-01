#!/usr/bin/env python3
"""Tests check-repo.sh: changes a copy of the repository and checks what is refused."""

import re
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

CI = ".github/workflows/ci.yml"
MEMBER = "crates/core/Cargo.toml"
VECTOR = "spec/vectors/x402/reject-amount-zero.json"
PROOF = "evidence/PROOF.md"
# In two parts, so that this file passes the check it tests.
Q = "quantum"

# (what changes, file, text to replace or None to append, new text)
REFUSED = [
    ("a tag", CI, "- uses: actions/checkout@", "- uses: actions/checkout@v5 #"),
    ("an escaped key", CI, "- uses: actions", '- "\\u0075ses": actions'),
    ("an escaped key in a list", CI, "- uses: actions", '- !!str "\\u0075ses": actions'),
    ("a folded key", CI, "- uses: actions", '- "us\\\n        es": actions'),
    ("a phrase", "README.md", None, f"\nIt is {Q.upper()}-safe.\n"),
    ("a phrase over two lines", "README.md", None, f"\n> It is {Q}-\n> safe.\n"),
    ("a phrase with another dash", "README.md", None, f"\nIt is {Q}\u2011safe.\n"),
    ("a term with a capital", ".github/ci/banned-terms.txt", None, "Zenvoy\n"),
    ("an empty term", ".github/ci/banned-terms.txt", None, "\n"),
    ("a pin from git", "Cargo.toml", 'orchard = "=0.17.0"',
     'orchard = { version = "=0.17.0", git = "https://example.com" }'),
    ("a loose pin", "Cargo.toml", 'orchard = "=0.17.0"', 'orchard = "0.17.0"'),
    ("a patch", "Cargo.toml", None, "\n[patch.crates-io]\n"),
    ("a patch in the cargo config", ".cargo/config.toml", None, "\n[patch.crates-io]\n"),
    ("another source in the cargo config", ".cargo/config.toml", None, '\n[source.crates-io]\nreplace-with = "x"\n'),
    ("a member's own pin", MEMBER, "\n[dependencies]\n", '\n[dependencies]\norchard = "0.16"\n'),
    ("a renamed pin", MEMBER, "\n[dev-dependencies]\n",
     '\n[dev-dependencies]\no = { package = "orchard", version = "=0.17.0" }\n'),
    ("another locked version", "Cargo.lock", 'name = "orchard"\nversion = "0.17.0"',
     'name = "orchard"\nversion = "0.16.0"'),
    ("another lock source", "Cargo.lock",
     'name = "orchard"\nversion = "0.17.0"\nsource = "registry+https://github.com/rust-lang/crates.io-index"',
     'name = "orchard"\nversion = "0.17.0"\nsource = "registry+https://example.com/index"'),
    ("a changed vector", VECTOR, None, "\n"),
    ("a changed vendored text", "spec/x402-zcash-client.md", "MUST NOT contain the URL", "MAY contain the URL"),
    ("a changed hash", PROOF, "`0x62c548cb", "`0x62c548cc"),
    ("a hash cut short", PROOF, "930b0f75f6`", "930b0f75f`"),
    ("a hash whose row links another file", PROOF,
     "930b0f75f6` ([note](../docs/spikes/2026-12-22-bsc-testnet-evm-target.md))", "930b0f75f6` ([note](README.md))"),
    ("a row that links the index itself", PROOF,
     "930b0f75f6` ([note](../docs/spikes/2026-12-22-bsc-testnet-evm-target.md))", "930b0f75f6` ([note](PROOF.md))"),
    ("a changed address in the commands", PROOF, "\nMERCHANT=0x393E", "\nMERCHANT=0x393F"),
    ("a link to no file", PROOF, "(2026-12-22-bsc-testnet-funding.md)", "(2026-12-23-bsc-testnet-funding.md)"),
]
# Files that must be tracked and hold text. The same list, in the same order, as in check-repo.sh.
REQUIRED = ["README.md", "CONTRIBUTING.md", "SECURITY.md", "LICENSE-MIT", "LICENSE-APACHE",
            ".github/pull_request_template.md", ".gitattributes", ".gitignore", ".claude/settings.json"]
ACCEPTED = [
    ("a heading before a paragraph", "README.md", None, f"\n## Post-{Q}\n\nWallet notes.\n"),
    ("a pin of the workspace", MEMBER, "\n[dependencies]\n", "\n[dependencies]\norchard.workspace = true\n"),
    ("a shell line continuation", CI, "run: .github/ci/check-repo.sh",
     'run: |\n          echo "a" \\\n            "b"'),
]


def run(repo: Path) -> subprocess.CompletedProcess:
    subprocess.run(["git", "-C", repo, "add", "-A"], check=True)
    return subprocess.run([repo / ".github/ci/check-repo.sh"], cwd=repo, capture_output=True, text=True)


def main() -> None:
    root = Path(__file__).resolve().parents[2]
    listed = subprocess.run(["git", "-C", root, "ls-files", "-z"], check=True, capture_output=True, text=True)
    wrong = []
    with tempfile.TemporaryDirectory() as tmp:
        repo = Path(tmp)
        for name in filter(None, listed.stdout.split("\0")):
            if (root / name).is_file():
                (repo / name).parent.mkdir(parents=True, exist_ok=True)
                shutil.copy2(root / name, repo / name)
        subprocess.run(["git", "init", "-q", repo], check=True)
        cases = [("nothing", "README.md", None, "", 0)]
        cases += [(*c, 1) for c in REFUSED] + [(*c, 0) for c in ACCEPTED]
        for what, name, old, new, expected in cases:
            path = repo / name
            before = path.read_text()
            if old is not None and old not in before:
                sys.exit(f"{what}: {name} no longer holds the text to replace")
            path.write_text(before + new if old is None else before.replace(old, new, 1))
            result = run(repo)
            if result.returncode != expected:
                wrong.append(what)
                print(f"{what}: exit {result.returncode}, expected {expected}\n{result.stdout}{result.stderr}")
            path.write_text(before)
        for name in REQUIRED:
            path = repo / name
            if not path.is_file():
                sys.exit(f"{name} is not in the repository")
            before = path.read_bytes()
            exclude = repo / ".git/info/exclude"
            for what in ("missing", "empty", "blank", "a link", "not tracked"):
                if what == "missing":
                    path.unlink()
                elif what == "a link":
                    path.unlink()
                    path.symlink_to(repo / "Cargo.toml")
                elif what == "empty":
                    path.write_bytes(b"")
                elif what == "blank":
                    path.write_bytes(b" \n\t\n")
                else:
                    exclude.parent.mkdir(exist_ok=True)
                    exclude.write_text(f"/{name}\n")
                    subprocess.run(["git", "-C", repo, "rm", "-q", "-f", "--cached", "--", name], check=True)
                result = run(repo)
                exclude.unlink(missing_ok=True)
                if result.returncode != 1 or f"{name}: missing or empty" not in result.stdout:
                    wrong.append(f"{name} {what}")
                    print(f"{name} {what}: exit {result.returncode}\n{result.stdout}{result.stderr}")
                path.unlink(missing_ok=True)
                path.write_bytes(before)
    script = (root / ".github/ci/check-repo.sh").read_text().replace("\\\n", " ")
    in_script = re.search(r"for file in (.*?); do", script).group(1).split()
    if in_script != REQUIRED:
        sys.exit(f"check-repo.sh requires {in_script}, the test expects {REQUIRED}")
    total = len(cases) + 5 * len(REQUIRED)
    if wrong:
        sys.exit(f"{len(wrong)} of {total} cases failed")
    print(f"{total} cases pass")


if __name__ == "__main__":
    main()
