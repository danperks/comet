#!/usr/bin/env bash
# Publish one stamped build of this checkout to the self-hosted fleet through
# the edge's release feed (`{edge}/releases/*`, served from the edge's local R2):
#   - zeron-<ver>-macos-arm64-app.tar.gz — the desktop bundle, built here;
#   - zeron-<ver>-linux-x86_64.tar.gz — the server engine, built on the edge
#     host from the same source tree.
# <ver> is the workspace version plus a UTC timestamp, so every publish sorts
# above the last. Desktops find it within the hour and install it on quit, on
# "Restart to update", or after 15 idle minutes; engine services restart into
# it once their sessions are quiet; managed Linux engines apply it themselves.
#
#   scripts/publish-fleet.sh [--prune-only]
#
# Env: FLEET_HOST           ssh target running the edge container (root@77.68.23.250)
#      FLEET_EDGE           edge container                       (zeron-edge)
#      FLEET_EDGE_URL       edge URL baked into the desktop bundle (https://zeron.danperks.dev)
#      FLEET_BUCKET         release bucket the edge serves       (zeron-selfhost-releases)
#      FLEET_SRC            source mirror on the host            (/opt/zeron-src)
#      FLEET_TARGET         cargo target dir on the host         (/opt/zeron-cargo-target)
#      FLEET_DATA_DIR       desktop ZERON_DATA_DIR               ($HOME/.zeron)
#      FLEET_IPC_PORT       desktop ZERON_IPC_PORT               (27656)
#      FLEET_KEEP_RELEASES  versions to keep in R2 (min 1; 0 disables) (3)
#      FLEET_DIST           1 = the release profile as written (thin LTO, no
#                           incremental); default is the fast fleet build below

set -euo pipefail

PRUNE_ONLY=0
while [[ $# -gt 0 ]]; do
  case "$1" in
    --prune-only) PRUNE_ONLY=1; shift ;;
    -h|--help)
      sed -n '2,/^set -euo/{/^set -euo/d;s/^# \{0,1\}//;p;}' "${BASH_SOURCE[0]}"
      exit 0
      ;;
    *)
      echo "publish-fleet: unknown option: $1 (see --help)" >&2
      exit 1
      ;;
  esac
done

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
HOST="${FLEET_HOST:-root@77.68.23.250}"
EDGE="${FLEET_EDGE:-zeron-edge}"
EDGE_URL="${FLEET_EDGE_URL:-https://zeron.danperks.dev}"
BUCKET="${FLEET_BUCKET:-zeron-selfhost-releases}"
SRC="${FLEET_SRC:-/opt/zeron-src}"
TARGET="${FLEET_TARGET:-/opt/zeron-cargo-target}"
DATA_DIR="${FLEET_DATA_DIR:-$HOME/.zeron}"
IPC_PORT="${FLEET_IPC_PORT:-27656}"
KEEP_RELEASES="${FLEET_KEEP_RELEASES:-3}"

if ! [[ "$KEEP_RELEASES" =~ ^[0-9]+$ ]]; then
  echo "publish-fleet: FLEET_KEEP_RELEASES must be a non-negative integer (got '$KEEP_RELEASES')" >&2
  exit 1
fi

log() { echo "$(date '+%H:%M:%S') $*"; }
remote() { ssh -o BatchMode=yes -o ConnectTimeout=15 "$HOST" "$@"; }
shell_quote() {
  local sq="'"
  printf "'%s'" "${1//$sq/$sq\\$sq$sq}"
}

prune_releases() {
  local keep_version="${1:-}"
  if (( KEEP_RELEASES == 0 )); then
    log "pruning disabled (FLEET_KEEP_RELEASES=0)"
    return 0
  fi
  log "pruning old R2 releases (keeping $KEEP_RELEASES)"
  local args=(
    --apply
    --data-dir /data
    --bucket "$BUCKET"
    --keep "$KEEP_RELEASES"
    --config wrangler.selfhost.jsonc
  )
  if [[ -n "$keep_version" ]]; then
    args+=(--keep-version "$keep_version")
  fi
  local q_edge q_args="" arg out line
  q_edge="$(shell_quote "$EDGE")"
  for arg in "${args[@]}"; do
    q_args+=" $(shell_quote "$arg")"
  done
  out="$(remote "docker exec -i -w /app $q_edge node --no-warnings --input-type=module -$q_args" \
    < "$ROOT/scripts/prune-r2-releases.mjs")"
  if [[ -n "$out" ]]; then
    while IFS= read -r line; do
      log "$line"
    done <<< "$out"
  fi
}

if (( PRUNE_ONLY == 1 )); then
  prune_releases ""
  exit 0
fi

