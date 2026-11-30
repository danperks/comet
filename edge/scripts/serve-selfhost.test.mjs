import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { existsSync, mkdtempSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import net from "node:net";
import { tmpdir } from "node:os";
import path from "node:path";
import { after, before, describe, it } from "node:test";
import { fileURLToPath } from "node:url";

import {
  buildBindings,
  buildMiniflareOptions,
  parseJsonc,
  resolveDurableObjectSqliteMap
} from "./serve-selfhost.mjs";

const EDGE_DIR = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const WRANGLER_BIN = path.join(EDGE_DIR, "node_modules", ".bin", "wrangler");
const SERVE_SCRIPT = path.join(EDGE_DIR, "scripts", "serve-selfhost.mjs");
const SELFHOST_CONFIG = path.join(EDGE_DIR, "wrangler.selfhost.jsonc");

function getFreePort() {
  return new Promise((resolve, reject) => {
    const server = net.createServer();
    server.unref();
    server.on("error", reject);
    server.listen(0, "127.0.0.1", () => {
      const addr = server.address();
      const port = typeof addr === "object" && addr ? addr.port : 0;
      server.close((err) => (err ? reject(err) : resolve(port)));
    });
  });
}

async function waitForHealth(url, child, logs, timeoutMs = 30_000) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (child.exitCode !== null) {
      throw new Error(`Process exited early with code ${child.exitCode}:\n${logs.join("")}`);
    }
    try {
      const res = await fetch(`${url}/health`);
      if (res.ok) return await res.json();
    } catch {
      // retry until ready
    }
    await new Promise((r) => setTimeout(r, 150));
  }
  throw new Error(`Timed out waiting for ${url}/health:\n${logs.join("")}`);
}

function getDescendants(rootPid) {
  const out = execFileSync("ps", ["-eo", "pid=,ppid=,comm=,args="], { encoding: "utf8" });
  const procs = out
    .split("\n")
    .map((line) => line.trim())
    .filter(Boolean)
    .map((line) => {
      const match = line.match(/^(\d+)\s+(\d+)\s+(\S+)\s+(.*)$/);
      if (!match) return null;
      return {
        pid: Number(match[1]),
        ppid: Number(match[2]),
        comm: match[3],
        args: match[4]
      };
    })
    .filter(Boolean);

  const byParent = new Map();
  for (const p of procs) {
    if (!byParent.has(p.ppid)) byParent.set(p.ppid, []);
    byParent.get(p.ppid).push(p);
  }

  const descendants = [];
  const queue = [rootPid];
  while (queue.length > 0) {
    const pid = queue.shift();
    for (const child of byParent.get(pid) ?? []) {
      descendants.push(child);
      queue.push(child.pid);
    }
  }
  return descendants;
}

async function stopChild(child, timeoutMs = 10_000) {
  if (child.exitCode !== null) return child.exitCode;
  const exited = new Promise((resolve) => child.once("exit", (code, signal) => resolve({ code, signal })));
  child.kill("SIGTERM");
  const timer = setTimeout(() => {
    if (child.exitCode === null) child.kill("SIGKILL");
  }, timeoutMs);
  timer.unref();
  const res = await exited;
  clearTimeout(timer);
  return res;
}

function listObjectSqliteFiles(dir) {
  if (!existsSync(dir)) return [];
  return readdirSync(dir)
    .filter((f) => /^[0-9a-f]{64}\.sqlite$/.test(f))
    .sort();
}

