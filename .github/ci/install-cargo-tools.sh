#!/usr/bin/env bash
# Installs the pinned cargo-deny and cargo-audit releases for Linux x86_64 into the directory given
# as argument.
set -euo pipefail

deny=0.22.3
deny_sha256=f035cdae94653ba549241b4ef9e442b35649e9f7f5c1ee462381571763a9ff8c
audit=0.22.2
audit_sha256=7fb9497f8594b389e5fce5ef9b92db08432996895b2e0c5a0167a69ed445c428

dir=${1:?usage: install-cargo-tools.sh <directory>}
mkdir -p "$dir"
archive=$(mktemp)
trap 'rm -f "$archive"' EXIT

install() { # <binary> <name of the archive's directory> <sha256> <url>
  curl -sSfL --retry 3 -o "$archive" "$4"
  echo "$3  $archive" | sha256sum -c -
  tar -C "$dir" --strip-components=1 -xzf "$archive" "$2/$1"
  "$dir/$1" --version
}

name=cargo-deny-$deny-x86_64-unknown-linux-musl
install cargo-deny "$name" "$deny_sha256" \
  "https://github.com/EmbarkStudios/cargo-deny/releases/download/$deny/$name.tar.gz"
name=cargo-audit-x86_64-unknown-linux-musl-v$audit
install cargo-audit "$name" "$audit_sha256" \
  "https://github.com/rustsec/rustsec/releases/download/cargo-audit%2Fv$audit/$name.tgz"
