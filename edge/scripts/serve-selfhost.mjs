#!/usr/bin/env node
/**
 * Lean self-host runtime for Zeron edge: loads the pre-bundled Worker from
 * `edge/dist` (built by `wrangler deploy --dry-run --config wrangler.selfhost.jsonc`)
 * into a single Miniflare / workerd process, without `wrangler dev`, `esbuild`,
 * inspector, local explorer, or the observability trace store.
 *
 * Storage layout under PERSIST_TO (default `/data`) matches
 * `wrangler dev --config wrangler.selfhost.jsonc --local --persist-to /data`
 * bit-for-bit:
 *   - Durable Objects: `<persistTo>/v3/do/<workerName>-<ClassName>/<id>.sqlite`
 *   - R2 buckets:      `<persistTo>/v3/r2/miniflare-R2BucketObject/<sha256>.sqlite`
 *                      `<persistTo>/v3/r2/<bucketName>/blobs/<blobId>`
 */
import { existsSync, readdirSync, readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { Log, LogLevel, Miniflare } from "miniflare";

const EDGE_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

/** Parse JSONC (line comments, block comments, and trailing commas outside strings). */
export function parseJsonc(text) {
  let noComments = "";
  let inString = false;
  for (let i = 0; i < text.length; i++) {
    const ch = text[i];
    if (inString) {
      noComments += ch;
      if (ch === "\\" && i + 1 < text.length) {
        noComments += text[++i];
      } else if (ch === '"') {
        inString = false;
      }
      continue;
    }
    if (ch === '"') {
      inString = true;
      noComments += ch;
    } else if (ch === "/" && text[i + 1] === "/") {
      i += 2;
      while (i < text.length && text[i] !== "\n") i++;
      if (i < text.length) noComments += "\n";
    } else if (ch === "/" && text[i + 1] === "*") {
      i += 2;
      while (i < text.length && !(text[i] === "*" && text[i + 1] === "/")) i++;
      i++;
    } else {
      noComments += ch;
    }
  }

  let cleaned = "";
  inString = false;
  for (let i = 0; i < noComments.length; i++) {
    const ch = noComments[i];
    if (inString) {
      cleaned += ch;
      if (ch === "\\" && i + 1 < noComments.length) {
        cleaned += noComments[++i];
      } else if (ch === '"') {
        inString = false;
      }
      continue;
    }
    if (ch === '"') {
      inString = true;
      cleaned += ch;
      continue;
    }
    if (ch === ",") {
      let j = i + 1;
      while (j < noComments.length && /\s/.test(noComments[j])) j++;
      if (noComments[j] === "}" || noComments[j] === "]") {
        continue;
      }
    }
    cleaned += ch;
  }

  return JSON.parse(cleaned);
}

/** Glob matcher for POSIX relative paths (`**`, `*`, `?`). */
function matchesGlob(relPosixPath, pattern) {
  if (typeof path.posix.matchesGlob === "function") {
    return path.posix.matchesGlob(relPosixPath, pattern);
  }
  const escaped = pattern
    .replace(/[.+^${}()|[\]\\]/g, "\\$&")
    .replace(/\*\*\//g, "(?:.*/)?")
    .replace(/\*\*/g, ".*")
    .replace(/\*/g, "[^/]*")
    .replace(/\?/g, "[^/]");
  return new RegExp(`^${escaped}$`).test(relPosixPath);
}

/**
 * Derive per-class SQLite enablement from Wrangler `migrations`, matching
 * Wrangler's own migration replay semantics.
 */
export function resolveDurableObjectSqliteMap(migrations = []) {
  const map = new Map();
  for (const migration of migrations) {
    for (const cls of migration.new_classes ?? []) {
      map.set(cls, false);
    }
    for (const cls of migration.new_sqlite_classes ?? []) {
      map.set(cls, true);
    }
    for (const { from, to } of migration.renamed_classes ?? []) {
      if (map.has(from)) {
        map.set(to, map.get(from));
        map.delete(from);
      }
    }
    for (const cls of migration.deleted_classes ?? []) {
      map.delete(cls);
    }
  }
  return map;
}

const FALLBACK_MODULE_RULES = [
  { type: "ESModule", globs: ["**/*.mjs", "**/*.js"] },
  { type: "CommonJS", globs: ["**/*.cjs"] },
  { type: "CompiledWasm", globs: ["**/*.wasm"] },
  { type: "Text", globs: ["**/*.txt", "**/*.html", "**/*.sh"] },
  { type: "Data", globs: ["**/*.bin"] }
];

function classifyModuleType(relPosixPath, configRules = []) {
  const seenTypes = new Set();
  const effectiveRules = [];
  for (const rule of [...configRules, ...FALLBACK_MODULE_RULES]) {
    if (!rule?.type || !Array.isArray(rule.globs)) continue;
    if (seenTypes.has(rule.type)) continue;
    effectiveRules.push(rule);
    if (!rule.fallthrough) seenTypes.add(rule.type);
  }
  for (const rule of effectiveRules) {
    if (rule.globs.some((glob) => matchesGlob(relPosixPath, glob))) {
      return rule.type;
    }
  }
  return "Data";
}

function walkFiles(dir) {
  const results = [];
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) {
      results.push(...walkFiles(full));
    } else if (entry.isFile()) {
      results.push(full);
    }
  }
  return results;
}

