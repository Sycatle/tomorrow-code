#!/usr/bin/env bash
# Records the showcase visuals of Tomorrow Code: the real binary, demo data, a scripted model.
# See media/README.md. Usage: media/record.sh [all|tui|web|skills|world] [--bin PATH] [--skills DIR]
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$here/.." && pwd)
cache=${TMRW_MEDIA_CACHE:-$HOME/.cache/tmrw-media}
out=${TMRW_MEDIA_OUT:-$repo/docs/assets/media}
what=${1:-all}
shift || true
bin=""
skills_repo=${TOMORROW_SKILLS:-$HOME/Workspace/tomorrow-skills}
while (($#)); do
  case $1 in
    --bin) bin=$(readlink -f "$2"); shift 2 ;;
    --skills) skills_repo=$(readlink -f "$2"); shift 2 ;;
    *) printf 'record.sh: unknown option %s\n' "$1" >&2; exit 2 ;;
  esac
done
provider_port=${DEMO_PROVIDER_PORT:-8765}
web_port=${DEMO_WEB_PORT:-7431}

# Pinned tools, fetched once into the cache, never installed system-wide.
VHS_VERSION=0.12.1
VHS_SHA=eb33787a5b1cebf91fe0b18bd231e2d71d36c1ff4babd99ddac1a6ab411efd10
TTYD_VERSION=1.7.7
TTYD_SHA=8a217c968aba172e0dbf3f34447218dc015bc4d5e59bf51db2f2cd12b7be4f55
GIFSKI_VERSION=1.34.0
GIFSKI_SHA=b9b6591aa163123d737353d9c8581efdf3234d28eeaa45329b31da905cd5a996
JBMONO_VERSION=2.304
JBMONO_SHA=6f6376c6ed2960ea8a963cd7387ec9d76e3f629125bc33d1fdcd7eb7012f7bbf
OXIPNG_VERSION=10.2.1
OXIPNG_SHA=1813750ef592c5350ca79c88f98b2c0876d05c826dc7156245256d4255c1ad17
PLAYWRIGHT_VERSION=1.64.1

log() { printf '\033[1m==> %s\033[0m\n' "$*" >&2; }
die() { printf 'record.sh: %s\n' "$*" >&2; exit 1; }

fetch() { # url sha256 dest
  [[ -f $3 ]] && sha256sum -c <<<"$2  $3" >/dev/null 2>&1 && return
  curl -fsSL -o "$3.part" "$1"
  sha256sum -c <<<"$2  $3.part" >/dev/null || die "checksum mismatch for $1"
  mv "$3.part" "$3"
}

