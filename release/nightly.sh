#!/usr/bin/env bash
# The nightly: when origin/main has moved since the last release, runs the full guard on it (fmt,
# clippy, tests) and, when green, publishes it on the `latest` channel with release.sh. A red commit
# is not guarded twice. Run every 3 h by the user timer `tmrw-nightly` on the release machine.
# Usage: release/nightly.sh            one pass
#        release/nightly.sh install    writes and starts the timer
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
work="${TMRW_RELEASE_DIR:-$HOME/.cache/tmrw-release}"
state="${XDG_STATE_HOME:-$HOME/.local/state}/tmrw-release"
mkdir -p "$state"

if [ "${1:-}" = install ]; then
  units="${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user"
  mkdir -p "$units"
  cat >"$units/tmrw-nightly.service" <<EOF
[Unit]
Description=tmrw nightly: full guard, then a signed release when green

[Service]
Type=oneshot
ExecStart=$root/release/nightly.sh
Environment=PATH=$HOME/.cargo/bin:$HOME/.local/bin:/usr/local/bin:/usr/bin:/bin
Nice=19
IOSchedulingClass=idle
EOF
  cat >"$units/tmrw-nightly.timer" <<EOF
[Unit]
Description=tmrw nightly every 3 hours

[Timer]
OnCalendar=00/3:00
Persistent=true

[Install]
WantedBy=timers.target
EOF
  systemctl --user daemon-reload
  systemctl --user enable --now tmrw-nightly.timer
  systemctl --user list-timers tmrw-nightly.timer --no-pager
  exit 0
fi

git -C "$root" fetch -q origin
commit="$(git -C "$root" rev-parse origin/main)"
released="$(gh api 'repos/tomorrow-dev/tomorrow-code/releases?per_page=1' -q '.[0].target_commitish' 2>/dev/null || true)"
if [ "$commit" = "$released" ]; then
  echo "nightly: ${commit:0:8} is already released"
  exit 0
fi
if [ "$commit" = "$(cat "$state/red" 2>/dev/null || true)" ]; then
  echo "nightly: ${commit:0:8} was red, waiting for a new commit"
  exit 0
fi

if [ -e "$work/.git" ]; then
  git -C "$work" checkout -q --force --detach "$commit"
  git -C "$work" clean -qfd
else
  git -C "$root" worktree add -q --detach "$work" "$commit"
fi
if [ "$(du -s --block-size=1G "$work/target" 2>/dev/null | cut -f1)" -gt 20 ] 2>/dev/null; then
  cargo clean --manifest-path "$work/Cargo.toml"
fi

cd "$work"
started="$(date -u +%FT%TZ)"
if cargo fmt --all --check >"$state/guard.log" 2>&1 &&
  cargo clippy -j 6 --workspace --all-targets -- -D warnings >>"$state/guard.log" 2>&1 &&
  cargo test -j 6 --workspace --no-fail-fast -- --test-threads=4 >>"$state/guard.log" 2>&1; then
  echo "$started ${commit:0:8} green" >>"$state/history"
  base="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)"
  "$root/release/release.sh" "$base-nightly.$(date -u +%Y%m%d%H%M)" "$commit"
else
  echo "$commit" >"$state/red"
  echo "$started ${commit:0:8} red, see $state/guard.log" >>"$state/history"
  echo "nightly: the guard is red on ${commit:0:8}, see $state/guard.log" >&2
  exit 1
fi
