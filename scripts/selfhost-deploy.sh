#!/usr/bin/env bash
# shellcheck disable=SC2029 # remote commands expand locally; values are validated
# Deploy the self-host edge from this checkout to an SSH host as its own
# Compose project, beside any other edges already running there. See
# docs/SELFHOST.md ("Several edges on one host").
#
#   scripts/selfhost-deploy.sh [options]
#
#   --host HOST        SSH target            [DEPLOY_HOST]  root@77.68.23.250
#   --name NAME        container, project,   [DEPLOY_NAME]  zeron-edge
#                      /opt/NAME, NAME-data volume
#   --port PORT        host port, bound to   [DEPLOY_PORT]  8788
#                      127.0.0.1
#   --tailscale-ip IP  also bind PORT here   [DEPLOY_TAILSCALE_IP]
#   --origin URL       PUBLIC_ORIGIN         [PUBLIC_ORIGIN]  https://zeron.danperks.dev
#   --memory SIZE      memory limit          [DEPLOY_MEMORY]  4g
#   --cpus N           CPU limit             [DEPLOY_CPUS]    1.0
#   --auth-mode MODE   AUTH_MODE             [AUTH_MODE]      none
#                      none, device-keys, dev or workos; a redeploy
#                      without one keeps the deployment's
#   --subnet CIDR      pin the project's     [DEPLOY_SUBNET]
#                      network, for a host whose Docker address pools are used up
#   --dry-run          print what would be written and run; touch nothing
#   --stage DIR        write what /opt/NAME would hold to a local DIR and stop,
#                      to build it as the host would; nothing is contacted
#
# Device keys (edge/src/device-keys.ts): DEVICE_AUTH_SECRET and BOOTSTRAP_TOKEN
# from the environment, else the ones the deployment's .env already holds
# (a redeploy never rotates them). --auth-mode device-keys generates any still
# missing; under none, a secret that is set turns on the transition routes.
#
# Safe to rerun: it updates its own deployment in place and refuses to take
# over a directory, container, volume or port that something else owns. It
# never edits the host's reverse proxy; it prints the snippet to add.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"

HOST="${DEPLOY_HOST:-root@77.68.23.250}"
NAME="${DEPLOY_NAME:-zeron-edge}"
PORT="${DEPLOY_PORT:-8788}"
TS_IP="${DEPLOY_TAILSCALE_IP:-}"
ORIGIN="${PUBLIC_ORIGIN:-https://zeron.danperks.dev}"
MEMORY="${DEPLOY_MEMORY:-4g}"
CPUS="${DEPLOY_CPUS:-1.0}"
AUTH="${AUTH_MODE:-}"
SUBNET="${DEPLOY_SUBNET:-}"
DEVICE_SECRET="${DEVICE_AUTH_SECRET:-}"
BOOT_TOKEN="${BOOTSTRAP_TOKEN:-}"
DRY_RUN=0
STAGE=""

log() { printf '\033[0;32m[deploy]\033[0m %s\n' "$*"; }
warn() { printf '\033[0;33m[deploy]\033[0m %s\n' "$*" >&2; }
die() {
  printf '\033[0;31m[deploy]\033[0m %s\n' "$*" >&2
  exit 1
}
usage() { sed -n '3,/^set -euo/{/^set -euo/d;s/^# \{0,1\}//;p;}' "$0"; }

while [ $# -gt 0 ]; do
  case "$1" in
    --host) HOST="${2:?}"; shift 2 ;;
    --name) NAME="${2:?}"; shift 2 ;;
    --port) PORT="${2:?}"; shift 2 ;;
    --tailscale-ip) TS_IP="${2:?}"; shift 2 ;;
    --origin) ORIGIN="${2:?}"; shift 2 ;;
    --memory) MEMORY="${2:?}"; shift 2 ;;
    --cpus) CPUS="${2:?}"; shift 2 ;;
    --auth-mode) AUTH="${2:?}"; shift 2 ;;
    --subnet) SUBNET="${2:?}"; shift 2 ;;
    --dry-run) DRY_RUN=1; shift ;;
    --stage) STAGE="${2:?}"; shift 2 ;;
    -h | --help) usage; exit 0 ;;
    *) die "unknown option: $1 (see --help)" ;;
  esac
