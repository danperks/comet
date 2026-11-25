#!/usr/bin/env bash
# Build a release of this checkout, install it over /Applications/Zeron.app,
# and bring back whatever was running: the app if it was open, and the
# headless launchd agent (sh.zeron.app) if it was loaded.
#
#   scripts/forge-deploy-macos.sh [--open] [--no-build] [selfhost-install options]
#
#   --open      launch the app even if it was not running
#   --no-build  reuse the last build (target/release/zeron-engine, apps/zgx/target)
#
# Anything else goes to scripts/selfhost-install-macos.sh, which bakes the
# runtime environment into the bundle. With none given, the app uses the
# fleet's setup: the Zeron edge, ~/.zeron, and the headless agent's IPC port,
# so it attaches to that agent. ZERON_DEPLOY_ARGS replaces that default.
#
# The build runs before anything is quit, so the app is only down for the
# copy. The launchd agent keeps its own environment (its plist), so it comes
# back as it was.
#
# The build is stamped <workspace>.<YYYYMMDDHHMM>, like a fleet publish, so it
# sorts above the release feed: the agent has auto-update on, and an
# unstamped build would be replaced by the feed's older release.

set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
DEST="/Applications/Zeron.app"
AGENT="sh.zeron.app"
command -v cargo >/dev/null 2>&1 || PATH="$HOME/.cargo/bin:$PATH"

ARGS=("$@")
OPEN=false
BUILD=true
PASS=()
while (($#)); do
  case "$1" in
    --open) OPEN=true ;;
    --no-build) BUILD=false ;;
    *) PASS+=("$1") ;;
  esac
  shift
done
if ((${#PASS[@]} == 0)); then
  # shellcheck disable=SC2206 # word-splitting the override is the point
  PASS=(${ZERON_DEPLOY_ARGS:---edge https://zeron.danperks.dev --data-dir "$HOME/.zeron" --ipc-port 27656})
fi

cd "$ROOT"
if $BUILD; then
  "$ROOT/scripts/prune-incremental.sh" || true
  BASE="$(grep -m1 '^version' "$ROOT/Cargo.toml" | sed 's/.*"\(.*\)".*/\1/')"
  export ZERON_ENGINE_VERSION="${ZERON_ENGINE_VERSION:-$BASE.$(date +%Y%m%d%H%M)}"
  # .cargo/config.toml makes release builds fast (no LTO, incremental, no
  # sccache); FORGE_DEPLOY_DIST=1 builds the distribution profile instead.
  if [[ -n "${FORGE_DEPLOY_DIST:-}" ]]; then
    export CARGO_PROFILE_RELEASE_LTO=thin CARGO_PROFILE_RELEASE_INCREMENTAL=false CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16 CARGO_PROFILE_RELEASE_STRIP=symbols
  fi
  # The machine-wide cargo config caps jobs for parallel agent builds; a
  # deploy is usually the build that matters, so it gets every core.
  CARGO_BUILD_JOBS="${FORGE_DEPLOY_JOBS:-$(sysctl -n hw.ncpu)}" \
    "$ROOT/scripts/selfhost-install-macos.sh" --build-only
fi

# Restarting the agent kills its whole process group, and a shell an agent
# chat runs this from is in it. The swap runs in its own session so it
# survives to relaunch the app; this shell just reports how it went.
if [[ -z "${FORGE_DEPLOY_DETACHED:-}" ]]; then
  LOG="${TMPDIR:-/tmp}/forge-deploy-macos.log"
  FORGE_DEPLOY_DETACHED=1 perl -MPOSIX -e 'POSIX::setsid(); exec @ARGV' \
    "${BASH_SOURCE[0]}" --no-build ${ARGS[@]+"${ARGS[@]}"} >"$LOG" 2>&1 </dev/null &
  echo "swapping the install (log: $LOG)" >&2
  status=0
  wait $! || status=$?
  cat "$LOG" >&2
  exit "$status"
fi

# The app is the process with no arguments; the agent runs `headless`.
app_pids() { pgrep -f -x "$DEST/Contents/MacOS/zeron" || true; }
agent_domain() {
  local domain
  for domain in "gui/$(id -u)" "user/$(id -u)"; do
    if launchctl print "$domain/$AGENT" >/dev/null 2>&1; then
      echo "$domain"
      return
    fi
  done
}

WAS_RUNNING=false
[[ -n "$(app_pids)" ]] && WAS_RUNNING=true
DOMAIN="$(agent_domain)"

if $WAS_RUNNING; then
  pkill -TERM -f -x "$DEST/Contents/MacOS/zeron" || true
  for _ in $(seq 1 30); do
    [[ -z "$(app_pids)" ]] && break
    sleep 0.5
  done
  if [[ -n "$(app_pids)" ]]; then
    pkill -KILL -f -x "$DEST/Contents/MacOS/zeron" || true
    sleep 1
  fi
fi

"$ROOT/scripts/selfhost-install-macos.sh" --no-build --no-open --dest "$DEST" "${PASS[@]}"

if [[ -n "$DOMAIN" ]]; then
  launchctl kickstart -k "$DOMAIN/$AGENT"
  echo "restarted $AGENT" >&2
fi
if $WAS_RUNNING || $OPEN; then
  open "$DEST"
  echo "launched $DEST" >&2
fi
