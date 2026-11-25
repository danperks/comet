#!/usr/bin/env bash
# Archive Zeron for iOS and publish an Ad Hoc OTA install to
# apps.danperks.dev/$OTA_PATH (default: zeron).
#
# The bundle IDs and App Group are Zeron's own, so this installs beside apps
# signed under earlier IDs instead of replacing them (fresh container, signed
# out). The archive runs the Rust core phase with the fast `mobile` profile;
# ZERON_IOS_DIST=1 builds mobile-dist (thin LTO, one codegen unit) instead.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
IOS_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
ROOT="$(cd "$IOS_DIR/../.." && pwd)"
SCHEME="Zeron"
TEAM_ID="U8D68ZP8RL"
BUNDLE_ID="com.danperks.Zeron"
WIDGET_BUNDLE_ID="com.danperks.Zeron.widgets"
APP_TITLE="Zeron"
MARKETING_VERSION="${MARKETING_VERSION:-1.0.0}"
BUILD_NUMBER="${BUILD_NUMBER:-$(date +%Y%m%d%H%M)}"
VPS_HOST="${VPS_HOST:-root@77.68.23.250}"
OTA_PATH="${OTA_PATH:-zeron}"
OTA_URL="https://apps.danperks.dev/$OTA_PATH"
REMOTE_INSTALL="/opt/apps-danperks/www/$OTA_PATH/install"
ASC_KEY_ID="${ASC_KEY_ID:-JJXGZN66ZZ}"
ASC_ISSUER_ID="${ASC_ISSUER_ID:-ff176e2e-3a93-48e2-9cfe-23feea9e1c24}"
WORK="$(mktemp -d /tmp/zeron-ios-ota.XXXXXX)"
ARCHIVE="$WORK/Zeron.xcarchive"
EXPORT_DIR="$WORK/export"
INSTALL_DIR="$WORK/install"

cleanup() { rm -rf "$WORK" 2>/dev/null || true; }
trap cleanup EXIT

log() { printf '\033[0;32m[ota]\033[0m %s\n' "$1"; }
err() { printf '\033[0;31m[ota]\033[0m %s\n' "$1" >&2; }

resolve_asc_key() {
  local candidates=(
    "${ASC_KEY_PATH:-}"
    "$HOME/.appstoreconnect/private_keys/AuthKey_${ASC_KEY_ID}.p8"
    "$HOME/private_keys/AuthKey_${ASC_KEY_ID}.p8"
    "$HOME/.private_keys/AuthKey_${ASC_KEY_ID}.p8"
    "$HOME/Downloads/AuthKey_${ASC_KEY_ID}.p8"
  )
  local path
  for path in "${candidates[@]}"; do
    [[ -n "$path" && -f "$path" ]] || continue
    ASC_KEY_PATH="$path"
    return 0
  done
  err "Missing App Store Connect API key AuthKey_${ASC_KEY_ID}.p8"
  err "Put it in ~/.appstoreconnect/private_keys/ or set ASC_KEY_PATH."
  exit 1
}

resolve_asc_key
AUTH_ARGS=(
  -allowProvisioningUpdates
  -allowProvisioningDeviceRegistration
  -authenticationKeyPath "$ASC_KEY_PATH"
  -authenticationKeyID "$ASC_KEY_ID"
  -authenticationKeyIssuerID "$ASC_ISSUER_ID"
)
log "Using ASC key $ASC_KEY_ID ($ASC_KEY_PATH)"

log "Archiving $APP_TITLE $MARKETING_VERSION ($BUILD_NUMBER)…"
xcodebuild \
  -project "$IOS_DIR/Zeron.xcodeproj" \
  -scheme "$SCHEME" \
  -configuration Release \
  -destination "generic/platform=iOS" \
  -archivePath "$ARCHIVE" \
  "${AUTH_ARGS[@]}" \
  DEVELOPMENT_TEAM="$TEAM_ID" \
  CODE_SIGN_STYLE=Automatic \
  PROVISIONING_PROFILE_SPECIFIER="" \
  MARKETING_VERSION="$MARKETING_VERSION" \
  CURRENT_PROJECT_VERSION="$BUILD_NUMBER" \
  archive

if [[ ! -d "$ARCHIVE" ]]; then
  err "Archive was not produced"
  exit 1
fi

mkdir -p "$EXPORT_DIR" "$INSTALL_DIR"
log "Exporting Ad Hoc / release-testing IPA…"
xcodebuild -exportArchive \
  -archivePath "$ARCHIVE" \
  -exportPath "$EXPORT_DIR" \
  -exportOptionsPlist "$SCRIPT_DIR/ExportOptions-ad-hoc.plist" \
  "${AUTH_ARGS[@]}"