done

AUTH_GIVEN=1
if [ -z "$AUTH" ]; then AUTH=none AUTH_GIVEN=0; fi

# Compose project names: lowercase letters, digits, '-' and '_'.
[[ "$NAME" =~ ^[a-z0-9][a-z0-9_-]*$ ]] || die "--name must match [a-z0-9][a-z0-9_-]*: $NAME"
if ! [[ "$PORT" =~ ^[0-9]+$ ]] || ((PORT < 1 || PORT > 65535)); then die "--port must be 1-65535: $PORT"; fi
[ -z "$TS_IP" ] || [[ "$TS_IP" =~ ^[0-9]{1,3}(\.[0-9]{1,3}){3}$ ]] || die "--tailscale-ip must be an IPv4 address: $TS_IP"
[[ "$ORIGIN" =~ ^https?://[^/]+$ ]] || die "--origin must be scheme://host[:port] with no path: $ORIGIN"
[[ "$MEMORY" =~ ^[0-9]+[bkmgBKMG]?$ ]] || die "--memory must look like 512m or 1g: $MEMORY"
[[ "$CPUS" =~ ^[0-9]+(\.[0-9]+)?$ ]] || die "--cpus must be a number: $CPUS"
case "$AUTH" in none | device-keys | dev | workos) ;; *) die "--auth-mode must be none, device-keys, dev or workos: $AUTH" ;; esac
SECRET_RE='^[A-Za-z0-9._~+/=-]*$'
[[ "$DEVICE_SECRET" =~ $SECRET_RE ]] || die "DEVICE_AUTH_SECRET may hold only [A-Za-z0-9._~+/=-]"
[[ "$BOOT_TOKEN" =~ $SECRET_RE ]] || die "BOOTSTRAP_TOKEN may hold only [A-Za-z0-9._~+/=-]"
[ -z "$SUBNET" ] || [[ "$SUBNET" =~ ^[0-9]{1,3}(\.[0-9]{1,3}){3}/[0-9]{1,2}$ ]] || die "--subnet must be an IPv4 CIDR: $SUBNET"

HOSTNAME_PUBLIC="${ORIGIN#*://}"
HOSTNAME_PUBLIC="${HOSTNAME_PUBLIC%%:*}"
REMOTE_DIR="/opt/$NAME"
VOLUME="$NAME-data"
MARKER=".selfhost-deploy"
COMPOSE=(docker compose -p "$NAME" -f docker-compose.selfhost.yml -f compose.override.yml)
SSH_OPTS=(-o ConnectTimeout=10 -o BatchMode=yes)

# What the image is built from, as paths in this checkout and under /opt/NAME
# alike: the build context is that directory, and the Worker imports
# apps/card-web from outside edge/ (edge/src/card-routes.ts), as
# edge/test/unit/selfhost-deploy.test.ts checks. .dockerignore keeps the
# context to these trees.
SOURCES=(edge apps/card-web)
CONTEXT_FILES=(docker-compose.selfhost.yml .dockerignore)
# Installed and built output, local state, and local secrets stay behind.
EXCLUDES=(
  --exclude node_modules --exclude .wrangler --exclude data
  --exclude /edge/dist --exclude /edge/public
  --exclude /apps/card-web/dist --exclude /apps/card-web/.compare
  --exclude .env --exclude '.env.*' --exclude .dev.vars --exclude '.dev.vars.*'
)

WORK="$(mktemp -d "${TMPDIR:-/tmp}/selfhost-deploy.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT

# ── generated files ─────────────────────────────────────────────────────────

