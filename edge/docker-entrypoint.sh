#!/bin/sh
# Docker entrypoint: the production Worker under local workerd, state on /data.
set -eu
# Device keys (src/device-keys.ts): passed only when set, so an unset secret
# stays unset rather than empty.
set --
if [ -n "${DEVICE_AUTH_SECRET:-}" ]; then set -- "$@" --var "DEVICE_AUTH_SECRET:${DEVICE_AUTH_SECRET}"; fi
if [ -n "${BOOTSTRAP_TOKEN:-}" ]; then set -- "$@" --var "BOOTSTRAP_TOKEN:${BOOTSTRAP_TOKEN}"; fi
exec npx wrangler dev \
  --config wrangler.selfhost.jsonc \
  --ip 0.0.0.0 \
  --port 8787 \
  --local \
  --persist-to /data \
  --var "AUTH_MODE:${AUTH_MODE:-none}" \
  --var "SELFHOST_USER_ID:${SELFHOST_USER_ID:-local}" \
  --var "SELFHOST_ORG_ID:${SELFHOST_ORG_ID:-local}" \
  --var "PUBLIC_ORIGIN:${PUBLIC_ORIGIN:-}" \
  "$@"