IPA=""
for candidate in "$EXPORT_DIR"/*.ipa; do
  if [[ -f "$candidate" ]]; then
    IPA="$candidate"
    break
  fi
done
if [[ -z "$IPA" ]]; then
  err "No IPA produced"
  exit 1
fi

python3 - "$IPA" "$BUNDLE_ID" "$WIDGET_BUNDLE_ID" "$APP_TITLE" <<'PY'
import plistlib
import subprocess
import sys
import tempfile
import zipfile
from pathlib import Path

ipa = Path(sys.argv[1])
expected_app_id, expected_widget_id, expected_title = sys.argv[2:]
expected = {
    "Payload/Zeron.app/Info.plist": expected_app_id,
    "Payload/Zeron.app/PlugIns/ZeronLiveActivity.appex/Info.plist": expected_widget_id,
}
with zipfile.ZipFile(ipa) as zf:
    for info_path, expected_id in expected.items():
        info = plistlib.loads(zf.read(info_path))
        got_id = info.get("CFBundleIdentifier")
        got_title = info.get("CFBundleDisplayName")
        print(f"bundle={got_id} title={got_title} path={info_path}")
        if got_id != expected_id:
            raise SystemExit(f"Unexpected bundle id {got_id!r}, wanted {expected_id!r}")
        if got_title != expected_title:
            raise SystemExit(f"Unexpected display name {got_title!r}, wanted {expected_title!r}")

    provisions = [name for name in zf.namelist() if name.endswith("embedded.mobileprovision")]
    if not provisions:
        raise SystemExit("IPA has no embedded.mobileprovision")
    for name in provisions:
        raw = zf.read(name)
        with tempfile.NamedTemporaryFile(suffix=".mobileprovision") as tmp:
            tmp.write(raw)
            tmp.flush()
            decoded = subprocess.check_output(["security", "cms", "-D", "-i", tmp.name])
        profile = plistlib.loads(decoded)
        entitlements = profile.get("Entitlements") or {}
        devices = profile.get("ProvisionedDevices") or []
        get_task_allow = bool(entitlements.get("get-task-allow"))
        print(
            f"profile={profile.get('Name')} path={name} "
            f"get-task-allow={get_task_allow} devices={len(devices)}"
        )
        if get_task_allow:
            raise SystemExit(f"Refusing development-signed profile in {name}")
        if not devices:
            raise SystemExit(f"Refusing non-device profile in {name}; Ad Hoc must list UDIDs")
PY

cp "$IPA" "$INSTALL_DIR/Zeron.ipa"

ICON_SRC="$IOS_DIR/Zeron/Assets.xcassets/AppIcon.appiconset/AppIcon1024.png"
if [[ ! -f "$ICON_SRC" ]]; then
  err "Missing app icon at $ICON_SRC"
  exit 1
fi
sips -z 57 57 "$ICON_SRC" --out "$INSTALL_DIR/icon-57.png" >/dev/null
sips -z 512 512 "$ICON_SRC" --out "$INSTALL_DIR/icon-512.png" >/dev/null

GIT_SHA="$(git -C "$ROOT" rev-parse --short HEAD 2>/dev/null || echo unknown)"
BUILT_AT="$(date '+%Y-%m-%d %H:%M %Z')"

cat > "$INSTALL_DIR/manifest.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>items</key>
	<array>
		<dict>
			<key>assets</key>
			<array>
				<dict>
					<key>kind</key>
					<string>software-package</string>
					<key>url</key>
					<string>${OTA_URL}/install/Zeron.ipa</string>
				</dict>
				<dict>
					<key>kind</key>
					<string>display-image</string>
					<key>needs-shine</key>
					<false/>
					<key>url</key>
					<string>${OTA_URL}/install/icon-57.png</string>
				</dict>
				<dict>
					<key>kind</key>
					<string>full-size-image</string>
					<key>needs-shine</key>
					<false/>
					<key>url</key>
					<string>${OTA_URL}/install/icon-512.png</string>
				</dict>
			</array>
			<key>metadata</key>
			<dict>
				<key>bundle-identifier</key>
				<string>${BUNDLE_ID}</string>
				<key>bundle-version</key>
				<string>${MARKETING_VERSION}</string>
				<key>kind</key>
				<string>software</string>
				<key>title</key>
				<string>${APP_TITLE}</string>
			</dict>
		</dict>
	</array>
</dict>
</plist>
PLIST

python3 - "$INSTALL_DIR/build.json" "$MARKETING_VERSION" "$BUILD_NUMBER" "$GIT_SHA" "$BUILT_AT" \
  "$BUNDLE_ID" "$TEAM_ID" "$APP_TITLE" <<'PY'
import json
import sys

path, version, build, sha, built_at, bundle_id, team_id, title = sys.argv[1:]
with open(path, "w") as fh:
    json.dump(
        {
            "marketingVersion": version,
            "buildNumber": build,
            "signingMethod": "ad-hoc",
            "git": sha,
            "builtAt": built_at,
            "bundleId": bundle_id,
            "teamId": team_id,
            "title": title,
        },
        fh,
        indent=2,
    )
    fh.write("\n")
PY

log "Publishing Ad Hoc IPA to $VPS_HOST:$REMOTE_INSTALL"
ssh "$VPS_HOST" "mkdir -p '$REMOTE_INSTALL'"
rsync -az --delete "$INSTALL_DIR/" "$VPS_HOST:$REMOTE_INSTALL/"
log "Published $OTA_URL/ version $MARKETING_VERSION ($BUILD_NUMBER)"