REVISION="$(git -C "$ROOT" rev-parse --short HEAD 2>/dev/null || echo unknown)"
if [ -n "$(git -C "$ROOT" status --porcelain -- "${SOURCES[@]}" "${CONTEXT_FILES[@]}" 2>/dev/null | grep -v 'package-lock.json$' || true)" ]; then
  REVISION="$REVISION+dirty"
fi

# Rewritten once the deployment's own secrets are known (deploy, below).
write_env() {
  cat >"$WORK/.env" <<EOF
# Written by scripts/selfhost-deploy.sh; rerun it instead of editing.
EDGE_BIND=127.0.0.1:$PORT
AUTH_MODE=$AUTH
PUBLIC_ORIGIN=$ORIGIN
EOF
  if [ -n "$DEVICE_SECRET" ]; then echo "DEVICE_AUTH_SECRET=$DEVICE_SECRET" >>"$WORK/.env"; fi
  if [ -n "$BOOT_TOKEN" ]; then echo "BOOTSTRAP_TOKEN=$BOOT_TOKEN" >>"$WORK/.env"; fi
  chmod 600 "$WORK/.env"
}
write_env

{
  cat <<EOF
# Written by scripts/selfhost-deploy.sh for the "$NAME" deployment; rerun it
# instead of editing. Layered on docker-compose.selfhost.yml.
services:
  edge:
    container_name: $NAME
EOF
  if [ -n "$TS_IP" ]; then
    cat <<EOF
    # Appended to the base file's \${EDGE_BIND}:8787 (127.0.0.1:$PORT).
    ports:
      - "$TS_IP:$PORT:8787"
EOF
  fi
  cat <<EOF
    # A runaway edge gets OOM-killed and restarted instead of starving the
    # host (swap included), and can't take every core.
    mem_limit: $MEMORY
    memswap_limit: $MEMORY
    cpus: "$CPUS"
    restart: unless-stopped
    logging:
      driver: json-file
      options:
        max-size: 10m
        max-file: "3"
    healthcheck:
      test: ["CMD", "node", "-e", "fetch('http://127.0.0.1:8787/health').then(r=>process.exit(r.ok?0:1)).catch(()=>process.exit(1))"]
      interval: 30s
      timeout: 5s
      retries: 5
      # wrangler's first start under a CPU limit takes a while.
      start_period: 90s

volumes:
  zeron-edge-data:
    name: $VOLUME
EOF
  if [ -n "$SUBNET" ]; then
    cat <<EOF

networks:
  default:
    ipam:
      config:
        - subnet: $SUBNET
EOF
  fi
} >"$WORK/compose.override.yml"

printf '%s\n%s\n' "$NAME" "$REVISION" >"$WORK/$MARKER"

# Runs on the host before anything is copied: refuse to touch what isn't ours.
cat >"$WORK/preflight.sh" <<'EOF'
set -euo pipefail
name=$1 dir=$2 port=$3 ts_ip=$4 volume=$5 marker=$6
fail() { echo "preflight: $*" >&2; exit 1; }
command -v docker >/dev/null || fail "docker is not installed"
docker compose version >/dev/null 2>&1 || fail "the docker compose v2 plugin is missing"
if [ -e "$dir" ]; then
  [ -f "$dir/$marker" ] || fail "$dir exists but wasn't created by selfhost-deploy.sh"
  [ "$(head -n1 "$dir/$marker")" = "$name" ] || fail "$dir belongs to deployment '$(head -n1 "$dir/$marker")'"
fi
project_of() { docker inspect -f '{{ index .Config.Labels "com.docker.compose.project" }}' "$1" 2>/dev/null; }
if docker container inspect "$name" >/dev/null 2>&1; then
  [ "$(project_of "$name")" = "$name" ] || fail "container '$name' exists and isn't part of compose project '$name'"