/**
 * Collect the pre-bundled Worker entrypoint and every auxiliary module emitted
 * by `wrangler deploy --dry-run --outdir <distDir>` (e.g. text `.sh`, `.wasm`).
 * Passing explicit `modules` avoids Miniflare AST-parsing the 6+ MiB bundle
 * on startup and guarantees dynamic imports never trip ModuleLocator.
 */
export function collectBundleModules(distDir, config) {
  if (!existsSync(distDir)) {
    throw new Error(`Pre-bundled dist directory not found: ${distDir}`);
  }
  const mainBase = path.basename(config.main ?? "src/index.ts");
  const entryName = mainBase.replace(/\.[cm]?[jt]sx?$/, ".js");
  const entryPath = path.join(distDir, entryName);
  if (!existsSync(entryPath)) {
    throw new Error(`Bundled entrypoint not found: ${entryPath}`);
  }

  const modules = [{ type: "ESModule", path: entryPath }];
  const allFiles = walkFiles(distDir).sort();
  for (const filePath of allFiles) {
    if (filePath === entryPath) continue;
    const rel = path.relative(distDir, filePath).split(path.sep).join("/");
    if (rel === "README.md" || rel.endsWith(".map")) continue;
    const type = classifyModuleType(rel, config.rules ?? []);
    modules.push({ type, path: filePath });
  }
  return modules;
}

/**
 * Build Worker `env` bindings matching `wrangler.selfhost.jsonc` `vars` and
 * `edge/docker-entrypoint.sh` runtime env overrides.
 */
export function buildBindings(configVars = {}, env = process.env) {
  const bindings = { ...configVars };

  for (const key of Object.keys(configVars)) {
    if (key === "AUTH_MODE" || key === "SELFHOST_USER_ID" || key === "SELFHOST_ORG_ID") {
      continue;
    }
    if (env[key] !== undefined) {
      bindings[key] = env[key];
    }
  }

  bindings.AUTH_MODE = env.AUTH_MODE || configVars.AUTH_MODE || "none";
  bindings.SELFHOST_USER_ID = env.SELFHOST_USER_ID || configVars.SELFHOST_USER_ID || "local";
  bindings.SELFHOST_ORG_ID = env.SELFHOST_ORG_ID || configVars.SELFHOST_ORG_ID || "local";
  bindings.PUBLIC_ORIGIN = env.PUBLIC_ORIGIN ?? configVars.PUBLIC_ORIGIN ?? "";

  // Device keys (src/device-keys.ts): passed only when non-empty, so an unset
  // or empty secret stays `undefined` rather than `""`.
  if (env.DEVICE_AUTH_SECRET) {
    bindings.DEVICE_AUTH_SECRET = env.DEVICE_AUTH_SECRET;
  } else {
    delete bindings.DEVICE_AUTH_SECRET;
  }
  if (env.BOOTSTRAP_TOKEN) {
    bindings.BOOTSTRAP_TOKEN = env.BOOTSTRAP_TOKEN;
  } else {
    delete bindings.BOOTSTRAP_TOKEN;
  }

  return bindings;
}

