#!/usr/bin/env python3
"""Checks the Zcash pins and the Rust toolchain, and compares them with another checkout.

usage: compare-pins.py <this repository> [<Zenvoy402 checkout>]

With one argument it checks only that nothing in this repository can replace a pin. It exits
non-zero on any difference, and on anything it cannot read.
"""

import subprocess
import sys
import tomllib
from pathlib import Path

CRATES = ["zcash_client_backend", "zcash_client_sqlite", "zcash_keys", "orchard"]
CRATES_IO = "registry+https://github.com/rust-lang/crates.io-index"
# `git`, `path`, `registry` and the like would replace the published crate under the same version.
ALLOWED_KEYS = {"version", "features", "default-features"}


def read(path: Path) -> dict:
    return tomllib.loads(path.read_text())


def pins(root: Path) -> dict[str, str]:
    manifest = read(root / "Cargo.toml")
    if "patch" in manifest or "replace" in manifest:
        sys.exit(f"{root}: a [patch] or [replace] table can replace a pinned crate")
    dependencies = manifest["workspace"]["dependencies"]
    found = {}
    for crate in CRATES:
        spec = dependencies[crate]
        spec = {"version": spec} if isinstance(spec, str) else spec
        if other := set(spec) - ALLOWED_KEYS:
            sys.exit(f"{root}: {crate} may not set {sorted(other)}")
        if not spec["version"].startswith("="):
            sys.exit(f"{root}: {crate} is not an exact pin: {spec['version']}")
        found[crate] = spec["version"]
    found["rust toolchain"] = read(root / "rust-toolchain.toml")["toolchain"]["channel"]
    return found


def dependency_tables(table: dict):
    """Every dependency table of a manifest, at any depth."""
    for key, value in table.items():
        if isinstance(value, dict):
            if key.replace("_", "-").endswith("dependencies"):
                yield value
            else:
                yield from dependency_tables(value)


def check_nothing_replaces(root: Path, ours: dict[str, str]) -> None:
    listed = subprocess.run(
        ["git", "-C", root, "ls-files", "-z", "--cached", "--others", "--exclude-standard"],
        check=True, capture_output=True, text=True,
    ).stdout.split("\0")
    files = [f for f in listed if f and (root / f).is_file()]
    for name in files:
        # A spike is a workspace of its own and no part of the product.
        if name.startswith("spikes/"):
            continue
        if name.endswith("Cargo.toml") and name != "Cargo.toml":
            for table in dependency_tables(read(root / name)):
                for key, spec in table.items():
                    spec = spec if isinstance(spec, dict) else {}
                    if spec.get("package", key) in CRATES and spec.get("workspace") is not True:
                        sys.exit(f"{name}: {key} must be taken with `workspace = true`")
        if name.endswith((".cargo/config.toml", ".cargo/config")):
            if found := {"patch", "paths", "source"} & set(read(root / name)):
                sys.exit(f"{name}: {sorted(found)} can replace a pinned crate")
    for package in read(root / "Cargo.lock")["package"]:
        crate = package["name"]
        if crate in CRATES:
            got = (f"={package['version']}", package.get("source"))
            if got != (ours[crate], CRATES_IO):
                sys.exit(f"Cargo.lock: {crate} is {got}, not {ours[crate]} from crates.io")


def main() -> None:
    if len(sys.argv) not in (2, 3):
        sys.exit(__doc__)
    here = Path(sys.argv[1])
    ours = pins(here)
    check_nothing_replaces(here, ours)
    if len(sys.argv) == 2:
        return
    theirs = pins(Path(sys.argv[2]))
    different = [name for name in ours if ours[name] != theirs[name]]
    for name in ours:
        mark = "DIFFERENT" if name in different else "equal"
        print(f"{name}: here {ours[name]}, Zenvoy402 {theirs[name]}: {mark}")
    if different:
        sys.exit("pins differ; a person resolves it in both repositories")


if __name__ == "__main__":
    main()
