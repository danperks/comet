#!/bin/sh
# Docker entrypoint: run the pre-bundled production Worker directly under local
# workerd via Miniflare, persisting Durable Object SQLite and R2 state on /data.
set -eu
exec node scripts/serve-selfhost.mjs "$@"