fi
if docker volume inspect "$volume" >/dev/null 2>&1; then
  owner=$(docker volume inspect -f '{{ index .Labels "com.docker.compose.project" }}' "$volume")
  [ "$owner" = "$name" ] || fail "volume '$volume' exists and isn't part of compose project '$name'"
fi
publishers=$(docker ps --format '{{.Names}} {{.Ports}}' | grep -E "[:]$port->" | cut -d' ' -f1 | sort -u || true)
for other in $publishers; do
  [ "$other" = "$name" ] || fail "port $port is already published by container '$other'"
done
if [ -z "$publishers" ] && command -v ss >/dev/null && ss -ltnH | awk '{print $4}' | grep -qE "[:.]$port\$"; then
  fail "port $port is already in use on the host"
fi
if [ -n "$ts_ip" ]; then
  ip -o addr show 2>/dev/null | grep -qw "$ts_ip" || fail "$ts_ip isn't assigned to any interface (is tailscaled up?)"
fi
mkdir -p "$dir"
EOF

# Prints "<caddy|nginx> <host|container> <container-name or ->", one per proxy.
cat >"$WORK/detect-proxy.sh" <<'EOF'
found=0
if command -v docker >/dev/null; then
  while read -r cname image; do
    case "$image" in
      *caddy*) echo "caddy container $cname"; found=1 ;;
      *nginx*) echo "nginx container $cname"; found=1 ;;
    esac
  done < <(docker ps --format '{{.Names}} {{.Image}}')
fi
if [ "$found" = 0 ]; then
  { systemctl is-active --quiet caddy 2>/dev/null || pgrep -x caddy >/dev/null; } && echo "caddy host -"
  { systemctl is-active --quiet nginx 2>/dev/null || pgrep -x nginx >/dev/null; } && echo "nginx host -"
fi
true
EOF

# ── reverse-proxy snippets ──────────────────────────────────────────────────

# $1 = upstream address the proxy dials.
caddy_snippet() {
  cat <<EOF
$HOSTNAME_PUBLIC {
	# WebSocket upgrades pass through reverse_proxy as-is.
	reverse_proxy $1
}
EOF
}

nginx_snippet() {
  cat <<EOF
# In the http {} context, once per nginx:
map \$http_upgrade \$connection_upgrade {
    default upgrade;
    ''      close;
}

server {
    listen 443 ssl;
    http2 on;
    server_name $HOSTNAME_PUBLIC;
    # ssl_certificate / ssl_certificate_key: e.g. certbot --nginx -d $HOSTNAME_PUBLIC

    # Checkpoint uploads go up to 32 MiB.
    client_max_body_size 64m;

    location / {
        proxy_pass http://$1;
        proxy_http_version 1.1;
        proxy_set_header Upgrade \$http_upgrade;
        proxy_set_header Connection \$connection_upgrade;
        proxy_set_header Host \$host;
        proxy_set_header X-Forwarded-For \$proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto \$scheme;
        # Sync sockets stay open for hours.
        proxy_read_timeout 1d;
        proxy_send_timeout 1d;
        proxy_buffering off;
    }
}
EOF
}

# $1 = caddy|nginx, $2 = host|container, $3 = proxy container name.
print_snippet() {
  local upstream="127.0.0.1:$PORT"
  echo
  if [ "$2" = container ]; then
    upstream="$NAME:8787"
    log "$1 runs in container '$3', where 127.0.0.1 is the container itself. Put the"
    log "edge on the proxy's network, then proxy to $upstream:"
    echo "    docker network connect <network of $3> $NAME"
  else
    log "$1 runs on the host. Add this for $HOSTNAME_PUBLIC and reload $1:"
  fi
  echo
  "${1}_snippet" "$upstream"
}

print_all_snippets() {
  log "Reverse proxy for $HOSTNAME_PUBLIC (pick the one the host runs):"
  echo
  echo "── Caddy ──"
  caddy_snippet "127.0.0.1:$PORT"
  echo
  echo "── nginx ──"
  nginx_snippet "127.0.0.1:$PORT"
}

