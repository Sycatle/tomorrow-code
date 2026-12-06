#!/usr/bin/env bash
# Computes the versions of tmrw from git (decision « Versions automatiques », 2026-12-06). Read only.
# Usage: release/version.sh next [<rev>]        the next stable X.Y.Z
#        release/version.sh nightly [<rev>]     X.Y.Z-nightly.N, N = last nightly tag of X.Y.Z + 1
#        release/version.sh changelog [<rev>]   the CHANGELOG.md section of the next stable
#        release/version.sh dev                 X.Y.Z-dev+<sha>[.dirty] of the working copy
# The last stable is the last tag vX.Y.Z without suffix; without one, the version of Cargo.toml is the
# first stable, not yet published. From the conventional commits since it: `!` or BREAKING → major
# (minor in 0.x), feat → minor, anything else → patch.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
cmd="${1:?usage: version.sh next|nightly|changelog|dev [<rev>]}"
rev="${2:-HEAD}"

last_stable() {
  git -C "$root" tag --merged "$rev" --list 'v*' | { grep -E '^v[0-9]+\.[0-9]+\.[0-9]+$' || true; } | sort -V | tail -n 1
}

subjects() {
  local tag
  tag="$(last_stable)"
  if [ -n "$tag" ]; then
    git -C "$root" log --format='%s%x1f%b%x1e' "$tag..$rev"
  else
    git -C "$root" log --format='%s%x1f%b%x1e' "$rev"
  fi
}

next() {
  local tag
  tag="$(last_stable)"
  if [ -z "$tag" ]; then
    git -C "$root" show "$rev:Cargo.toml" | sed -n 's/^version = "\(.*\)"/\1/p' | head -n 1
    return
  fi
  local bump
  bump="$(subjects | awk 'BEGIN { RS = "\x1e"; FS = "\x1f"; level = 0 }
    NF == 0 { next }
    { sub(/^\n+/, "", $1) }
    $1 == "" { next }
    $1 ~ /^[a-z]+(\([^)]*\))?!:/ || $2 ~ /BREAKING[ -]CHANGE/ { level = 3; next }
    $1 ~ /^feat(\([^)]*\))?:/ { if (level < 2) level = 2; next }
    { if (level < 1) level = 1 }
    END { print level }')"
  local major minor patch
  IFS=. read -r major minor patch <<<"${tag#v}"
  if [ "$bump" = 3 ] && [ "$major" = 0 ]; then bump=2; fi
  case "$bump" in
    3) echo "$((major + 1)).0.0" ;;
    2) echo "$major.$((minor + 1)).0" ;;
    1) echo "$major.$minor.$((patch + 1))" ;;
    *) echo "$major.$minor.$patch" ;;
  esac
}

case "$cmd" in
  next) next ;;
  nightly)
    base="$(next)"
    last="$(git -C "$root" tag --list "v$base-nightly.*" | sed -n "s/^v$base-nightly\.\([0-9]\{1,7\}\)$/\1/p" | sort -n | tail -n 1)"
    echo "$base-nightly.$((${last:-0} + 1))"
    ;;
  changelog)
    subjects | awk -v version="$(next)" -v date="$(date -u +%F)" 'BEGIN { RS = "\x1e"; FS = "\x1f" }
      { sub(/^\n+/, "", $1) }
      $1 == "" { next }
      $1 ~ /^feat(\([^)]*\))?!?:/ { features = features "- " $1 "\n"; next }
      $1 ~ /^fix(\([^)]*\))?!?:/ { fixes = fixes "- " $1 "\n"; next }
      $1 ~ /^(docs|chore|test|style)(\([^)]*\))?!?:/ { next }
      { other = other "- " $1 "\n" }
      END {
        printf "## %s (%s)\n", version, date
        if (features != "") printf "\n### Features\n\n%s", features
        if (fixes != "") printf "\n### Fixes\n\n%s", fixes
        if (other != "") printf "\n### Other\n\n%s", other
      }'
    ;;
  dev)
    sha="$(git -C "$root" rev-parse --short HEAD)"
    dirty=""
    git -C "$root" diff --quiet HEAD -- 2>/dev/null || dirty=".dirty"
    echo "$(next)-dev+$sha$dirty"
    ;;
  *)
    echo "usage: version.sh next|nightly|changelog|dev [<rev>]" >&2
    exit 2
    ;;
esac
