# Self-hosting the edge

Run the same `edge/` Worker that backs `edge.zeron.sh` on your own machine:
local workerd via `wrangler dev`, Durable Object and R2 state on disk, no
Cloudflare account, no WorkOS. Every device you point at it lands in one
shared workspace, so you get multi-device sync without an account.

## Quick start

```bash
docker compose -f docker-compose.selfhost.yml up --build
curl -s localhost:8787/health
# {"ok":true,"auth":"none","userId":"local","orgId":"local"}
```

The edge has no login, so Compose publishes it on `127.0.0.1` only: other
machines cannot reach it until you say which network may. To use it from a
phone or a second computer, publish it on that network's address and tell
devices what to dial:

```bash
EDGE_BIND=192.168.1.20:8787 PUBLIC_ORIGIN=http://192.168.1.20:8787 \
  docker compose -f docker-compose.selfhost.yml up --build
```

`EDGE_BIND=0.0.0.0:8787` publishes on every interface the host has, public
ones included; prefer one LAN or tailnet address. Read
[What `AUTH_MODE=none` means](#what-auth_modenone-means) first.

Point an engine at it. Setting `ZERON_WORKOS_CLIENT_ID` to the empty string
turns the built-in production login off; because `ZERON_EDGE_URL` names an
edge explicitly, the engine probes its `/health`, sees `auth: "none"`, adopts
the edge's identity and enables sync. No `zeron login`. (A dev-mode engine
with no `ZERON_EDGE_URL` never touches the network — that behaviour is
unchanged.)

The engine remembers that identity in its data dir (`selfhost.json`). A later
start that cannot reach the edge (a login before the network is up, the edge
restarting) opens the same workspace and syncs once the edge answers. Only
the very first start needs the edge: it retries `/health` for up to half a
minute, then runs offline until restarted.

```bash
ZERON_EDGE_URL=http://localhost:8787 ZERON_WORKOS_CLIENT_ID= zeron headless
```

To make it stick across reboots, install the daemon with those variables in
the environment — `zeron daemon install` bakes `ZERON_EDGE_URL` and
`ZERON_WORKOS_CLIENT_ID` into the service unit:

```bash
ZERON_EDGE_URL=https://zeron.example.net ZERON_WORKOS_CLIENT_ID= zeron daemon install
```

The desktop app (the zgx interface, `apps/zgx`) follows `ZERON_EDGE_URL` in
its bundle's `LSEnvironment`: its own account calls, the engine it starts and
its update feed all use that edge (`apps/zgx/src/auth.rs` `self_hosted`). A
stock release build without it is production's and stays so.

### Desktop app from source

`scripts/selfhost-install-macos.sh` builds this checkout (the engine, and the
interface in `apps/zgx`, which needs Zig 0.16), installs
`/Applications/Zeron.app` and launches it, with the variables baked into the
bundle's `LSEnvironment` so Dock and Finder launches see them too:

```bash
scripts/selfhost-install-macos.sh --edge https://zeron.example.net
```

`--edge` is required: the interface has no local-only mode (for that, run
`zeron headless` with `ZERON_WORKOS_CLIENT_ID=` and no `ZERON_EDGE_URL`).
Every install also sets `ZERON_AUTO_UPDATE=0`, so the app never swaps itself
for a stock release; the update strip still reports new releases, and
installing one from there replaces this build.

The interface's sign-in, setup and account screens were written for the hosted
edge and have not been run against an `AUTH_MODE=none` edge yet:
`docs/forge-desktop-port.md`, group 0.

## What `AUTH_MODE=none` means

There is no bearer check. Every request is treated as the single fixed user
and org configured on the edge (`SELFHOST_USER_ID` / `SELFHOST_ORG_ID`,
default `local` / `local`), which is Zeron's one-user-many-devices model with
the identity supplied by the server instead of a login.

That also means **anyone who can reach the port is that user**. Put the edge
on a private network — a LAN, Tailscale, or behind a reverse proxy that does
its own authentication. Do not expose port 8787 to the public internet.

The one caller the edge does turn away is a web browser, because a page open
on any machine that can reach the port could otherwise act as you. It answers
`403` to a request that carries an `Origin` header (every WebSocket and every
cross-site `fetch` or form post from a page does), and to one whose `Host` is
a DNS name other than `PUBLIC_ORIGIN`'s (how a DNS-rebinding page reaches a
private address). `/health`, `/install.sh` and `/releases/*` stay open.
Zeron's apps and engines send no `Origin`, so they only need to dial the edge
by an address it answers to: an IP address, `localhost`, or the
`PUBLIC_ORIGIN` hostname. For any other name (`mac.local`, a tailnet name, a
Compose service name) set `PUBLIC_ORIGIN` to it, and have a reverse proxy
pass the public `Host` through, as the snippets `selfhost-deploy.sh` prints
do. This is not authentication: a script, or another device on the network,
is still that user.