describe("serve-selfhost unit helpers", () => {
  it("parses JSONC with comments and trailing commas while preserving URLs in strings", () => {
    const parsed = parseJsonc(`{
      // line comment
      "url": "https://example.com/a//b", /* block comment */
      "items": [1, 2,],
    }`);
    assert.deepEqual(parsed, { url: "https://example.com/a//b", items: [1, 2] });
  });

  it("maps wrangler.selfhost.jsonc migrations to useSQLite: true for all 6 DO classes", () => {
    const sqliteMap = resolveDurableObjectSqliteMap([
      { tag: "v1", new_sqlite_classes: ["SessionRoom", "DeviceRoom"] },
      { tag: "v2", new_sqlite_classes: ["RegistryRoom"] },
      { tag: "v3", new_sqlite_classes: ["ChatRoom"] },
      { tag: "v4", new_sqlite_classes: ["PreviewRoom"] },
      { tag: "v7", new_sqlite_classes: ["ScreenRelayRoom"] }
    ]);
    for (const cls of [
      "SessionRoom",
      "DeviceRoom",
      "PreviewRoom",
      "RegistryRoom",
      "ChatRoom",
      "ScreenRelayRoom"
    ]) {
      assert.equal(sqliteMap.get(cls), true, `${cls} must have useSQLite=true`);
    }
  });

  it("matches docker-entrypoint.sh env binding semantics", () => {
    const configVars = {
      WORKOS_CLIENT_ID: "",
      AUTH_MODE: "none",
      SELFHOST_USER_ID: "local",
      SELFHOST_ORG_ID: "local",
      CHAT_ROOM_WRITE_THROUGH: "1",
      REGISTRY_ROOM_WRITE_THROUGH: "1"
    };

    // Empty secrets stay unset (matching docker-entrypoint.sh's `[ -n ... ]` check).
    const emptyEnvBindings = buildBindings(configVars, {
      AUTH_MODE: "",
      SELFHOST_USER_ID: "",
      SELFHOST_ORG_ID: "",
      PUBLIC_ORIGIN: "",
      DEVICE_AUTH_SECRET: "",
      BOOTSTRAP_TOKEN: ""
    });
    assert.equal(emptyEnvBindings.AUTH_MODE, "none");
    assert.equal(emptyEnvBindings.SELFHOST_USER_ID, "local");
    assert.equal(emptyEnvBindings.SELFHOST_ORG_ID, "local");
    assert.equal(emptyEnvBindings.PUBLIC_ORIGIN, "");
    assert.equal(emptyEnvBindings.WORKOS_CLIENT_ID, "");
    assert.equal(emptyEnvBindings.CHAT_ROOM_WRITE_THROUGH, "1");
    assert.equal(emptyEnvBindings.REGISTRY_ROOM_WRITE_THROUGH, "1");
    assert.equal("DEVICE_AUTH_SECRET" in emptyEnvBindings, false);
    assert.equal("BOOTSTRAP_TOKEN" in emptyEnvBindings, false);

    // Non-empty secrets and overrides are forwarded.
    const populatedBindings = buildBindings(configVars, {
      AUTH_MODE: "device-keys",
      SELFHOST_USER_ID: "dan",
      SELFHOST_ORG_ID: "home",
      PUBLIC_ORIGIN: "https://zeron.example.test",
      DEVICE_AUTH_SECRET: "secret-abc",
      BOOTSTRAP_TOKEN: "boot-xyz",
      CHAT_ROOM_WRITE_THROUGH: "0"
    });
    assert.equal(populatedBindings.AUTH_MODE, "device-keys");
    assert.equal(populatedBindings.SELFHOST_USER_ID, "dan");
    assert.equal(populatedBindings.SELFHOST_ORG_ID, "home");
    assert.equal(populatedBindings.PUBLIC_ORIGIN, "https://zeron.example.test");
    assert.equal(populatedBindings.DEVICE_AUTH_SECRET, "secret-abc");
    assert.equal(populatedBindings.BOOTSTRAP_TOKEN, "boot-xyz");
    assert.equal(populatedBindings.CHAT_ROOM_WRITE_THROUGH, "0");
  });
});