export function buildMiniflareOptions({
  configPath = process.env.CONFIG_PATH || path.join(EDGE_ROOT, "wrangler.selfhost.jsonc"),
  distDir = process.env.DIST_DIR || path.join(EDGE_ROOT, "dist"),
  persistTo = process.env.PERSIST_TO || "/data",
  host = process.env.HOST || "0.0.0.0",
  port = Number(process.env.PORT || 8787),
  env = process.env
} = {}) {
  const resolvedConfigPath = path.resolve(configPath);
  const resolvedDistDir = path.resolve(distDir);
  const resolvedPersistTo = path.resolve(persistTo);

  const config = parseJsonc(readFileSync(resolvedConfigPath, "utf8"));
  if (!config.name) {
    throw new Error(`Missing "name" in ${resolvedConfigPath}`);
  }

  const sqliteMap = resolveDurableObjectSqliteMap(config.migrations ?? []);
  const durableObjects = {};
  for (const binding of config.durable_objects?.bindings ?? []) {
    const useSQLite = sqliteMap.get(binding.class_name) ?? false;
    durableObjects[binding.name] = {
      className: binding.class_name,
      ...(binding.script_name ? { scriptName: binding.script_name } : {}),
      useSQLite
    };
  }

  const r2Buckets = {};
  for (const bucket of config.r2_buckets ?? []) {
    r2Buckets[bucket.binding] = bucket.bucket_name;
  }

  const modules = collectBundleModules(resolvedDistDir, config);
  const bindings = buildBindings(config.vars ?? {}, env);

  return {
    config,
    persistTo: resolvedPersistTo,
    options: {
      host,
      port,
      // Matches Wrangler's `getDefaultPersistRoot(persistTo)` (`<persistTo>/v3`):
      //   DO storage -> `<persistTo>/v3/do/<workerName>-<ClassName>/`
      //   R2 storage -> `<persistTo>/v3/r2/miniflare-R2BucketObject/` + `<bucketName>/blobs/`
      resourcePersistencePath: path.join(resolvedPersistTo, "v3"),
      // No inspector, no local explorer, no observability trace store, no telemetry.
      inspectorPort: undefined,
      unsafeLocalExplorer: false,
      unsafeObservability: false,
      telemetry: { enabled: false },
      logRequests: false,
      log: new Log(LogLevel.INFO),
      workers: [
        {
          name: config.name,
          compatibilityDate: config.compatibility_date,
          compatibilityFlags: config.compatibility_flags,
          modulesRoot: resolvedDistDir,
          modules,
          bindings,
          durableObjects,
          r2Buckets
        }
      ]
    }
  };
}

function parseCliArgs(argv) {
  const out = {};
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if ((arg === "--host" || arg === "--ip") && argv[i + 1]) {
      out.host = argv[++i];
    } else if (arg === "--port" && argv[i + 1]) {
      out.port = Number(argv[++i]);
    } else if (arg === "--persist-to" && argv[i + 1]) {
      out.persistTo = argv[++i];
    } else if ((arg === "--outdir" || arg === "--dist") && argv[i + 1]) {
      out.distDir = argv[++i];
    } else if (arg === "--config" && argv[i + 1]) {
      out.configPath = argv[++i];
    } else if (arg === "--help" || arg === "-h") {
      console.log(
        "Usage: node scripts/serve-selfhost.mjs [--host 0.0.0.0] [--port 8787] [--persist-to /data] [--outdir ./dist] [--config ./wrangler.selfhost.jsonc]"
      );
      process.exit(0);
    } else {
      throw new Error(`Unknown argument: ${arg}`);
    }
  }
  return out;
}

export async function startSelfhostServer(cliOpts = {}) {
  const { config, persistTo, options } = buildMiniflareOptions(cliOpts);
  const mf = new Miniflare(options);
  const url = await mf.ready;
  return { mf, url, config, persistTo };
}

async function main() {
  const cliOpts = parseCliArgs(process.argv.slice(2));
  const { mf, url, config, persistTo } = await startSelfhostServer(cliOpts);
  console.log(`[selfhost] listening on ${url.href} (worker=${config.name}, persist=${persistTo})`);

  let shuttingDown = false;
  const shutdown = async (signal) => {
    if (shuttingDown) return;
    shuttingDown = true;
    console.log(`[selfhost] received ${signal}, shutting down`);
    try {
      await mf.dispose();
    } catch (err) {
      console.error("[selfhost] error during shutdown:", err);
      process.exitCode = 1;
    } finally {
      process.exit();
    }
  };

  // Miniflare registers synchronous `exitHook` listeners on SIGTERM/SIGINT that
  // fire `void runtime.dispose()` and immediately `process.exit(128 + sig)`
  // without awaiting `workerd` exit. Replace them so Docker stop awaits full
  // `mf.dispose()` (clean SQLite flush + workerd shutdown) before PID 1 exits.
  process.removeAllListeners("SIGTERM");
  process.removeAllListeners("SIGINT");
  process.on("SIGTERM", () => void shutdown("SIGTERM"));
  process.on("SIGINT", () => void shutdown("SIGINT"));
}

const isDirectRun =
  process.argv[1] !== undefined && import.meta.url === pathToFileURL(path.resolve(process.argv[1])).href;

if (isDirectRun) {
  main().catch((err) => {
    console.error("[selfhost] fatal:", err);
    process.exit(1);
  });
}