Compared with `AUTH_MODE=dev` (which already existed for local development),
`none` moves the identity to the edge: devices no longer need a matching
`ZERON_EDGE_TOKEN=user@org`, they just need the URL. An explicit
`ZERON_EDGE_TOKEN` is ignored against a `none` edge, because the edge will
only authorize rooms under its own org anyway.

## Configuration

| Variable | Default | Purpose |
| --- | --- | --- |
| `AUTH_MODE` | `none` | Leave as `none` for self-host. `dev` and `workos` behave as in `wrangler.jsonc`. |
| `SELFHOST_USER_ID` | `local` | The user every caller becomes. |
| `SELFHOST_ORG_ID` | `local` | The org every caller becomes. Changing it after first use starts a fresh workspace. |
| `EDGE_BIND` | `127.0.0.1:8787` | Host `[ip:]port` the compose file publishes the edge on. Loopback by default; a LAN or tailnet address (`192.168.1.20:8787`) lets other devices in. A bare port (`8787`) or `0.0.0.0:8787` publishes on every interface. |
| `PUBLIC_ORIGIN` | unset | The URL other devices should dial (`http://192.168.1.20:8787`, `https://zeron.tailnet.ts.net`). Advertised on `/health` as `publicOrigin`; the desktop's pairing QR uses it. Its hostname is the only DNS name the edge answers to; IP addresses and `localhost` always work. |
| `DEVICE_AUTH_SECRET` | unset | Device keys (below): signs the edge's 5-minute `zd1.*` bearers. Its SHA-256 prefix is the `edgePin` on `/health`. |
| `BOOTSTRAP_TOKEN` | unset | Device keys: the operator's `X-Bootstrap-Token` (engine: `ZERON_BOOTSTRAP_TOKEN`), which registers a device directly and mints pairing codes. |

### Device keys (`AUTH_MODE=device-keys`)

Each device keeps its own Ed25519 key (`{data_dir}/device-key.pkcs8` for an
engine, the Keychain on iPhone) and trades a signed challenge at
`POST /v1/devices/token` for a 5-minute bearer. Every route but `/health`,
`/releases/*` and the enrolment routes then needs one; revoking a device
(`POST /v1/devices/revoke`) shuts it out on its next request. See
`edge/src/device-keys.ts` for the routes.

To switch without locking anyone out, first redeploy with `AUTH_MODE=none`
and `DEVICE_AUTH_SECRET` set (the transition): unauthenticated clients keep
working while devices enrol. Start one engine with `ZERON_BOOTSTRAP_TOKEN`
(or `ZERON_PAIR_CODE`); its Settings → Devices QR then carries a single-use
pairing code (`zeron://pair?v=2&origin=…&code=…&pin=…`), which a phone
already signed in to that edge accepts as an in-place upgrade. Once
`GET /v1/devices` lists every device, redeploy with `--auth-mode device-keys`.

State lives in the `zeron-edge-data` Docker volume (`/data` in the
container): Durable Object SQLite for rooms and registries, and the R2-backed
object store for attachments and backups. Back it up like any other volume.

### Phone

Settings → Devices on the desktop shows a QR code for the edge its engine is
using. On the iPhone app's sign-in screen, choose **Self-hosted server** and
scan it (or type the URL). The phone probes `/health`, adopts the edge's
identity, and remembers it across launches; **Sign out** forgets it.

If the desktop reaches the edge as `localhost`, the phone can't: publish the
edge on an address the phone can reach (`EDGE_BIND`, above), set
`PUBLIC_ORIGIN` to it, and the QR carries that instead. iOS only allows plain `http://` to local-network hosts (IPs,
`.local`, unqualified names); a fully qualified name such as a `*.ts.net`
host needs `https://` (Tailscale Serve, Caddy). The QR hands over full
access to the workspace, so treat it like the URL itself.

### Without Docker

```bash
cd edge
npm ci
npm run dev:selfhost          # wrangler dev, persisted to ./data, on 127.0.0.1:8787
```

For other devices, run the same command on the address they should reach:

```bash
npx wrangler dev --config wrangler.selfhost.jsonc --port 8787 --ip 192.168.1.20 --local --persist-to ./data
```

### Updates

Clients look for release artifacts on the edge they are pointed at
(`/releases/manifest.json`). A self-hosted edge has none, so `zeron update`
and the in-app auto-update log a warning and do nothing; update the binary
the way you installed it. Publishing your own builds into the `RELEASES`
bucket makes the normal flow work again.

### TLS

workerd serves plain HTTP. For anything beyond one machine, terminate TLS
in front of it (Caddy, nginx, Tailscale Serve) and give clients the `https://`
URL. WebSocket upgrades must be passed through.

## Several edges on one host

