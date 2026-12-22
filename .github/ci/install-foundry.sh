#!/usr/bin/env bash
# Installs the pinned Foundry release for Linux x86_64 into the directory given as argument, and
# fails when the archive or the installed version is not the pinned one.
set -euo pipefail

version=1.11.0
sha256=efd0d8fedb6d8d07c33a66ce3743fe146b63d5f7f673f3e5b77538a0e9088b99

dir=${1:?usage: install-foundry.sh <directory>}
mkdir -p "$dir"
archive=$(mktemp)
trap 'rm -f "$archive"' EXIT
curl -sSfL --retry 3 -o "$archive" \
  "https://github.com/foundry-rs/foundry/releases/download/v${version}/foundry_v${version}_linux_amd64.tar.gz"
echo "$sha256  $archive" | sha256sum -c -
tar -C "$dir" -xzf "$archive" forge cast anvil

installed=$("$dir/forge" --version | head -n 1)
echo "$installed"
case "$installed" in
  "forge Version: $version" | "forge Version: $version-"*) ;;
  *) echo "expected Foundry $version"; exit 1 ;;
esac