print_notes() {
  echo
  log "DNS: $HOSTNAME_PUBLIC must resolve to the host before the proxy can get a certificate."
  if [ "$AUTH" = none ] && [[ "$ORIGIN" == https://* ]]; then
    warn "AUTH_MODE=none: anyone who can reach $ORIGIN is the workspace's user."
    warn "Keep the hostname private (Tailscale, IP allowlist) or authenticate in the proxy."
    if [ -n "$DEVICE_SECRET" ]; then
      warn "Device keys are enrolling (transition): redeploy with --auth-mode device-keys once every device is paired."
    fi
  fi
}

# ── copy ────────────────────────────────────────────────────────────────────

# Fills $1, "host:dir" or a local directory, with what /opt/NAME holds.
# --relative keeps each source at its path in the checkout; --delete reaches
# only inside the sources, never the directory's other files.
ship() {
  (cd "$ROOT" && rsync -azR --delete -e "ssh ${SSH_OPTS[*]}" "${EXCLUDES[@]}" "${SOURCES[@]}" "$1/")
  (cd "$ROOT" && rsync -az -e "ssh ${SSH_OPTS[*]}" \
    "${CONTEXT_FILES[@]}" "$WORK/.env" "$WORK/compose.override.yml" "$WORK/$MARKER" "$1/")
}

# ── dry run ─────────────────────────────────────────────────────────────────

if [ "$DRY_RUN" = 1 ]; then
  log "Dry run: nothing is copied, started or contacted."
  log "Deployment '$NAME' → $HOST:$REMOTE_DIR (revision $REVISION)"
  for f in .env compose.override.yml "$MARKER"; do
    echo
    echo "── $REMOTE_DIR/$f ──"
    sed -E 's/^(DEVICE_AUTH_SECRET|BOOTSTRAP_TOKEN)=.*/\1=<redacted>/' "$WORK/$f"
  done
  if [ "$AUTH" = device-keys ]; then
    echo "(missing device-key secrets are taken from $REMOTE_DIR/.env, else generated)"
  fi
  echo
  echo "── would run ──"
  echo "ssh $HOST bash -s -- $NAME $REMOTE_DIR $PORT '${TS_IP}' $VOLUME $MARKER < preflight.sh"
  echo "(cd $ROOT && rsync -azR --delete $(printf '%q ' "${EXCLUDES[@]}")${SOURCES[*]} $HOST:$REMOTE_DIR/)"
  echo "(cd $ROOT && rsync -az ${CONTEXT_FILES[*]} .env compose.override.yml $MARKER $HOST:$REMOTE_DIR/)"
  echo "ssh $HOST 'cd $REMOTE_DIR && ${COMPOSE[*]} up -d --build --remove-orphans'"
  echo "ssh $HOST 'curl -fsS http://127.0.0.1:$PORT/health'"
  echo
  print_all_snippets
  print_notes
  exit 0
fi

command -v rsync >/dev/null || die "rsync is not installed locally"

# ── stage ───────────────────────────────────────────────────────────────────

if [ -n "$STAGE" ]; then
  # The host's rule for /opt/NAME: an existing directory must be this
  # deployment's own.
  if [ -e "$STAGE" ] && [ -n "$(ls -A "$STAGE")" ]; then
    [ -f "$STAGE/$MARKER" ] && [ "$(head -n1 "$STAGE/$MARKER")" = "$NAME" ] ||
      die "--stage: $STAGE isn't empty and wasn't staged for deployment '$NAME'"
  fi
  mkdir -p "$STAGE"
  STAGE="$(cd "$STAGE" && pwd)"
  ship "$STAGE"
  log "Staged what $HOST:$REMOTE_DIR would hold ($REVISION) in $STAGE"
  log "Build it as the host would: (cd $STAGE && ${COMPOSE[*]} build)"
  exit 0
fi

# ── deploy ──────────────────────────────────────────────────────────────────

ssh "${SSH_OPTS[@]}" "$HOST" true || die "can't reach $HOST over SSH"

log "Preflight on $HOST"
ssh "${SSH_OPTS[@]}" "$HOST" bash -s -- "$NAME" "$REMOTE_DIR" "$PORT" "$TS_IP" "$VOLUME" "$MARKER" \
  <"$WORK/preflight.sh" || die "preflight failed; nothing was changed"

# Keep the deployment's device-key secrets: rotating DEVICE_AUTH_SECRET would
# change the edge's pin and void every bearer, and devices know the old token.
remote_env="$(ssh "${SSH_OPTS[@]}" "$HOST" "cat '$REMOTE_DIR/.env' 2>/dev/null" || true)"
remote_value() { sed -n "s/^$1=//p" <<<"$remote_env" | tail -n1; }
[ -n "$DEVICE_SECRET" ] || DEVICE_SECRET="$(remote_value DEVICE_AUTH_SECRET)"
[ -n "$BOOT_TOKEN" ] || BOOT_TOKEN="$(remote_value BOOTSTRAP_TOKEN)"
# Never drop a deployment back to an open edge by leaving the flag off.
remote_auth="$(remote_value AUTH_MODE)"
if [ "$AUTH_GIVEN" = 0 ] && [ -n "$remote_auth" ] && [ "$remote_auth" != "$AUTH" ]; then
  case "$remote_auth" in none | device-keys | dev | workos) ;; *) die "$REMOTE_DIR/.env has an unknown AUTH_MODE: $remote_auth" ;; esac
  log "Keeping the deployment's AUTH_MODE=$remote_auth (pass --auth-mode to change it)"
  AUTH="$remote_auth"