tools() {
  [[ $(uname -m) == x86_64 ]] || die "the pinned tools are x86_64 builds"
  mkdir -p "$cache/bin" "$cache/dl"
  local dl=$cache/dl gh=https://github.com
  if [[ ! -x $cache/bin/vhs ]]; then
    fetch "$gh/charmbracelet/vhs/releases/download/v$VHS_VERSION/vhs_${VHS_VERSION}_Linux_x86_64.tar.gz" \
      "$VHS_SHA" "$dl/vhs.tar.gz"
    tar -xzf "$dl/vhs.tar.gz" -C "$dl" "vhs_${VHS_VERSION}_Linux_x86_64/vhs"
    install -m755 "$dl/vhs_${VHS_VERSION}_Linux_x86_64/vhs" "$cache/bin/vhs"
  fi
  if [[ ! -x $cache/bin/ttyd ]]; then
    fetch "$gh/tsl0922/ttyd/releases/download/$TTYD_VERSION/ttyd.x86_64" "$TTYD_SHA" "$dl/ttyd"
    install -m755 "$dl/ttyd" "$cache/bin/ttyd"
  fi
  if [[ ! -x $cache/bin/gifski ]]; then
    fetch "$gh/ImageOptim/gifski/releases/download/$GIFSKI_VERSION/gifski-$GIFSKI_VERSION.tar.xz" \
      "$GIFSKI_SHA" "$dl/gifski.tar.xz"
    tar -xJf "$dl/gifski.tar.xz" -C "$dl" linux/gifski 2>/dev/null
    install -m755 "$dl/linux/gifski" "$cache/bin/gifski"
  fi
  if [[ ! -x $cache/bin/oxipng ]]; then
    local ox=oxipng-$OXIPNG_VERSION-x86_64-unknown-linux-musl
    fetch "$gh/shssoichiro/oxipng/releases/download/v$OXIPNG_VERSION/$ox.tar.gz" "$OXIPNG_SHA" "$dl/oxipng.tar.gz"
    tar -xzf "$dl/oxipng.tar.gz" -C "$dl" "$ox/oxipng"
    install -m755 "$dl/$ox/oxipng" "$cache/bin/oxipng"
  fi
  if [[ ! -f $cache/fonts/JetBrainsMono-Regular.ttf ]]; then
    fetch "$gh/JetBrains/JetBrainsMono/releases/download/v$JBMONO_VERSION/JetBrainsMono-$JBMONO_VERSION.zip" \
      "$JBMONO_SHA" "$dl/jbmono.zip"
    mkdir -p "$cache/fonts"
    unzip -qjo "$dl/jbmono.zip" 'fonts/ttf/JetBrainsMono-Regular.ttf' 'fonts/ttf/JetBrainsMono-Bold.ttf' \
      'fonts/ttf/JetBrainsMono-Italic.ttf' 'fonts/ttf/JetBrainsMono-BoldItalic.ttf' -d "$cache/fonts"
  fi
  # The terminal's Chromium sees the pinned font beside the system ones.
  cat >"$cache/fonts.conf" <<EOF
<?xml version="1.0"?><!DOCTYPE fontconfig SYSTEM "fonts.dtd">
<fontconfig><include ignore_missing="yes">/etc/fonts/fonts.conf</include><dir>$cache/fonts</dir></fontconfig>
EOF
  export FONTCONFIG_FILE=$cache/fonts.conf
  if [[ ! -d $cache/node/node_modules/playwright-core ]]; then
    mkdir -p "$cache/node"
    npm install --silent --prefix "$cache/node" --no-save "playwright-core@$PLAYWRIGHT_VERSION" >/dev/null
  fi
  chrome=${CHROME:-$(ls -d "$HOME"/.cache/ms-playwright/chromium-*/chrome-linux64/chrome 2>/dev/null | sort -V | tail -1)}
  [[ -x $chrome ]] || die "no Chromium: set CHROME, or run 'npx playwright install chromium'"
  # VHS looks for a browser by name in PATH.
  ln -sf "$chrome" "$cache/bin/chromium"
  export PATH="$cache/bin:$PATH" CHROME="$chrome"
  for tool in bwrap ffmpeg python3 node git; do
    command -v "$tool" >/dev/null || die "$tool is required"
  done
}

binary() {
  if [[ -z $bin ]]; then
    log "building tmrw with the web client"
    pnpm -C "$repo/web/app" install --frozen-lockfile --silent >/dev/null
    pnpm -C "$repo/web/app" build >/dev/null
    cargo build --release -q -p tmrw --features web --manifest-path "$repo/Cargo.toml"
    bin=$repo/target/release/tmrw
  fi
  [[ -x $bin ]] || die "no tmrw binary at $bin"
}

# A throwaway world: /home/demo seen from inside a namespace, a demo project, a config that only
# knows the scripted endpoint. The user's own files are never read nor written.
world() {
  # In memory: the journal's fsyncs must not wait on a busy disk while the camera rolls.
  root=$(mktemp -d "$scratch/world.XXXXXX")
  local home=$root/home/demo
  mkdir -p "$home/.config/tmrw" "$home/.local/bin" "$home/.local/node" "$home/.local/share/tmrw" \
    "$home/.run" "$root/etc"
  chmod 700 "$home/.run"
  # Welcomed already: the first-run screen is for people, not for the camera.
  : >"$home/.local/share/tmrw/welcome"
  : >"$home/.local/bin/tmrw"
  # The binary too: a cold start must not read hundreds of megabytes from a busy disk on camera.
  cp "$bin" "$root/tmrw"
  sed "s/@PORT@/$provider_port/; s/@WEB_PORT@/$web_port/; s/@THEME@/${1:-dark}/" \
    "$here/demo/tmrw.jsonc" >"$home/.config/tmrw/tmrw.jsonc"
  cp "$here/demo/bashrc" "$home/.bashrc"
  cp -r "$here/demo/invoice-api" "$home/invoice-api"
  cp "$here/demo/claude.json" "$home/.claude.json"
  cp "$here/demo/host.json" "$home/.config/tmrw/demo-host.json"
  printf 'demo:x:%s:%s:Demo:/home/demo:/bin/bash\n' "$(id -u)" "$(id -g)" >"$root/etc/passwd"
  printf 'demo:x:%s:\n' "$(id -g)" >"$root/etc/group"
  (
    cd "$home/invoice-api"
    git init -q -b main
    git config user.name Demo
    git config user.email demo@example.invalid
    git add -A
    git commit -q -m "invoice totals"
  )
  local node_dir
  node_dir=$(dirname "$(dirname "$(readlink -f "$(command -v node)")")")
  cat >"$root/enter" <<EOF
#!/usr/bin/env bash
exec bwrap --die-with-parent --dev-bind / / --unshare-uts --hostname demo-box \\
  --tmpfs /home --bind "$home" /home/demo \\
  --ro-bind "$root/tmrw" /home/demo/.local/bin/tmrw --ro-bind "$node_dir" /home/demo/.local/node \\
  --ro-bind "$root/etc/passwd" /etc/passwd --ro-bind "$root/etc/group" /etc/group \\
  --clearenv --setenv HOME /home/demo --setenv USER demo --setenv LOGNAME demo \\
  --setenv PATH /home/demo/.local/bin:/home/demo/.local/node/bin:/usr/local/bin:/usr/bin:/bin \\
  --setenv SHELL /bin/bash --setenv TERM "\${TERM:-xterm-256color}" --setenv LANG C.UTF-8 \\
  --setenv COLORTERM truecolor --setenv XDG_RUNTIME_DIR /home/demo/.run \\
  --setenv DISABLE_AUTOUPDATER 1 --setenv TMRW_MODEL demo/model \\
  --setenv TMRW_DEMO_HOST /home/demo/.config/tmrw/demo-host.json \\
  --chdir "\${DEMO_CWD:-/home/demo/invoice-api}" -- "\$@"
EOF
  chmod +x "$root/enter"
  echo "$root"
}

