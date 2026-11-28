#!/usr/bin/env bash
# Build this checkout's Zeron.app, install it, and launch it: the zgx
# interface (apps/zgx, built with its `beta` feature, which makes it the
# Zeron app) as Contents/MacOS/zeron, with this checkout's engine beside it,
# laid out as scripts/package-zgx-macos.sh lays out a release. The runtime
# environment is baked into the bundle (LSEnvironment) so Dock, Finder and
# `zeron://` launches all see it.
#
#   scripts/selfhost-install-macos.sh --edge URL [--data-dir DIR]
#       [--ipc-port PORT] [--env KEY=VALUE]... [--dest APP] [--no-build] [--no-open]
#
#   --edge URL       sync through a self-hosted edge (docs/SELFHOST.md); the
#                    interface follows the bundle's ZERON_EDGE_URL
#                    (apps/zgx/src/auth.rs `self_hosted`)
#   --data-dir DIR   ZERON_DATA_DIR (default ~/.zeron)
#   --ipc-port PORT  ZERON_IPC_PORT, to run beside another engine
#   --env KEY=VALUE  any other variable, repeatable
#   --dest APP       install location (default /Applications/Zeron.app)
#   --build-only     build both binaries and stop (scripts/forge-deploy-macos.sh)
#   --package-only   stop at target/package/Zeron.app (scripts/publish-fleet.sh)
#
# Without --edge the interface is production's (it has no local-only mode:
# for nothing to leave the machine run `zeron headless` with
# ZERON_WORKOS_CLIENT_ID= and no ZERON_EDGE_URL), so --edge is required to
# install or package.
#
# ZERON_ENGINE_VERSION, when set, stamps both binaries and the bundle version.
# The interface is a cargo workspace of its own (ZGX_TARGET_DIR, default
# apps/zgx/target) and needs Zig 0.16 to build (apps/zgx/README.md; ZIG names
# the executable).
#
# ZERON_AUTO_UPDATE=0 is always set: a self-built bundle must never replace
# itself with a stock release from the edge's release feed. Signed with
# ZERON_CODESIGN_IDENTITY, else the first Apple Development identity, so TCC
# grants (microphone, screen recording) survive reinstalls.

set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
command -v cargo >/dev/null 2>&1 || PATH="$HOME/.cargo/bin:$PATH"
VERSION="${ZERON_ENGINE_VERSION:-$(grep -m1 '^version' "$ROOT/Cargo.toml" | sed 's/.*"\(.*\)".*/\1/')}"
DEST="/Applications/Zeron.app"
BUILD=true
OPEN=true
INSTALL=true
PACKAGE=true
EDGE=false
ENVS=("ZERON_AUTO_UPDATE=0")

while (($#)); do
  case "$1" in
    --edge) EDGE=true; ENVS+=("ZERON_EDGE_URL=$2" "ZERON_WORKOS_CLIENT_ID="); shift ;;
    --data-dir) ENVS+=("ZERON_DATA_DIR=${2/#\~/$HOME}"); shift ;;
    --ipc-port) ENVS+=("ZERON_IPC_PORT=$2"); shift ;;
    --env) ENVS+=("$2"); shift ;;
    --dest) DEST="$2"; shift ;;
    --no-build) BUILD=false ;;
    --no-open) OPEN=false ;;
    --build-only) PACKAGE=false; INSTALL=false ;;
    --package-only) INSTALL=false ;;
    *) echo "unknown option: $1" >&2; exit 2 ;;
  esac
  shift
done

if $INSTALL && pgrep -f -x "$DEST/Contents/MacOS/zeron" >/dev/null 2>&1; then
  echo "$DEST is running. Quit it first." >&2
  exit 1
fi

if $PACKAGE && ! $EDGE; then
  echo "--edge URL is required: without it the interface is production's" >&2
  exit 2
fi