`scripts/selfhost-deploy.sh` deploys this checkout's edge to an SSH host as
its own Compose project, so it runs beside edges already there (say, an older
release's edge that older clients still use) without touching them:

```bash
scripts/selfhost-deploy.sh --dry-run          # print the generated files and commands
scripts/selfhost-deploy.sh --stage /tmp/edge  # write what the host would get to a local directory, to build it first
scripts/selfhost-deploy.sh                    # root@77.68.23.250 → zeron-edge on 127.0.0.1:8788
scripts/selfhost-deploy.sh --tailscale-ip 100.117.92.112   # also bind 8788 on the tailnet
```

`--help` lists the options (host, name, port, Tailscale IP, `PUBLIC_ORIGIN`,
memory and CPU limits, `AUTH_MODE`). A deployment named `NAME` owns:

- `/opt/NAME`: `edge/` and `apps/card-web/` (which the Worker imports), laid
  out as in the checkout; `docker-compose.selfhost.yml` and `.dockerignore`;
  and a generated `compose.override.yml` and `.env`. The image is built there,
  from that directory.
- Compose project and container `NAME`, volume `NAME-data`.
- One host port bound to `127.0.0.1` (plus the Tailscale IP if given), never
  `0.0.0.0`: only the reverse proxy and the tailnet reach it.

It stops before changing anything if the directory, container, volume or port
belongs to something else, and a rerun with the same options updates the
deployment in place. It never edits the reverse proxy: it looks for Caddy or
nginx on the host and prints the site block to add for the `PUBLIC_ORIGIN`
hostname (both, if it finds neither).

Two edges side by side:

| Hostname | Container | Host port | Volume | For |
| --- | --- | --- | --- | --- |
| `comet.danperks.dev` | `comet-edge` | existing | existing | Comet-era clients |
| `zeron.danperks.dev` | `zeron-edge` | `127.0.0.1:8788` | `zeron-edge-data` | Zeron clients |

Point each client at the edge from its own release: a newer client against an
older edge calls sync routes the older edge doesn't have, and never syncs. The
two edges are separate workspaces; nothing moves between them.

### Upgrading and going back

Rerunning the script with the same options is the upgrade: it rebuilds the
image from this checkout and recreates the container on the same volume.
Rooms take up storage changes as each is next opened, and devices reconnect
by themselves. Upgrade the edge before the devices.

Keep a way back first. On the host, for a deployment named `NAME`:

```bash
docker tag NAME-edge NAME-edge:previous            # the image that is running now
cp -a /opt/NAME /opt/NAME.previous                 # and what it was built from
docker stop NAME
docker run --rm --entrypoint tar -v NAME-data:/data -v /root:/backup NAME-edge \
  czf /backup/NAME-data.tgz -C /data .             # the volume, at rest
docker start NAME
```

To go back, put the previous image on the same volume:

```bash
docker tag NAME-edge:previous NAME-edge
cd /opt/NAME.previous && docker compose -p NAME -f docker-compose.selfhost.yml \
  -f compose.override.yml up -d --no-build --force-recreate
```

That is safe because of two settings in `wrangler.selfhost.jsonc`:

- `CHAT_ROOM_WRITE_THROUGH` and `REGISTRY_ROOM_WRITE_THROUGH` are `"1"`. The
  edge works out a room's head from its rows and stores a copy only every five
  minutes; an older edge reads the copy, and one started on a stale copy gives
  the next row a number already in use. With these on, the copy is written
  with every push.
- `CHAT_RELAY_LAYER` is unset, so chats stay on stored rows. A room that holds
  a relay queue cannot be served by an edge from before the relay layer, so
  turning it on ends going back to one (`docs/design/relay-layer.md`).

If you would rather return to the moment of the backup, stop the container,
empty the volume, unpack the archive into it, and start the previous image.
What devices synced after the backup is still on them: each pushes its
workspace rows again when it reconnects, and a chat's rows when the chat is
next opened.

Docker binds the Tailscale IP only once `tailscaled` has assigned it. If Docker
starts the container before that after a reboot, the start can fail; `docker
start NAME` fixes it.

### Why the memory limit

A deployment is capped at 4 GB of memory with swap capped at the same
(`--memory`), 1 CPU (`--cpus`), and 3 × 10 MB of container logs. Without a cap
an edge can use all of the host's memory: when a mismatched client had one
edge serve full checkpoints and registry snapshots nonstop, it grew until the
host swapped itself unreachable, taking SSH, the proxy and every other
container down with it. With the cap the kernel OOM-kills only that container
and `restart: unless-stopped` brings it back; the CPU cap keeps the rest of the
host responsive meanwhile, and log rotation stops a warning storm from filling
the disk. The 1 GB default was too small for the live `zeron-edge` worker:
workerd sat near the cap and the cgroup OOM-killed it every hour until the
runtime stopped answering. Check `docker stats NAME` under normal use and
leave headroom when changing it. An edge deployed another way can get the
same guard in place:
`docker update --memory 4g --memory-swap 4g --cpus 1 comet-edge`.

With `AUTH_MODE=none`, anyone who can reach the hostname is the workspace's
user. A public name like `zeron.danperks.dev` needs the proxy to restrict who
reaches it (an IP allowlist, or serve it on the tailnet only).

## Keeping `wrangler.selfhost.jsonc` current

The self-host config is a copy of `wrangler.jsonc` minus the Cloudflare
account, routes and production vars. When a new Durable Object class or
migration is added to `wrangler.jsonc`, add it here too — a class missing
from the self-host bindings is a room the Worker cannot route to.
