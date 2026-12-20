#!/usr/bin/env bash
# Populate this optional workspace only. Never build an unverified download.
set -euo pipefail
cd -- "$(dirname -- "$0")"
rev=1009efd55b938f3e7c7e04d2ca19e4e54b2d389d # rust-v0.178.0
sha=6c817dbe3fe4cc64704ffbc9a6fc827d93e21850b06987caaaffae0baf5a0f00
if [[ -e upstream || -L upstream ]]; then
    printf '%s\n' 'upstream already exists; use a clean checkout' >&2
    exit 1
fi
mkdir -p target
tmp=$(mktemp -d target/source.XXXXXXXX)
trap 'rm -rf -- "$tmp"' EXIT
curl --proto '=https' --proto-redir '=https' -fsSL --max-time 180 "https://codeload.github.com/openai/codex/tar.gz/$rev" -o "$tmp/source.tar.gz"
printf '%s  %s\n' "$sha" "$tmp/source.tar.gz" | sha256sum --check -
tar --no-same-owner -xzf "$tmp/source.tar.gz" -C "$tmp"
mv -T -- "$tmp/codex-$rev" upstream
