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
#   scripts/publish-fleet.sh
#
# Env: FLEET_HOST      ssh target running the edge container (root@77.68.23.250)
#      FLEET_EDGE      edge container                       (zeron-edge)
#      FLEET_EDGE_URL  edge URL baked into the desktop bundle (https://zeron.danperks.dev)
#      FLEET_BUCKET    release bucket the edge serves       (zeron-selfhost-releases)
#      FLEET_SRC       source mirror on the host            (/opt/zeron-src)
#      FLEET_TARGET    cargo target dir on the host         (/opt/zeron-cargo-target)
#      FLEET_DATA_DIR  desktop ZERON_DATA_DIR               ($HOME/.zeron)
#      FLEET_IPC_PORT  desktop ZERON_IPC_PORT               (27656)
#      FLEET_DIST      1 = the release profile as written (thin LTO, no
#                      incremental); default is the fast fleet build below

set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
HOST="${FLEET_HOST:-root@77.68.23.250}"
EDGE="${FLEET_EDGE:-zeron-edge}"
EDGE_URL="${FLEET_EDGE_URL:-https://zeron.danperks.dev}"
BUCKET="${FLEET_BUCKET:-zeron-selfhost-releases}"
SRC="${FLEET_SRC:-/opt/zeron-src}"
TARGET="${FLEET_TARGET:-/opt/zeron-cargo-target}"
DATA_DIR="${FLEET_DATA_DIR:-$HOME/.zeron}"
IPC_PORT="${FLEET_IPC_PORT:-27656}"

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

log() { echo "$(date '+%H:%M:%S') $*"; }
remote() { ssh -o BatchMode=yes -o ConnectTimeout=15 "$HOST" "$@"; }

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
