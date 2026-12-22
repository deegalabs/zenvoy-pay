#!/usr/bin/env python3
"""Compares the Zcash pins and the Rust toolchain with another checkout (Zenvoy402).

usage: compare-pins.py <this repository> <other repository>

Exits non-zero on any difference, and on anything it cannot read.
"""

import sys
import tomllib
from pathlib import Path

CRATES = ["zcash_client_backend", "zcash_client_sqlite", "zcash_keys", "orchard"]


def pins(root: Path) -> dict[str, str]:
    manifest = tomllib.loads((root / "Cargo.toml").read_text())
    if "patch" in manifest or "replace" in manifest:
        sys.exit(f"{root}: a [patch] or [replace] table can replace a pinned crate")
    dependencies = manifest["workspace"]["dependencies"]
    found = {}
    for crate in CRATES:
        spec = dependencies[crate]
        version = spec if isinstance(spec, str) else spec["version"]
        if not version.startswith("="):
            sys.exit(f"{root}: {crate} is not an exact pin: {version}")
        found[crate] = version
    toolchain = tomllib.loads((root / "rust-toolchain.toml").read_text())
    found["rust toolchain"] = toolchain["toolchain"]["channel"]
    return found


def main() -> None:
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    ours, theirs = (pins(Path(p)) for p in sys.argv[1:])
    different = [name for name in ours if ours[name] != theirs[name]]
    for name in ours:
        mark = "DIFFERENT" if name in different else "equal"
        print(f"{name}: here {ours[name]}, Zenvoy402 {theirs[name]}: {mark}")
    if different:
        sys.exit("pins differ; a person resolves it in both repositories")


if __name__ == "__main__":
    main()