cd "$ROOT"
TARGET="${CARGO_TARGET_DIR:-$ROOT/target}"
ZGX_TARGET="${ZGX_TARGET_DIR:-$ROOT/apps/zgx/target}"
[[ "$ZGX_TARGET" == /* ]] || ZGX_TARGET="$PWD/$ZGX_TARGET"
if $BUILD; then
  # The engine, its Luau (visuals, plugin services) without its asserts.
  LUAU_CXXFLAGS=-DNDEBUG cargo build --release -p zeron --bin zeron-engine
  # The interface: a workspace of its own, built from its folder (cargo reads
  # .cargo/config.toml by where it runs, and the build's flags are there; this
  # checkout's release profile above it applies too).
  (cd "$ROOT/apps/zgx" && ZERON_BETA_VERSION="$VERSION" cargo build --release --features beta --target-dir "$ZGX_TARGET")
fi
$PACKAGE || exit 0

ENGINE_BIN="$TARGET/release/zeron-engine"
ZGX_BIN="$ZGX_TARGET/release/zeron-zgx"
# A --no-build install is the last build's, under the stamp it was given.
if ! $BUILD && [[ -z "${ZERON_ENGINE_VERSION:-}" ]]; then
  VERSION="$("$ZGX_BIN" --version | sed 's/^[^ ]* //')"
fi
# The updater stages a bundle by `zeron --version`, and the two binaries are
# one build: a stale one must not go in.
for bin in "$ZGX_BIN" "$ENGINE_BIN"; do
  [[ "$("$bin" --version | sed 's/^[^ ]* //')" == "$VERSION" ]] ||
    { echo "$bin isn't build $VERSION (it says '$("$bin" --version)')" >&2; exit 1; }
done

APP="$ROOT/target/package/Zeron.app"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources/licenses/fonts"
install -m 755 "$ZGX_BIN" "$APP/Contents/MacOS/zeron"
# The background engine the app starts, named for Activity Monitor. `zeron`'s
# engine subcommands (`zeron headless`, the launchd agent's) run in it.
install -m 755 "$ENGINE_BIN" "$APP/Contents/MacOS/Zeron Engine"
PLIST="$APP/Contents/Info.plist"
sed "s/__VERSION__/$VERSION/" "$ROOT/dist/macos/Info.plist" >"$PLIST"
plutil -replace ZeronEngineVersion -string "$VERSION" "$PLIST"
plutil -replace ZeronVersion -string "$VERSION" "$PLIST"
plutil -replace LSMinimumSystemVersion -string "13.0" "$PLIST"
plutil -insert LSEnvironment -dictionary "$PLIST"
for entry in "${ENVS[@]}"; do
  plutil -replace "LSEnvironment.${entry%%=*}" -string "${entry#*=}" "$PLIST"
done
# The interface's scripts and Zeron's own plugins, each with the canonical SDK.
rsync -a --exclude '.zgx/' --exclude '/tests/' --exclude '.lock' --exclude '.DS_Store' \
  "$ROOT/apps/zgx/ui/" "$APP/Contents/Resources/ui/"
rsync -a --exclude '.zgx/' --exclude '.DS_Store' \
  "$ROOT/apps/zgx/plugins-builtin/" "$APP/Contents/Resources/plugins-builtin/"
for dir in "$APP/Contents/Resources/plugins-builtin/"*/; do
  cp "$ROOT/apps/zgx/plugins-sdk/zeron.luau" "$dir/zeron.luau"
done
cp "$ROOT/assets/fonts/licenses/"* "$ROOT/apps/zgx/fonts/"*-OFL.txt "$APP/Contents/Resources/licenses/fonts/"
cp "$ROOT/THIRD_PARTY_NOTICES.md" "$ROOT/LICENSE" "$APP/Contents/Resources/licenses/"
cp "$ROOT/crates/voice/NOTICE.md" "$APP/Contents/Resources/licenses/parakeet-v3.txt"
"$ROOT/scripts/macos-app-icon.sh" "$APP/Contents/Resources"

IDENTITY="${ZERON_CODESIGN_IDENTITY:-}"
if [[ -z "$IDENTITY" ]]; then
  IDENTITY="$(security find-identity -v -p codesigning 2>/dev/null | sed -n 's/.*"\(Apple Development:[^"]*\)".*/\1/p' | head -1)"
fi
if [[ -z "$IDENTITY" ]]; then
  IDENTITY="-"
  echo "warning: no Apple Development identity; ad-hoc signing, so macOS will ask for permissions again after each install" >&2
fi
codesign --entitlements "$ROOT/dist/macos/Zeron.entitlements" --force --sign "$IDENTITY" --identifier sh.zeron.app.engine "$APP/Contents/MacOS/Zeron Engine"
codesign --entitlements "$ROOT/dist/macos/Zeron.entitlements" --force --sign "$IDENTITY" "$APP"

if ! $INSTALL; then
  echo "packaged $APP ($VERSION): ${ENVS[*]}" >&2
  exit 0
fi
rm -rf "$DEST"
ditto "$APP" "$DEST"
/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister -f "$DEST"
echo "installed $DEST ($VERSION): ${ENVS[*]}" >&2
$OPEN && open "$DEST"
exit 0