provider() {
  python3 "$here/provider.py" --port "$provider_port" --scripts "$here/demo/scripts" \
    ${DEMO_LOG:+--log "$DEMO_LOG"} &
  provider_pid=$!
  for _ in $(seq 50); do
    curl -fs "http://127.0.0.1:$provider_port/v1/models" >/dev/null && return
    sleep 0.1
  done
  die "the scripted provider did not start"
}

cleanup() {
  [[ -n ${daemon_pid:-} ]] && kill "$daemon_pid" 2>/dev/null
  [[ -n ${provider_pid:-} ]] && kill "$provider_pid" 2>/dev/null
  [[ -n ${scratch:-} ]] && rm -rf "$scratch"
  true
}
trap cleanup EXIT

# A tape played in a world: the @…@ fields filled, the video in memory.
tape() { # tape theme world video
  local text theme
  text=$(<"$here/tapes/$1.tape")
  theme=$(tr -d '\n' <"$here/tapes/$2.json")
  text=${text//@OUT@/$4}
  text=${text//@ENTER@/$3/enter}
  text=${text//@THEME@/$theme}
  printf '%s\n' "$text" >"$scratch/$1-$2.tape"
  # VHS writes a PNG per frame: on a busy disk it drops frames, in memory it keeps up.
  TMPDIR=$scratch vhs "$scratch/$1-$2.tape" >/dev/null
}

# The video as a GIF under 3 MB: still screens cut to 1.2 s, the last one held 3 s.
gif() { # video gif
  local frames=$scratch/frames fps=15 width quality
  rm -rf "$frames" && mkdir -p "$frames"
  ffmpeg -loglevel error -i "$1" -vf "fps=$fps" "$frames/%05d.png"
  ffmpeg -loglevel error -y -i "$1" -vf "fps=$fps,scale=240:140,format=gray" -f rawvideo "$scratch/gray.raw"
  python3 "$here/trim.py" "$frames" "$scratch/gray.raw" 240 140 --fps "$fps" >"$scratch/keep.txt"
  mapfile -t keep <"$scratch/keep.txt"
  for setting in "1200 90" "1200 80" "1100 75" "1000 70" "900 70" "800 65"; do
    read -r width quality <<<"$setting"
    # Full motion quality: a lighter one leaves ghosts of old text on the light theme.
    gifski --quiet --fps "$fps" --width "$width" --quality "$quality" --motion-quality 100 \
      -o "$2" "${keep[@]}"
    (($(stat -c %s "$2") < 3000000)) && break
  done
  (($(stat -c %s "$2") < 3000000)) || die "$(basename "$2") stays over 3 MB: shorten the tape"
  log "$(basename "$2"): $((${#keep[@]} / fps)) s at ${width} px, $(($(stat -c %s "$2") / 1024)) KiB"
}

record_tui() {
  local theme root
  for theme in dark light; do
    root=$(world "$theme")
    tape tui-session "$theme" "$root" "$scratch/tui-$theme.mp4"
    gif "$scratch/tui-$theme.mp4" "$out/tui-session-$theme.gif"
  done
}

# The daemon of a world, its web client on $web_port.
daemon() { # world
  DEMO_CWD=/home/demo "$1/enter" tmrw daemon run >"$1/daemon.out" 2>&1 &
  daemon_pid=$!
  for _ in $(seq 100); do
    curl -fs -o /dev/null "http://127.0.0.1:$web_port/" && return
    sleep 0.2
  done
  die "the daemon did not serve its web client (see $1/daemon.out)"
}

# Sessions of the demo, all run by the daemon on the scripted model: three done, one waiting
# for a decision, one at work. Prints the id of the first, the one shown whole.
seed() { # world
  "$1/enter" bash -s <<'EOF'
set -euo pipefail
start() { tmrw --bg -n "$1" "$2" | sed -n 's/^Started \([0-9a-f]*\).*/\1/p'; }
settle() { # id state
  for _ in $(seq 240); do
    tmrw agents | grep -q "^$1 .* $2 " && return
    sleep 0.25
  done
  echo "session $1 never reached $2" >&2
  exit 1
}
done_with() { settle "$1" idle; tmrw stop "$1" >/dev/null; }
# Left open: the daemon shows the transcript of a live session only.
id=$(start "Fix the failing tests" "fix the failing tests")
settle "$id" idle
echo "$id"
git commit -qam "fix: apply the discount before VAT (#12)"
id=$(start "Explain how VAT is computed" "where is VAT computed?")
done_with "$id"
id=$(start "Number invoices per year" "number invoices per year: INV-2026-0001 (#13)")
done_with "$id"
git add -A && git commit -qm "feat: number invoices per year (#13)"
id=$(start "Render invoices as PDF" "render an invoice as PDF (#14)")
settle "$id" waiting
start "Reminder e-mails" "send a reminder e-mail for invoices unpaid after 30 days (#15)" >/dev/null
sleep 3
EOF
}

record_web() {
  local root code session
  root=$(world dark)
  # The autopilot stays off: the autonomy visuals come later, from their own recording.
  echo '{"global": false}' >"$root/home/demo/.local/share/tmrw/autopilot.json"
  daemon "$root"
  session=$(seed "$root")
  code=$("$root/enter" tmrw web pair | sed -n 's/^Code: \([0-9a-f]*\).*/\1/p')
  MEDIA_NODE=$cache/node node "$here/web.mjs" "http://127.0.0.1:$web_port" "$code" "$session" "$scratch" >/dev/null
  oxipng --quiet --opt 4 --strip safe "$scratch"/web-*.png
  mv "$scratch"/web-*.png "$out/"
  "$root/enter" tmrw daemon stop --any >/dev/null 2>&1 || true
  wait "$daemon_pid" 2>/dev/null || true
  daemon_pid=""
  log "web: $(find "$out" -name 'web-*.png' | wc -l) screenshots"
}

# Tomorrow Skills, installed from its repository into the world the way its guide says, on a
# project whose discount bug a first session already fixed. Out to that repository's media.
record_skills() {
  local theme root dest=$skills_repo/docs/assets/media
  [[ -f $skills_repo/.claude-plugin/marketplace.json ]] || die "no Tomorrow Skills at $skills_repo (--skills DIR)"
  mkdir -p "$dest"
  for theme in dark light; do
    root=$(world "$theme")
    mkdir -p "$root/home/demo/.cache/tomorrow-skills"
    cp -r "$skills_repo/.claude-plugin" "$skills_repo/plugins" "$root/home/demo/.cache/tomorrow-skills/"
    "$root/enter" bash -s >/dev/null <<'EOF'
set -euo pipefail
tmrw plugin marketplace add /home/demo/.cache/tomorrow-skills
tmrw plugin install tomorrow-skills@tomorrow-skills
tmrw -p "fix the failing tests"
git commit -qam "fix: apply the discount before VAT (#12)"
EOF
    tape skills-frame-tdd "$theme" "$root" "$scratch/skills-$theme.mp4"
    gif "$scratch/skills-$theme.mp4" "$dest/frame-and-tdd-$theme.gif"
  done
}

tools
binary
scratch=$(mktemp -d /dev/shm/tmrw-media-run.XXXXXX)
mkdir -p "$out"
provider
case $what in
  tui) record_tui ;;
  web) record_web ;;
  skills) record_skills ;;
  all) record_tui; record_web ;;
  world)
    root=$(world "${THEME:-dark}")
    log "world in $root, until Ctrl-C; enter it with $root/enter bash"
    wait "$provider_pid"
    ;;
  *) die "unknown target: $what" ;;
esac
