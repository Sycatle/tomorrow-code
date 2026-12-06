#!/usr/bin/env bash
# Builds the working copy in release mode and installs it as ~/.local/bin/tmrw, labelled
# X.Y.Z-dev+<sha>[.dirty] (crates/tmrw/build.rs); the daemon replaces it with the next nightly.
# Usage: release/install-dev.sh
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"
unset TMRW_VERSION
nice -n 19 cargo build -j 6 --release -p tmrw
mkdir -p "$HOME/.local/bin"
install -m 755 target/release/tmrw "$HOME/.local/bin/tmrw.new"
mv -f "$HOME/.local/bin/tmrw.new" "$HOME/.local/bin/tmrw"
"$HOME/.local/bin/tmrw" --version
