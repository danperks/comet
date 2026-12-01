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
#      FLEET_PRUNE_TARGET_DAYS  days before pruning stale remote Cargo target artifacts (0 disables) (3)
#      FLEET_DIST           1 = the release profile as written (thin LTO, no
#                           incremental); default is the fast fleet build below

set -euo pipefail

PRUNE_ONLY=0
if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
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
fi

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
PRUNE_TARGET_DAYS="${FLEET_PRUNE_TARGET_DAYS:-3}"

if ! [[ "$KEEP_RELEASES" =~ ^[0-9]+$ ]]; then
  echo "publish-fleet: FLEET_KEEP_RELEASES must be a non-negative integer (got '$KEEP_RELEASES')" >&2
  exit 1
fi
if ! [[ "$PRUNE_TARGET_DAYS" =~ ^[0-9]+$ ]]; then
  echo "publish-fleet: FLEET_PRUNE_TARGET_DAYS must be a non-negative integer (got '$PRUNE_TARGET_DAYS')" >&2
  exit 1
fi
PRUNE_TARGET_DAYS="$((10#$PRUNE_TARGET_DAYS))"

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

prune_remote_target() {
  if (( PRUNE_TARGET_DAYS == 0 )); then
    log "remote target pruning disabled (FLEET_PRUNE_TARGET_DAYS=0)"
    return 0
  fi
  log "pruning stale remote Cargo target artifacts in $HOST:$TARGET (older than ${PRUNE_TARGET_DAYS}d)"
  local q_src q_target q_days out line
  q_src="$(shell_quote "$SRC")"
  q_target="$(shell_quote "$TARGET")"
  q_days="$(shell_quote "$PRUNE_TARGET_DAYS")"
  out="$(remote "sh -s -- $q_src $q_target $q_days" <<'EOF'
set -eu
src="$1"
target="$2"
days="$3"

[ -n "$target" ] || exit 1
while [ "$target" != "/" ] && [ "${target%/}" != "$target" ]; do
  target="${target%/}"
done
[ "$target" != "/" ] || exit 1

count_inc() {
  total=0
  for dir in "$target"/*/incremental "$target"/*/*/incremental; do
    [ -d "$dir" ] || continue
    n="$(find "$dir" -mindepth 1 -maxdepth 1 -type d | wc -l | tr -d '[:space:]')"
    total=$((total + n))
  done
  printf '%s\n' "$total"
}

inc_before="$(count_inc)"
if [ -x "$src/scripts/prune-incremental.sh" ]; then
  CARGO_TARGET_DIR="$target" "$src/scripts/prune-incremental.sh" "$days"
elif [ -d "$target/release/incremental" ]; then
  find "$target/release/incremental" -mindepth 1 -maxdepth 1 -type d -mtime +"$days" -exec rm -rf {} +
fi
inc_after="$(count_inc)"
removed_inc=$((inc_before - inc_after))
if [ "$removed_inc" -lt 0 ]; then
  removed_inc=0
fi

rel="$target/release"
removed_deps=0
removed_build=0

if [ -d "$rel" ]; then
  tmp_warm="$(mktemp)"
  trap 'rm -f -- "$tmp_warm"' EXIT
  tmp_list="$(mktemp)"
  trap 'rm -f -- "$tmp_warm" "$tmp_list"' EXIT

  # Collect 16-hex Cargo unit hashes (and release/build dir names) that still
  # have any regular file modified or accessed within $days days so warm
  # release dependencies and build-script outputs stay intact.
  {
    if [ -d "$rel/deps" ]; then
      find "$rel/deps" -mindepth 1 -maxdepth 1 -type f \( ! -mtime +"$days" -o ! -atime +"$days" \) -print
    fi
    if [ -d "$rel/build" ]; then
      find "$rel/build" -mindepth 2 -type f \( ! -mtime +"$days" -o ! -atime +"$days" \) -print
    fi
    if [ -d "$rel/.fingerprint" ]; then
      find "$rel/.fingerprint" -mindepth 2 -type f \( ! -mtime +"$days" -o ! -atime +"$days" \) -print
    fi
  } | REL="$rel/" awk '
    function extract_hash(name,    n, parts, i, p, dot, cand) {
      n = split(name, parts, "-")
      for (i = n; i >= 2; i--) {
        p = parts[i]
        dot = index(p, ".")
        cand = (dot > 0) ? substr(p, 1, dot - 1) : p
        if (length(cand) == 16 && cand ~ /^[0-9a-f]+$/) return cand
      }
      return ""
    }
    BEGIN { rel = ENVIRON["REL"] }
    {
      sub_path = $0
      if (index(sub_path, rel) == 1) {
        sub_path = substr(sub_path, length(rel) + 1)
      }
      slash = index(sub_path, "/")
      if (slash == 0) next
      section = substr(sub_path, 1, slash - 1)
      rest = substr(sub_path, slash + 1)
      slash2 = index(rest, "/")
      entry = (slash2 > 0) ? substr(rest, 1, slash2 - 1) : rest
      if (section == "build" && entry != "") {
        if (!seen["B:" entry]++) print "B:" entry
      }
      h = extract_hash(entry)
      if (h != "" && !seen["H:" h]++) print "H:" h
    }
  ' > "$tmp_warm"

  list_stale() {
    section="$1"
    dir="$rel/$section"
    [ -d "$dir" ] || return 0
    if [ "$section" = "deps" ]; then
      find "$dir" -mindepth 1 -maxdepth 1 -mtime +"$days" \( ! -type f -o -atime +"$days" \) -print
    else
      find "$dir" -mindepth 1 -maxdepth 1 -type d -mtime +"$days" -print
    fi | WARM_FILE="$tmp_warm" SECTION="$section" PREFIX="$dir/" awk '
      function extract_hash(name,    n, parts, i, p, dot, cand) {
        n = split(name, parts, "-")
        for (i = n; i >= 2; i--) {
          p = parts[i]
          dot = index(p, ".")
          cand = (dot > 0) ? substr(p, 1, dot - 1) : p
          if (length(cand) == 16 && cand ~ /^[0-9a-f]+$/) return cand
        }
        return ""
      }
      BEGIN {
        warm_file = ENVIRON["WARM_FILE"]
        section = ENVIRON["SECTION"]
        prefix = ENVIRON["PREFIX"]
        while ((getline line < warm_file) > 0) {
          warm[line] = 1
        }
        close(warm_file)
      }
      {
        entry = $0
        if (index(entry, prefix) == 1) {
          entry = substr(entry, length(prefix) + 1)
        }
        if (section == "build" && ("B:" entry) in warm) next
        h = extract_hash(entry)
        if (h != "" && ("H:" h) in warm) next
        print $0
      }
    '
  }

  remove_listed() {
    list_file="$1"
    count=0
    set --
    while IFS= read -r p; do
      [ -n "$p" ] || continue
      set -- "$@" "$p"
      count=$((count + 1))
      if [ "$#" -ge 200 ]; then
        rm -rf -- "$@"
        set --
      fi
    done < "$list_file"
    if [ "$#" -gt 0 ]; then
      rm -rf -- "$@"
    fi
    printf '%s\n' "$count"
  }

  list_stale deps > "$tmp_list"
  removed_deps="$(remove_listed "$tmp_list")"
  list_stale build > "$tmp_list"
  removed_build="$(remove_listed "$tmp_list")"
fi

printf 'target prune: removed %s incremental dir(s), %s release/deps entry(ies), %s release/build dir(s)\n' \
  "$removed_inc" "$removed_deps" "$removed_build"
EOF
  )"
  if [[ -n "$out" ]]; then
    while IFS= read -r line; do
      log "$line"
    done <<< "$out"
  fi
}

if [[ "${BASH_SOURCE[0]}" != "$0" ]]; then
  return 0
fi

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
  --exclude '/target/' --exclude '/apps/zgx/target/' --exclude '/.git/' --exclude 'node_modules/' \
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

prune_remote_target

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
