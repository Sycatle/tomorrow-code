#!/bin/sh
# Installs tmrw on a Linux host (x86_64 or aarch64) and keeps it up to date:
#   curl -fsSL https://raw.githubusercontent.com/tomorrow-dev/tomorrow-code/main/release/install.sh | sh
# TMRW_CHANNEL: `latest` (default, the nightlies), `stable`, or a version, which freezes it.
# TMRW_NO_DAEMON=1: no background service, so no automatic updates.
set -eu

repo=tomorrow-dev/tomorrow-code
key=RWQvmsEeD/H4yeZNL6KkQ9FjdbfBDNIfE97HanMNGnWqUvtfgdaLh4aM
channel=${TMRW_CHANNEL:-latest}
bin_dir=$HOME/.local/bin

fail() {
  echo "tmrw: $*" >&2
  exit 1
}

[ "$(uname -s)" = Linux ] || fail "Linux only for now (this host runs $(uname -s))."
case "$(uname -m)" in
  x86_64 | amd64) arch=x86_64 ;;
  aarch64 | arm64) arch=aarch64 ;;
  *) fail "no build for $(uname -m): x86_64 and aarch64 only." ;;
esac
command -v curl >/dev/null || fail "curl is required."

api=https://api.github.com/repos/$repo/releases
tag_of() {
  sed -n 's/.*"tag_name": *"\([^"]*\)".*/\1/p' | head -n 1
}
case "$channel" in
  latest) tag=$(curl -fsSL "$api?per_page=1" | tag_of) ;;
  stable) tag=$(curl -fsSL "$api/latest" | tag_of) ;;
  *) tag=v${channel#v} ;;
esac
[ -n "$tag" ] || fail "no release found on the $channel channel."

asset=tmrw-$arch-unknown-linux-musl
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
echo "Downloading tmrw ${tag#v} ($arch)..."
curl -fsSL -o "$tmp/tmrw" "https://github.com/$repo/releases/download/$tag/$asset"
curl -fsSL -o "$tmp/tmrw.minisig" "https://github.com/$repo/releases/download/$tag/$asset.minisig"
if command -v minisign >/dev/null; then
  minisign -Vq -P "$key" -m "$tmp/tmrw" -x "$tmp/tmrw.minisig" || fail "bad signature, nothing installed."
else
  echo "minisign is not installed: the download is trusted on HTTPS; tmrw checks the signature of every update."
fi
chmod 755 "$tmp/tmrw"
"$tmp/tmrw" --version >/dev/null || fail "the binary does not run on this host."

mkdir -p "$bin_dir"
mv "$tmp/tmrw" "$bin_dir/tmrw"
tmrw=$bin_dir/tmrw
echo "Installed $("$tmrw" --version) in $tmrw"

case "$channel" in
  latest | stable) "$tmrw" config set autoUpdatesChannel "$channel" >/dev/null ;;
  *)
    if "$tmrw" config set autoUpdates false >/dev/null 2>&1; then
      echo "Version frozen: automatic updates are off."
    else
      echo "This version cannot freeze itself: the service will update it unless its unit sets DISABLE_AUTOUPDATER=1 (systemctl --user edit tmrw)."
    fi
    ;;
esac

if [ "${TMRW_NO_DAEMON:-}" = 1 ]; then
  echo "No background service: run 'tmrw update' to update."
elif [ -e "${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user/tmrw.service" ]; then
  if "$tmrw" daemon restart >/dev/null 2>&1; then
    echo "The background service now runs this version; running sessions carry on."
  else
    echo "The background service is installed: run 'tmrw daemon restart' to run this version."
  fi
elif command -v systemctl >/dev/null && systemctl --user show-environment >/dev/null 2>&1; then
  "$tmrw" daemon install
  echo "The background service updates tmrw by itself (autoUpdates, autoUpdatesChannel)."
else
  echo "No systemd user session here: run 'tmrw daemon install' from a login session for automatic updates."
fi

case ":$PATH:" in
  *":$bin_dir:"*) ;;
  *) echo "Add $bin_dir to your PATH, for example: echo 'export PATH=\"\$HOME/.local/bin:\$PATH\"' >> ~/.profile" ;;
esac
