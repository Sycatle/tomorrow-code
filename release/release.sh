#!/usr/bin/env bash
# Builds the musl binary on this machine, signs it with minisign and publishes a GitHub release.
# Usage: release/release.sh <version> [--stable]   (a release without --stable is a prerelease)
# The public key is crates/tmrw/minisign.pub; create the pair once with
#   minisign -G -p crates/tmrw/minisign.pub -s ~/.minisign/tmrw.key
set -euo pipefail
version="${1:?usage: release.sh <version> [--stable]}"
mark=(--prerelease)
[[ "${2:-}" == "--stable" ]] && mark=()
arch="$(uname -m)"
target="${arch}-unknown-linux-musl"
name="tmrw-${arch}-unknown-linux-musl"
key="${MINISIGN_KEY:-$HOME/.minisign/tmrw.key}"
cd "$(dirname "$0")/.."
cargo build --release --target "$target" -p tmrw
out="target/release-assets"
mkdir -p "$out"
cp "target/$target/release/tmrw" "$out/$name"
minisign -S -s "$key" -m "$out/$name" -x "$out/$name.minisig"
gh release create "v$version" "$out/$name" "$out/$name.minisig" \
  --repo Sycatle/tomorrow-code --title "tmrw $version" --notes "tmrw $version" "${mark[@]}"
