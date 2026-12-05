#!/usr/bin/env bash
# Builds the static (musl) binaries of a commit for x86_64 and aarch64, signs them with minisign and
# publishes a GitHub release. The build runs in its own worktree, so the working copy stays untouched and
# the release is exactly the commit; the version is stamped there only.
# Usage: release/release.sh <version> [--stable] [<rev>]   (default rev: origin/main; without --stable,
# a prerelease, the `latest` channel)
# Needs cargo-zigbuild and zig (cross builds) and minisign. The key is ~/.minisign/tmrw.key (MINISIGN_KEY),
# its public half crates/tmrw/minisign.pub; create the pair once with
#   minisign -G -W -p crates/tmrw/minisign.pub -s ~/.minisign/tmrw.key
set -euo pipefail
version="${1:?usage: release.sh <version> [--stable] [<rev>]}"
shift
mark=(--prerelease)
rev=origin/main
for arg in "$@"; do
  case "$arg" in
    --stable) mark=(--latest) ;;
    *) rev="$arg" ;;
  esac
done
key="${MINISIGN_KEY:-$HOME/.minisign/tmrw.key}"
root="$(cd "$(dirname "$0")/.." && pwd)"
work="${TMRW_RELEASE_DIR:-$HOME/.cache/tmrw-release}"

git -C "$root" fetch -q origin
if [ -e "$work/.git" ]; then
  git -C "$work" checkout -q --force --detach "$rev"
  git -C "$work" clean -qfd
else
  git -C "$root" worktree add -q --detach "$work" "$rev"
fi
cd "$work"
commit="$(git rev-parse HEAD)"
sed -i "0,/^version = \".*\"/s//version = \"$version\"/" Cargo.toml

out="$work/target/release-assets"
rm -rf "$out"
mkdir -p "$out"
assets=()
for arch in x86_64 aarch64; do
  target="$arch-unknown-linux-musl"
  nice -n 19 cargo zigbuild -j 6 --profile dist --target "$target" -p tmrw
  name="tmrw-$target"
  cp "target/$target/dist/tmrw" "$out/$name"
  minisign -S -s "$key" -m "$out/$name" -x "$out/$name.minisig" -t "tmrw $version $target $commit"
  assets+=("$out/$name" "$out/$name.minisig")
done
git checkout -q -- Cargo.toml Cargo.lock

gh release create "v$version" "${assets[@]}" --repo tomorrow-dev/tomorrow-code --target "$commit" \
  --title "tmrw $version" --notes "tmrw $version ($commit)" "${mark[@]}"
