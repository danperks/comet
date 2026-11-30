# Zeron edge — self-host image.
# The same Worker + Durable Object + R2 code as production, pre-bundled at
# build time and run directly under local workerd (via Miniflare) with rooms
# and blobs persisted to /data.
#
# Build from the repository root: the Worker imports apps/card-web from
# outside edge/, and the root .dockerignore keeps the context to those two.
#
#   docker build -f edge/Dockerfile -t zeron-edge .
#   docker run --rm -p 127.0.0.1:8787:8787 -v zeron-edge-data:/data zeron-edge
#
# See docs/SELFHOST.md.
FROM node:22-bookworm-slim

# edge/ is /app, so what it imports as ../../apps/… is /apps/…: the
# repository's layout, with edge/ named app.
WORKDIR /app

RUN apt-get update \
  && apt-get install -y --no-install-recommends ca-certificates \
  && rm -rf /var/lib/apt/lists/*

COPY edge/package.json edge/package-lock.json ./
RUN npm ci

COPY edge/tsconfig.json edge/wrangler.selfhost.jsonc edge/docker-entrypoint.sh ./
COPY edge/scripts/serve-selfhost.mjs ./scripts/serve-selfhost.mjs
COPY edge/src ./src
# The main Worker imports the vault's RPC types (src/env.ts, src/vault-routes.ts).
COPY edge/vault/src ./vault/src
# The member card pages (src/card-routes.ts, src/card-image.ts) are rendered
# by ../../apps/card-web/site/pages.mjs.
COPY apps/card-web/site /apps/card-web/site

RUN chmod +x docker-entrypoint.sh

# Guard any ad-hoc wrangler CLI invocations inside the container (e.g. R2
# uploads via scripts/publish-fleet.sh) from enabling the trace store/explorer.
ENV AUTH_MODE=none \
    SELFHOST_USER_ID=local \
    SELFHOST_ORG_ID=local \
    X_LOCAL_OBSERVABILITY=false \
    X_LOCAL_EXPLORER=false \
    npm_config_update_notifier=false

# Bundle the Worker once at image build time into /app/dist. docker-entrypoint.sh
# loads this pre-built bundle directly via Miniflare (no wrangler dev, no esbuild,
# no inspector workerd at runtime), while keeping wrangler in node_modules for
# scripts/publish-fleet.sh's `wrangler r2 object put`.
RUN WRANGLER_SEND_METRICS=false npx wrangler deploy --dry-run \
    --config wrangler.selfhost.jsonc --outdir /app/dist \
  && rm -rf .wrangler

EXPOSE 8787
VOLUME ["/data"]

ENTRYPOINT ["./docker-entrypoint.sh"]