fi
if [ "$AUTH" = device-keys ]; then
  if [ -z "$DEVICE_SECRET" ]; then
    DEVICE_SECRET="$(openssl rand -hex 32)"
    log "Generated DEVICE_AUTH_SECRET (kept in $HOST:$REMOTE_DIR/.env)"
  fi
  if [ -z "$BOOT_TOKEN" ]; then
    BOOT_TOKEN="$(openssl rand -hex 32)"
    log "Generated BOOTSTRAP_TOKEN (read it from $HOST:$REMOTE_DIR/.env)"
  fi
fi
write_env

log "Copying ${SOURCES[*]} ($REVISION) to $HOST:$REMOTE_DIR"
ship "$HOST:$REMOTE_DIR"

log "Building and starting '$NAME'"
ssh "${SSH_OPTS[@]}" "$HOST" "cd '$REMOTE_DIR' && ${COMPOSE[*]} up -d --build --remove-orphans"

log "Waiting for the healthcheck"
status=starting
for _ in $(seq 1 40); do
  status="$(ssh "${SSH_OPTS[@]}" "$HOST" "docker inspect -f '{{.State.Health.Status}}' '$NAME'" 2>/dev/null || echo missing)"
  [ "$status" = healthy ] && break
  [ "$status" = unhealthy ] && break
  sleep 5
done
if [ "$status" = healthy ]; then
  log "Healthy: $(ssh "${SSH_OPTS[@]}" "$HOST" "curl -fsS http://127.0.0.1:$PORT/health" 2>/dev/null || echo '(curl unavailable)')"
else
  warn "'$NAME' is $status; see: ssh $HOST docker logs --tail 100 $NAME"
fi

proxies="$(ssh "${SSH_OPTS[@]}" "$HOST" bash -s <"$WORK/detect-proxy.sh" 2>/dev/null || true)"
if [ -z "$proxies" ]; then
  warn "No Caddy or nginx found on $HOST."
  print_all_snippets
else
  while read -r kind where cname; do
    print_snippet "$kind" "$where" "$cname"
  done <<<"$proxies"
fi
print_notes
