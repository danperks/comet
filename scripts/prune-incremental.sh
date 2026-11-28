#!/bin/sh
# Remove incremental compilation caches no build has touched for a while.
#
#   scripts/prune-incremental.sh [days]   (default 3)
#
# rustc keeps one cache per crate and unit hash under target/*/incremental
# and clears its own old sessions, but a cache whose hash changed (new
# features, flags or dependency versions) is never removed. A pruned cache
# only costs that crate one full compile. forge-deploy-macos.sh runs this
# before each build.
set -eu
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
DAYS="${1:-3}"
TARGET="${CARGO_TARGET_DIR:-$ROOT/target}"
for dir in "$TARGET"/*/incremental "$TARGET"/*/*/incremental; do
  [ -d "$dir" ] || continue
  find "$dir" -mindepth 1 -maxdepth 1 -type d -mtime +"$DAYS" -exec rm -rf {} +
done