WORKSPACE_VERSION="$(grep -m1 '^version' "$ROOT/Cargo.toml" | sed 's/.*"\(.*\)".*/\1/')"
VERSION="$WORKSPACE_VERSION.$(date -u +%Y%m%d%H%M)"
export ZERON_ENGINE_VERSION="$VERSION"
MAC_TAR="zeron-$VERSION-macos-arm64-app.tar.gz"
LINUX_TAR="zeron-$VERSION-linux-x86_64.tar.gz"
OUT="$ROOT/target/fleet/$VERSION"
REMOTE="/tmp/zeron-fleet-$VERSION"

# .cargo/config.toml (synced to the host with the source) makes both builds
# fast: no LTO, incremental, function names kept, no sccache. FLEET_DIST=1
# builds the distribution profile on both sides instead.
FAST_PROFILE="CARGO_INCREMENTAL=1"
if [[ -n "${FLEET_DIST:-}" ]]; then
  export CARGO_PROFILE_RELEASE_LTO=thin CARGO_PROFILE_RELEASE_INCREMENTAL=false CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16 CARGO_PROFILE_RELEASE_STRIP=symbols
  FAST_PROFILE="CARGO_PROFILE_RELEASE_LTO=thin CARGO_PROFILE_RELEASE_INCREMENTAL=false CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16 CARGO_PROFILE_RELEASE_STRIP=symbols CARGO_INCREMENTAL=0"
fi
export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-$(sysctl -n hw.ncpu)}"

log "publishing $VERSION"
mkdir -p "$OUT"

log "building the desktop bundle"
"$ROOT/scripts/selfhost-install-macos.sh" --package-only \
  --edge "$EDGE_URL" --data-dir "$DATA_DIR" --ipc-port "$IPC_PORT" \
  --env ZERON_AUTO_UPDATE=1
APP="$ROOT/target/package/Zeron.app"
[[ "$("$APP/Contents/MacOS/zeron" --version)" == "zeron $VERSION" ]] ||
  { echo "publish-fleet: $APP is not build $VERSION" >&2; exit 1; }
tar -czf "$OUT/$MAC_TAR" -C "$(dirname "$APP")" Zeron.app

log "syncing source to $HOST:$SRC"
rsync -az --delete \
  --exclude '/target/' --exclude '/.git/' --exclude 'node_modules/' \
  --exclude '/apps/ios/' --exclude '.DS_Store' \
  "$ROOT/" "$HOST:$SRC/"

log "building $LINUX_TAR on $HOST"
remote "set -eo pipefail
  cd '$SRC'
  ZERON_ENGINE_VERSION='$VERSION' CARGO_TARGET_DIR='$TARGET' $FAST_PROFILE \
    CARGO_BUILD_RUSTC_WRAPPER= RUSTC_WRAPPER= ZERON_PACKAGE_FAT_LTO=0 \
    nice -n 10 scripts/package-linux.sh 2>&1 | tail -3
  rm -rf '$REMOTE' && mkdir -p '$REMOTE'
  mv 'target/package/$LINUX_TAR' '$REMOTE/'
  rm -rf 'target/package/zeron-$VERSION-linux-x86_64'"

log "uploading"
scp -q -o BatchMode=yes "$OUT/$MAC_TAR" "$HOST:$REMOTE/$MAC_TAR"
mac_sha="$(shasum -a 256 "$OUT/$MAC_TAR" | cut -d' ' -f1)"
# Artifacts first, manifest last: a device only learns of a version once
# every file it names is fetchable.
remote "set -e
  cd '$REMOTE'
  test \"\$(sha256sum '$MAC_TAR' | cut -d' ' -f1)\" = '$mac_sha'
  linux_sha=\$(sha256sum '$LINUX_TAR' | cut -d' ' -f1)
  printf '{\"version\":\"%s\",\"files\":{\"%s\":{\"sha256\":\"%s\"},\"%s\":{\"sha256\":\"%s\"}}}\n' \
    '$VERSION' '$MAC_TAR' '$mac_sha' '$LINUX_TAR' \"\$linux_sha\" > manifest.json
  printf '%s\n' '$VERSION' > latest.txt
  docker exec '$EDGE' mkdir -p '$REMOTE'
  for f in '$MAC_TAR' '$LINUX_TAR' latest.txt manifest.json; do
    docker cp \"\$f\" '$EDGE:$REMOTE/'\"\$f\"
    docker exec -w /app '$EDGE' npx wrangler r2 object put \"$BUCKET/\$f\" \
      --file '$REMOTE/'\"\$f\" --local --persist-to /data --config wrangler.selfhost.jsonc >/dev/null
  done
  docker exec '$EDGE' rm -rf '$REMOTE'
  rm -rf '$REMOTE'"
rm -rf "$OUT"

served="$(curl -fsS "$EDGE_URL/releases/manifest.json")"
[[ "$served" == *"\"$VERSION\""* ]] ||
  { echo "publish-fleet: the feed still serves $served" >&2; exit 1; }
log "published $VERSION"

prune_releases "$VERSION"