describe("serve-selfhost storage & runtime compatibility", () => {
  let tmpRoot;
  let distDir;
  let persistDir;

  before(() => {
    tmpRoot = mkdtempSync(path.join(tmpdir(), "zeron-serve-selfhost-"));
    distDir = path.join(tmpRoot, "dist");
    persistDir = path.join(tmpRoot, "data");

    // 1. Pre-bundle the selfhost Worker exactly as edge/Dockerfile does.
    execFileSync(
      WRANGLER_BIN,
      ["deploy", "--dry-run", "--config", SELFHOST_CONFIG, "--outdir", distDir],
      {
        cwd: EDGE_DIR,
        env: { ...process.env, WRANGLER_SEND_METRICS: "false" },
        stdio: "pipe"
      }
    );
  });

  after(() => {
    if (tmpRoot) rmSync(tmpRoot, { recursive: true, force: true });
  });

  it("configures Miniflare with all 6 SQLite DOs, both R2 buckets, and text .sh module", () => {
    const { options } = buildMiniflareOptions({
      configPath: SELFHOST_CONFIG,
      distDir,
      persistTo: persistDir,
      host: "127.0.0.1",
      port: 8787,
      env: {}
    });

    assert.equal(options.resourcePersistencePath, path.join(persistDir, "v3"));
    assert.equal(options.inspectorPort, undefined);
    assert.equal(options.unsafeLocalExplorer, false);
    assert.equal(options.unsafeObservability, false);

    const [worker] = options.workers;
    assert.equal(worker.name, "zeron-edge-selfhost");
    assert.deepEqual(worker.r2Buckets, {
      BLOBS: "zeron-selfhost-blobs",
      RELEASES: "zeron-selfhost-releases"
    });
    for (const [binding, className] of [
      ["SESSION_ROOMS", "SessionRoom"],
      ["DEVICE_ROOMS", "DeviceRoom"],
      ["PREVIEW_ROOMS", "PreviewRoom"],
      ["REGISTRY_ROOMS", "RegistryRoom"],
      ["CHAT_ROOMS", "ChatRoom"],
      ["SCREEN_RELAY", "ScreenRelayRoom"]
    ]) {
      assert.deepEqual(worker.durableObjects[binding], { className, useSQLite: true });
    }
    assert.equal(worker.modules[0].type, "ESModule");
    assert.ok(worker.modules[0].path.endsWith("/index.js"));
    assert.ok(
      worker.modules.some((m) => m.type === "Text" && m.path.endsWith("install.sh")),
      "bundled install.sh Text module must be collected"
    );
  });

  it(
    "shares exact /data/v3 DO SQLite & R2 layout with wrangler dev + wrangler r2 put, with 1 workerd and 0 esbuild",
    { timeout: 120_000 },
    async () => {
      // ── Step 1: Write a release artifact using `wrangler r2 object put` (publish-fleet.sh path) ──
      const releasePayload = JSON.stringify({
        version: "0.2.999-test",
        files: { "zeron-test.tar.gz": { sha256: "deadbeef" } }
      });
      const releaseFile = path.join(tmpRoot, "manifest.json");
      writeFileSync(releaseFile, releasePayload);

      execFileSync(
        WRANGLER_BIN,
        [
          "r2",
          "object",
          "put",
          "zeron-selfhost-releases/test-manifest.json",
          "--file",
          releaseFile,
          "--local",
          "--persist-to",
          persistDir,
          "--config",
          SELFHOST_CONFIG
        ],
        {
          cwd: EDGE_DIR,
          env: {
            ...process.env,
            WRANGLER_SEND_METRICS: "false",
            X_LOCAL_OBSERVABILITY: "false",
            X_LOCAL_EXPLORER: "false"
          },
          stdio: "pipe"
        }
      );

      // ── Step 2: Write DO + R2 state via `wrangler dev` to establish exact ground-truth /data/v3 layout ──
      const wranglerPort = await getFreePort();
      const wranglerUrl = `http://127.0.0.1:${wranglerPort}`;
      const wranglerLogs = [];
      const wranglerProc = spawn(
        WRANGLER_BIN,
        [
          "dev",
          "--config",
          SELFHOST_CONFIG,
          "--ip",
          "127.0.0.1",
          "--port",
          String(wranglerPort),
          "--local",
          "--persist-to",
          persistDir,
          "--var",
          "AUTH_MODE:none",
          "--var",
          "SELFHOST_USER_ID:local",
          "--var",
          "SELFHOST_ORG_ID:local"
        ],
        {
          cwd: EDGE_DIR,
          env: {
            ...process.env,
            WRANGLER_SEND_METRICS: "false",
            X_LOCAL_OBSERVABILITY: "false",
            X_LOCAL_EXPLORER: "false"
          },
          stdio: ["ignore", "pipe", "pipe"]
        }
      );
      wranglerProc.stdout.on("data", (d) => wranglerLogs.push(d.toString()));
      wranglerProc.stderr.on("data", (d) => wranglerLogs.push(d.toString()));

      const sidecarPayload = { repos: [{ path: "/srv/demo", name: "demo" }] };
      const chatTailPayload = {
        chatId: "compat-chat-1",
        messages: [{ id: "m1", role: "user", text: "hello from wrangler dev" }]
      };
      const blobPayload = "tool-output-written-by-wrangler-dev";

      try {
        await waitForHealth(wranglerUrl, wranglerProc, wranglerLogs, 45_000);

        // Claim the DeviceRoom as host via WebSocket, then write a sidecar slot.
        const hostWs = new WebSocket(`ws://127.0.0.1:${wranglerPort}/device/compat-dev-1/ws?role=host`);
        await new Promise((resolve, reject) => {
          hostWs.onopen = resolve;
          hostWs.onerror = reject;
        });
        hostWs.close();
        await new Promise((resolve) => {
          if (hostWs.readyState === WebSocket.CLOSED) resolve();
          else hostWs.onclose = resolve;
        });

        const sidecarPost = await fetch(`${wranglerUrl}/device/compat-dev-1/sidecar/repos`, {
          method: "POST",
          headers: { "content-type": "application/json" },
          body: JSON.stringify(sidecarPayload)
        });
        assert.equal(sidecarPost.status, 200);

        const tailPut = await fetch(`${wranglerUrl}/chat2/compat-chat-1/tail`, {
          method: "PUT",
          headers: { "content-type": "application/json" },
          body: JSON.stringify(chatTailPayload)
        });
        assert.equal(tailPut.status, 200);

        const regStats = await fetch(`${wranglerUrl}/registry/local/stats`);
        assert.equal(regStats.status, 200);

        const blobPut = await fetch(`${wranglerUrl}/blob/compat-chat-1/part-1`, {
          method: "PUT",
          headers: { "content-type": "text/plain; charset=utf-8" },
          body: blobPayload
        });
        assert.equal(blobPut.status, 200);
      } finally {
        await stopChild(wranglerProc);
      }

      // Snapshot exact DO directory names and SQLite filenames created by wrangler dev + r2 put.
      const doRoot = path.join(persistDir, "v3", "do");
      const r2Root = path.join(persistDir, "v3", "r2");
      const r2MetaDir = path.join(r2Root, "miniflare-R2BucketObject");

      const wranglerDoDirs = readdirSync(doRoot).sort();
      assert.ok(wranglerDoDirs.includes("zeron-edge-selfhost-DeviceRoom"));
      assert.ok(wranglerDoDirs.includes("zeron-edge-selfhost-ChatRoom"));
      assert.ok(wranglerDoDirs.includes("zeron-edge-selfhost-RegistryRoom"));

      const wranglerDeviceSqlite = listObjectSqliteFiles(path.join(doRoot, "zeron-edge-selfhost-DeviceRoom"));
      const wranglerChatSqlite = listObjectSqliteFiles(path.join(doRoot, "zeron-edge-selfhost-ChatRoom"));
      const wranglerRegSqlite = listObjectSqliteFiles(path.join(doRoot, "zeron-edge-selfhost-RegistryRoom"));
      const wranglerR2Sqlite = listObjectSqliteFiles(r2MetaDir);

      assert.equal(
        wranglerDeviceSqlite.length,
        1,
        `expected 1 DeviceRoom sqlite file, got: ${JSON.stringify(wranglerDeviceSqlite)}`
      );
      assert.equal(wranglerChatSqlite.length, 1);
      assert.equal(wranglerRegSqlite.length, 1);
      assert.equal(wranglerR2Sqlite.length, 2, "expected 2 R2 bucket sqlite hashes (BLOBS + RELEASES)");

      // ── Step 3: Start lean `serve-selfhost.mjs` against the EXACT same persist dir ──
      const leanPort = await getFreePort();
      const leanUrl = `http://127.0.0.1:${leanPort}`;
      const leanLogs = [];
      const leanProc = spawn(
        process.execPath,
        [
          SERVE_SCRIPT,
          "--host",
          "127.0.0.1",
          "--port",
          String(leanPort),
          "--persist-to",
          persistDir,
          "--outdir",
          distDir,
          "--config",
          SELFHOST_CONFIG
        ],
        {
          cwd: EDGE_DIR,
          env: {
            ...process.env,
            AUTH_MODE: "none",
            SELFHOST_USER_ID: "local",
            SELFHOST_ORG_ID: "local",
            PUBLIC_ORIGIN: "https://edge.example.test",
            DEVICE_AUTH_SECRET: "test-device-secret-0123456789abcdef"
          },
          stdio: ["ignore", "pipe", "pipe"]
        }
      );
      leanProc.stdout.on("data", (d) => leanLogs.push(d.toString()));
      leanProc.stderr.on("data", (d) => leanLogs.push(d.toString()));

      try {
        const health = await waitForHealth(leanUrl, leanProc, leanLogs, 30_000);
        assert.equal(health.ok, true);
        assert.equal(health.auth, "none");
        assert.equal(health.userId, "local");
        assert.equal(health.orgId, "local");
        assert.equal(health.publicOrigin, "https://edge.example.test");
        assert.equal(typeof health.edgePin, "string");
        assert.equal(health.edgePin.length, 16);

        // Bundled Text module (`install.sh`) serves cleanly.
        const installRes = await fetch(`${leanUrl}/install.sh`);
        assert.equal(installRes.status, 200);
        assert.match(installRes.headers.get("content-type") ?? "", /application\/x-sh/);
        const installBody = await installRes.text();
        assert.ok(installBody.startsWith("#!/"), "install.sh should start with shebang");

        // R2 object written by `wrangler r2 object put` is served identically.
        const releaseRes = await fetch(`${leanUrl}/releases/test-manifest.json`);
        assert.equal(releaseRes.status, 200);
        assert.equal(await releaseRes.text(), releasePayload);

        // R2 blob written by `wrangler dev` is served identically.
        const blobRes = await fetch(`${leanUrl}/blob/compat-chat-1/part-1`);
        assert.equal(blobRes.status, 200);
        assert.equal(await blobRes.text(), blobPayload);

        // Durable Object state written by `wrangler dev` is read back identically.
        const sidecarRes = await fetch(`${leanUrl}/device/compat-dev-1/sidecar/repos`);
        assert.equal(sidecarRes.status, 200);
        assert.deepEqual(await sidecarRes.json(), sidecarPayload);

        // WebSocket upgrades to the claimed DeviceRoom work under the lean runner.
        const leanWs = new WebSocket(`ws://127.0.0.1:${leanPort}/device/compat-dev-1/ws?role=host`);
        await new Promise((resolve, reject) => {
          leanWs.onopen = resolve;
          leanWs.onerror = reject;
        });
        leanWs.close();
        await new Promise((resolve) => {
          if (leanWs.readyState === WebSocket.CLOSED) resolve();
          else leanWs.onclose = resolve;
        });

        const tailRes = await fetch(`${leanUrl}/chat2/compat-chat-1/tail`);
        assert.equal(tailRes.status, 200);
        assert.deepEqual(await tailRes.json(), chatTailPayload);

        // Writing new state into existing DOs and R2 buckets reuses the EXACT same SQLite files
        // (proving bit-for-bit identical uniqueKeys and R2 bucket hashes).
        const sidecarUpdate = await fetch(`${leanUrl}/device/compat-dev-1/sidecar/repos`, {
          method: "POST",
          headers: { "content-type": "application/json" },
          body: JSON.stringify({ repos: [{ path: "/srv/updated", name: "updated" }] })
        });
        assert.equal(sidecarUpdate.status, 200);

        const blobUpdate = await fetch(`${leanUrl}/blob/compat-chat-1/part-2`, {
          method: "PUT",
          headers: { "content-type": "text/plain; charset=utf-8" },
          body: "written-by-lean-runner"
        });
        assert.equal(blobUpdate.status, 200);

        // Touch SessionRoom via /diff so we also verify a fresh DO created by serve-selfhost.mjs
        // lands under `zeron-edge-selfhost-SessionRoom`.
        const diffPost = await fetch(`${leanUrl}/diff/compat-session-1`, {
          method: "POST",
          headers: { "content-type": "application/json" },
          body: JSON.stringify({
            chatId: "compat-session-1",
            deviceId: "d1",
            checkoutPath: "/tmp/x",
            patch: "diff --git a b",
            files: [],
            additions: 1,
            deletions: 0,
            truncated: false,
            publishedAt: Date.now()
          })
        });
        assert.equal(diffPost.status, 200);

        // Verify process tree: exactly 1 workerd, 0 esbuild, 0 wrangler.
        const descendants = getDescendants(leanProc.pid);
        const workerdProcs = descendants.filter(
          (p) => p.comm.includes("workerd") || p.args.includes("workerd")
        );
        const esbuildProcs = descendants.filter(
          (p) => p.comm.includes("esbuild") || p.args.includes("esbuild")
        );
        const wranglerProcs = descendants.filter(
          (p) => p.comm.includes("wrangler") || p.args.includes("wrangler")
        );

        assert.equal(
          workerdProcs.length,
          1,
          `expected exactly 1 workerd child process, got ${workerdProcs.length}: ${JSON.stringify(descendants)}`
        );
        assert.equal(
          esbuildProcs.length,
          0,
          `expected 0 esbuild processes, got ${esbuildProcs.length}: ${JSON.stringify(esbuildProcs)}`
        );
        assert.equal(
          wranglerProcs.length,
          0,
          `expected 0 wrangler processes, got ${wranglerProcs.length}: ${JSON.stringify(wranglerProcs)}`
        );
        assert.equal(
          workerdProcs[0].args.includes("--inspector-addr"),
          false,
          `workerd must not run with --inspector-addr: ${workerdProcs[0].args}`
        );

        // Verify clean SIGTERM shutdown (exit code 0, no leftover workerd).
        const exitRes = await stopChild(leanProc);
        assert.equal(exitRes.code, 0, `expected exit code 0 on SIGTERM, got ${JSON.stringify(exitRes)}`);
        const remaining = getDescendants(leanProc.pid);
        assert.equal(remaining.length, 0, `unexpected leftover children: ${JSON.stringify(remaining)}`);
      } finally {
        await stopChild(leanProc);
      }

      // Verify exact storage layout after lean runner writes:
      // - Same DO sqlite filenames (zero new/mismatched hashes for existing rooms)
      // - Same R2 sqlite bucket hash filenames (zero duplicate bucket hashes)
      // - New SessionRoom created under exact `zeron-edge-selfhost-SessionRoom` directory
      // - R2 blobs directories under exact bucket names
      assert.deepEqual(
        listObjectSqliteFiles(path.join(doRoot, "zeron-edge-selfhost-DeviceRoom")),
        wranglerDeviceSqlite
      );
      assert.deepEqual(
        listObjectSqliteFiles(path.join(doRoot, "zeron-edge-selfhost-ChatRoom")),
        wranglerChatSqlite
      );
      assert.deepEqual(
        listObjectSqliteFiles(path.join(doRoot, "zeron-edge-selfhost-RegistryRoom")),
        wranglerRegSqlite
      );
      assert.equal(
        listObjectSqliteFiles(path.join(doRoot, "zeron-edge-selfhost-SessionRoom")).length,
        1
      );
      assert.deepEqual(listObjectSqliteFiles(r2MetaDir), wranglerR2Sqlite);
      assert.equal(existsSync(path.join(r2Root, "zeron-selfhost-blobs", "blobs")), true);
      assert.equal(existsSync(path.join(r2Root, "zeron-selfhost-releases", "blobs")), true);
    }
  );
});
