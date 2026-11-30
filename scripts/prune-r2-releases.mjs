#!/usr/bin/env node
// Plan and prune old release tarballs and orphaned R2 blobs from Miniflare's
// local persisted R2 store (`--persist-to /data`).
//
// Zero external dependencies; uses Node 22+'s built-in `node:sqlite`.
// Can be run directly (`node scripts/prune-r2-releases.mjs ...`) or piped into
// a running edge container (`docker exec -i -w /app zeron-edge node --no-warnings --input-type=module - --apply ... < scripts/prune-r2-releases.mjs`).

import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import { fileURLToPath, pathToFileURL } from 'node:url';

export const RELEASE_TARBALL_RE = /^zeron-(.+)-(macos|linux)-.*\.tar\.gz$/;

const DEFAULT_DATA_DIR = '/data';
const DEFAULT_BUCKET = 'zeron-selfhost-releases';
const DEFAULT_KEEP = 3;
const DEFAULT_CONFIG = 'wrangler.selfhost.jsonc';
const DEFAULT_MIN_BLOB_AGE_SEC = 60;

export function parseTarballVersion(key) {
  const match = RELEASE_TARBALL_RE.exec(key);
  return match ? match[1] : null;
}

/**
 * Natural numeric-aware version comparison (ascending: returns <0, 0, >0).
 * Uses BigInt for digit runs so UTC timestamp suffixes compare accurately.
 */
export function compareVersions(a, b) {
  if (a === b) return 0;
  const partsA = String(a).split(/(\d+)/);
  const partsB = String(b).split(/(\d+)/);
  const len = Math.max(partsA.length, partsB.length);
  for (let i = 0; i < len; i++) {
    const pa = partsA[i];
    const pb = partsB[i];
    if (pa === undefined) return -1;
    if (pb === undefined) return 1;
    if (pa === pb) continue;
    const isNumA = /^\d+$/.test(pa);
    const isNumB = /^\d+$/.test(pb);
    if (isNumA && isNumB) {
      const na = BigInt(pa);
      const nb = BigInt(pb);
      if (na !== nb) return na < nb ? -1 : 1;
      if (pa.length !== pb.length) return pa.length < pb.length ? -1 : 1;
      continue;
    }
    return pa < pb ? -1 : 1;
  }
  return 0;
}

export function formatBytes(bytes) {
  const value = Number(bytes) || 0;
  if (value < 1024) return `${value} B`;
  const units = ['KiB', 'MiB', 'GiB', 'TiB'];
  let n = value / 1024;
  let unit = units[0];
  for (let i = 1; i < units.length && n >= 1024; i++) {
    n /= 1024;
    unit = units[i];
  }
  return `${n.toFixed(n >= 100 ? 0 : n >= 10 ? 1 : 2)} ${unit}`;
}

function openReadOnlyDb(dbPath) {
  const db = new DatabaseSync(dbPath, { readOnly: true });
  db.exec('PRAGMA busy_timeout = 5000;');
  return db;
}

function hasTable(db, tableName) {
  const row = db
    .prepare("SELECT 1 AS found FROM sqlite_master WHERE type = 'table' AND name = ?")
    .get(tableName);
  return Boolean(row);
}

/**
 * Dynamically locate the Miniflare R2 bucket SQLite database whose `_mf_objects`
 * table contains both `manifest.json` and `latest.txt`. Returns `null` if the
 * directory does not exist or no matching DB is found.
 */
export function findReleasesDb(dataDir = DEFAULT_DATA_DIR) {
  const r2MetaDir = path.join(dataDir, 'v3', 'r2', 'miniflare-R2BucketObject');
  let entries;
  try {
    entries = fs.readdirSync(r2MetaDir, { withFileTypes: true });
  } catch (err) {
    if (err && (err.code === 'ENOENT' || err.code === 'ENOTDIR')) {
      return null;
    }
    throw err;
  }

  const sqliteFiles = entries
    .filter((entry) => entry.isFile() && entry.name.endsWith('.sqlite'))
    .map((entry) => entry.name)
    .sort();

  for (const name of sqliteFiles) {
    const candidate = path.join(r2MetaDir, name);
    let db;
    try {
      db = openReadOnlyDb(candidate);
      if (!hasTable(db, '_mf_objects')) {
        continue;
      }
      const rows = db
        .prepare("SELECT key FROM _mf_objects WHERE key IN ('manifest.json', 'latest.txt')")
        .all();
      const keys = new Set(rows.map((row) => row.key));
      if (keys.has('manifest.json') && keys.has('latest.txt')) {
        return candidate;
      }
    } catch {
      // Ignore unreadable or non-SQLite files while scanning candidates.
    } finally {
      if (db) {
        try {
          db.close();
        } catch {
          // ignore close errors
        }
      }
    }
  }

  return null;
}

function readManifestProtection(blobsDir, manifestRow) {
  const result = { manifestVersion: null, manifestFiles: [] };
  const blobId = manifestRow?.blob_id;
  if (!blobId || typeof blobId !== 'string' || path.basename(blobId) !== blobId) {
    return result;
  }
  const blobPath = path.join(blobsDir, blobId);
  try {
    const raw = fs.readFileSync(blobPath, 'utf8');
    const parsed = JSON.parse(raw);
    if (parsed && typeof parsed === 'object') {
      if (typeof parsed.version === 'string' && parsed.version.trim().length > 0) {
        result.manifestVersion = parsed.version.trim();
      }
      if (Array.isArray(parsed.files)) {
        result.manifestFiles = parsed.files.filter((f) => typeof f === 'string' && f.length > 0);
      } else if (parsed.files && typeof parsed.files === 'object') {
        result.manifestFiles = Object.keys(parsed.files).filter((f) => f.length > 0);
      }
    }
  } catch (err) {
    process.stderr.write(`prune-r2-releases: warning: could not read manifest.json blob (${blobPath}): ${err.message}\n`);
  }
  return result;
}

/**
 * Compute which release tarball keys should be deleted while retaining:
 * - `manifest.json`, `latest.txt`, and all non-tarball keys;
 * - the version referenced by `manifest.json` and any `keepVersions`;
 * - every file explicitly listed in `manifest.json`'s `files`;
 * - the newest `keep` versions sorted by max `uploaded` desc, tie-breaking by version desc.
 */
export function planPrune({
  dataDir = DEFAULT_DATA_DIR,
  bucket = DEFAULT_BUCKET,
  keep = DEFAULT_KEEP,
  keepVersions = [],
  dbPath = null,
} = {}) {
  if (!Number.isInteger(keep) || keep < 0) {
    throw new Error(`keep must be a non-negative integer (got ${keep})`);
  }
  if (keep === 0) {
    return {
      skipped: true,
      reason: 'pruning disabled (keep=0)',
      dbPath: null,
      manifestVersion: null,
      protectedVersions: [...keepVersions].filter(Boolean),
      protectedKeys: [],
      keptVersions: [],
      deleteKeys: [],
      deleteBytes: 0,
    };
  }

  const resolvedDbPath = dbPath ?? findReleasesDb(dataDir);
  if (!resolvedDbPath) {
    return {
      skipped: true,
      reason: 'releases sqlite db not found',
      dbPath: null,
      manifestVersion: null,
      protectedVersions: [...keepVersions].filter(Boolean),
      protectedKeys: [],
      keptVersions: [],
      deleteKeys: [],
      deleteBytes: 0,
    };
  }

  const blobsDir = path.join(dataDir, 'v3', 'r2', bucket, 'blobs');
  const db = openReadOnlyDb(resolvedDbPath);
  let rows;
  try {
    if (!hasTable(db, '_mf_objects')) {
      return {
        skipped: true,
        reason: '_mf_objects table not found',
        dbPath: resolvedDbPath,
        manifestVersion: null,
        protectedVersions: [...keepVersions].filter(Boolean),
        protectedKeys: [],
        keptVersions: [],
        deleteKeys: [],
        deleteBytes: 0,
      };
    }
    rows = db.prepare('SELECT key, blob_id, size, uploaded FROM _mf_objects').all();
  } finally {
    db.close();
  }

  const manifestRow = rows.find((row) => row.key === 'manifest.json');
  const { manifestVersion, manifestFiles } = readManifestProtection(blobsDir, manifestRow);

  const protectedVersions = new Set();
  if (manifestVersion) protectedVersions.add(manifestVersion);
  for (const v of keepVersions) {
    if (typeof v === 'string' && v.trim().length > 0) {
      protectedVersions.add(v.trim());
    }
  }
  const protectedKeys = new Set(manifestFiles);

  const byVersion = new Map();
  for (const row of rows) {
    const version = parseTarballVersion(row.key);
    if (!version) continue;
    const uploaded = Number(row.uploaded ?? 0) || 0;
    const size = Number(row.size ?? 0) || 0;
    let group = byVersion.get(version);
    if (!group) {
      group = { version, maxUploaded: uploaded, rows: [] };
      byVersion.set(version, group);
    } else if (uploaded > group.maxUploaded) {
      group.maxUploaded = uploaded;
    }
    group.rows.push({
      key: row.key,
      version,
      blobId: row.blob_id ?? null,
      size,
      uploaded,
    });
  }

  const sortedVersions = [...byVersion.values()].sort((a, b) => {
    if (b.maxUploaded !== a.maxUploaded) {
      return b.maxUploaded - a.maxUploaded;
    }
    return compareVersions(b.version, a.version);
  });

  const keptVersions = new Set(sortedVersions.slice(0, keep).map((g) => g.version));
  for (const v of protectedVersions) {
    keptVersions.add(v);
  }

  const deleteKeys = [];
  for (const group of sortedVersions) {
    if (keptVersions.has(group.version)) continue;
    for (const item of group.rows) {
      if (protectedKeys.has(item.key)) continue;
      deleteKeys.push(item);
    }
  }

  // Sort deletions deterministically: oldest first, then key ascending.
  deleteKeys.sort((a, b) => {
    if (a.uploaded !== b.uploaded) return a.uploaded - b.uploaded;
    return a.key < b.key ? -1 : a.key > b.key ? 1 : 0;
  });

  const deleteBytes = deleteKeys.reduce((sum, item) => sum + item.size, 0);

  return {
    skipped: false,
    reason: null,
    dbPath: resolvedDbPath,
    manifestVersion,
    protectedVersions: [...protectedVersions].sort(compareVersions).reverse(),
    protectedKeys: [...protectedKeys].sort(),
    keptVersions: sortedVersions
      .filter((g) => keptVersions.has(g.version))
      .map((g) => g.version),
    deleteKeys,
    deleteBytes,
  };
}

/**
 * Delete regular files in `<dataDir>/v3/r2/<bucket>/blobs` that are not
 * referenced by `_mf_objects.blob_id` or `_mf_multipart_parts.blob_id` and
 * satisfy the age guard (or appear in `forceDeleteBlobIds`).
 */
export function deleteOrphanBlobs({
  dataDir = DEFAULT_DATA_DIR,
  bucket = DEFAULT_BUCKET,
  dbPath = null,
  minBlobAgeSec = DEFAULT_MIN_BLOB_AGE_SEC,
  nowMs = Date.now(),
  forceDeleteBlobIds = new Set(),
} = {}) {
  if (!Number.isFinite(minBlobAgeSec) || minBlobAgeSec < 0) {
    throw new Error(`minBlobAgeSec must be a non-negative number (got ${minBlobAgeSec})`);
  }

  const resolvedDbPath = dbPath ?? findReleasesDb(dataDir);
  if (!resolvedDbPath) {
    return {
      skipped: true,
      reason: 'releases sqlite db not found',
      dbPath: null,
      deletedBlobs: [],
      deletedCount: 0,
      reclaimedBytes: 0,
      skippedRecentCount: 0,
    };
  }

  const blobsDir = path.join(dataDir, 'v3', 'r2', bucket, 'blobs');
  let entries;
  try {
    entries = fs.readdirSync(blobsDir);
  } catch (err) {
    if (err && (err.code === 'ENOENT' || err.code === 'ENOTDIR')) {
      return {
        skipped: false,
        reason: null,
        dbPath: resolvedDbPath,
        deletedBlobs: [],
        deletedCount: 0,
        reclaimedBytes: 0,
        skippedRecentCount: 0,
      };
    }
    throw err;
  }

  const referenced = new Set();
  const db = openReadOnlyDb(resolvedDbPath);
  try {
    if (hasTable(db, '_mf_objects')) {
      const rows = db
        .prepare("SELECT blob_id FROM _mf_objects WHERE blob_id IS NOT NULL AND blob_id != ''")
        .all();
      for (const row of rows) {
        referenced.add(row.blob_id);
      }
    }
    if (hasTable(db, '_mf_multipart_parts')) {
      const rows = db
        .prepare("SELECT blob_id FROM _mf_multipart_parts WHERE blob_id IS NOT NULL AND blob_id != ''")
        .all();
      for (const row of rows) {
        referenced.add(row.blob_id);
      }
    }
  } finally {
    db.close();
  }

  const minAgeMs = minBlobAgeSec * 1000;
  const forceSet = forceDeleteBlobIds instanceof Set ? forceDeleteBlobIds : new Set(forceDeleteBlobIds);
  const deletedBlobs = [];
  let reclaimedBytes = 0;
  let skippedRecentCount = 0;

  for (const name of entries.sort()) {
    if (referenced.has(name)) continue;
    const fullPath = path.join(blobsDir, name);
    let stat;
    try {
      stat = fs.lstatSync(fullPath);
    } catch (err) {
      if (err && err.code === 'ENOENT') continue;
      throw err;
    }
    if (!stat.isFile()) continue;

    const ageMs = nowMs - stat.mtimeMs;
    if (!forceSet.has(name) && ageMs < minAgeMs) {
      skippedRecentCount++;
      continue;
    }

    try {
      fs.unlinkSync(fullPath);
    } catch (err) {
      if (err && err.code === 'ENOENT') continue;
      throw err;
    }
    deletedBlobs.push(name);
    reclaimedBytes += stat.size;
  }

  return {
    skipped: false,
    reason: null,
    dbPath: resolvedDbPath,
    deletedBlobs,
    deletedCount: deletedBlobs.length,
    reclaimedBytes,
    skippedRecentCount,
  };
}

function defaultWranglerDelete({ bucket, dataDir, wranglerConfig }) {
  return (key) => {
    try {
      execFileSync(
        'npx',
        [
          'wrangler',
          'r2',
          'object',
          'delete',
          `${bucket}/${key}`,
          '--local',
          '--persist-to',
          dataDir,
          '--config',
          wranglerConfig,
        ],
        {
          encoding: 'utf8',
          stdio: ['ignore', 'pipe', 'pipe'],
          env: { ...process.env, WRANGLER_SEND_METRICS: 'false' },
        },
      );
    } catch (err) {
      const detail = [err.stderr, err.stdout].filter(Boolean).join('\n').trim();
      throw new Error(
        `wrangler r2 object delete failed for ${bucket}/${key}: ${detail || err.message}`,
      );
    }
  };
}

/**
 * End-to-end prune: plan old tarball deletions, delete each key through
 * `wrangler r2 object delete` (or an injected `deleteObject` callback), then
 * sweep unreferenced orphan blobs from disk.
 */
export function pruneReleases({
  dataDir = DEFAULT_DATA_DIR,
  bucket = DEFAULT_BUCKET,
  keep = DEFAULT_KEEP,
  keepVersions = [],
  wranglerConfig = DEFAULT_CONFIG,
  minBlobAgeSec = DEFAULT_MIN_BLOB_AGE_SEC,
  nowMs = Date.now(),
  deleteObject = null,
} = {}) {
  const plan = planPrune({ dataDir, bucket, keep, keepVersions });
  if (plan.skipped) {
    return {
      skipped: true,
      reason: plan.reason,
      dbPath: plan.dbPath,
      keptVersions: [],
      deletedObjects: [],
      deletedObjectCount: 0,
      deletedOrphanBlobs: [],
      deletedOrphanBlobCount: 0,
      skippedRecentBlobCount: 0,
      reclaimedBytes: 0,
    };
  }

  const blobsDir = path.join(dataDir, 'v3', 'r2', bucket, 'blobs');
  const preDeleteBlobSizes = new Map();
  for (const item of plan.deleteKeys) {
    if (!item.blobId || preDeleteBlobSizes.has(item.blobId)) continue;
    try {
      const stat = fs.lstatSync(path.join(blobsDir, item.blobId));
      if (stat.isFile()) {
        preDeleteBlobSizes.set(item.blobId, stat.size);
      }
    } catch {
      // blob already absent on disk
    }
  }

  const deleter = deleteObject ?? defaultWranglerDelete({ bucket, dataDir, wranglerConfig });
  const deletedObjects = [];
  for (const item of plan.deleteKeys) {
    deleter(item.key, item);
    deletedObjects.push(item.key);
  }

  // Count bytes already removed by `wrangler r2 object delete` so we never
  // double-count blobs that remain on disk and are unlinked in the sweep below.
  let wranglerReclaimedBytes = 0;
  for (const [blobId, size] of preDeleteBlobSizes) {
    if (!fs.existsSync(path.join(blobsDir, blobId))) {
      wranglerReclaimedBytes += size;
    }
  }

  const forceDeleteBlobIds = new Set(
    plan.deleteKeys.map((item) => item.blobId).filter(Boolean),
  );
  const orphanResult = deleteOrphanBlobs({
    dataDir,
    bucket,
    dbPath: plan.dbPath,
    minBlobAgeSec,
    nowMs,
    forceDeleteBlobIds,
  });

  return {
    skipped: false,
    reason: null,
    dbPath: plan.dbPath,
    manifestVersion: plan.manifestVersion,
    keptVersions: plan.keptVersions,
    deletedObjects,
    deletedObjectCount: deletedObjects.length,
    deletedOrphanBlobs: orphanResult.deletedBlobs,
    deletedOrphanBlobCount: orphanResult.deletedCount,
    skippedRecentBlobCount: orphanResult.skippedRecentCount,
    reclaimedBytes: wranglerReclaimedBytes + orphanResult.reclaimedBytes,
  };
}

function parseCliArgs(argv) {
  const opts = {
    mode: null,
    dataDir: DEFAULT_DATA_DIR,
    bucket: DEFAULT_BUCKET,
    keep: DEFAULT_KEEP,
    keepVersions: [],
    wranglerConfig: DEFAULT_CONFIG,
    minBlobAgeSec: DEFAULT_MIN_BLOB_AGE_SEC,
    json: false,
    help: false,
  };

  const setMode = (next) => {
    if (opts.mode !== null && opts.mode !== next) {
      throw new Error(`conflicting mode flags: --${opts.mode} and --${next}`);
    }
    opts.mode = next;
  };

  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    switch (arg) {
      case '--plan':
        setMode('plan');
        break;
      case '--delete-blobs':
        setMode('delete-blobs');
        break;
      case '--apply':
        setMode('apply');
        break;
      case '--data-dir':
        opts.dataDir = requireValue(argv, ++i, arg);
        break;
      case '--bucket':
        opts.bucket = requireValue(argv, ++i, arg);
        break;
      case '--keep': {
        const raw = requireValue(argv, ++i, arg);
        if (!/^\d+$/.test(raw)) {
          throw new Error(`--keep must be a non-negative integer (got '${raw}')`);
        }
        opts.keep = Number(raw);
        break;
      }
      case '--keep-version':
        opts.keepVersions.push(requireValue(argv, ++i, arg));
        break;
      case '--config':
        opts.wranglerConfig = requireValue(argv, ++i, arg);
        break;
      case '--min-blob-age-sec': {
        const raw = requireValue(argv, ++i, arg);
        const parsed = Number(raw);
        if (!Number.isFinite(parsed) || parsed < 0) {
          throw new Error(`--min-blob-age-sec must be a non-negative number (got '${raw}')`);
        }
        opts.minBlobAgeSec = parsed;
        break;
      }
      case '--json':
        opts.json = true;
        break;
      case '-h':
      case '--help':
        opts.help = true;
        break;
      default:
        throw new Error(`unknown option: ${arg}`);
    }
  }

  return opts;
}

function requireValue(argv, idx, flag) {
  if (idx >= argv.length) {
    throw new Error(`${flag} requires a value`);
  }
  return argv[idx];
}

function printUsage() {
  process.stdout.write(`Usage: node scripts/prune-r2-releases.mjs <mode> [options]

Modes:
  --plan                  Print JSON prune plan (read-only)
  --delete-blobs          Delete unreferenced orphan blobs and print JSON summary
  --apply                 Delete old release objects via wrangler, then sweep orphan blobs

Options:
  --data-dir <path>       Miniflare --persist-to directory (default: ${DEFAULT_DATA_DIR})
  --bucket <name>         R2 bucket name (default: ${DEFAULT_BUCKET})
  --keep <n>              Release versions to retain; 0 disables pruning (default: ${DEFAULT_KEEP})
  --keep-version <ver>    Extra version to retain (may be repeated)
  --config <path>         Wrangler config path (default: ${DEFAULT_CONFIG})
  --min-blob-age-sec <n>  Skip unreferenced blobs modified < n seconds ago (default: ${DEFAULT_MIN_BLOB_AGE_SEC})
  --json                  Emit JSON output in --apply mode
  -h, --help              Show this help
`);
}

function main() {
  const opts = parseCliArgs(process.argv.slice(2));
  if (opts.help) {
    printUsage();
    return;
  }
  const mode = opts.mode ?? 'plan';

  if (mode === 'plan') {
    const plan = planPrune({
      dataDir: opts.dataDir,
      bucket: opts.bucket,
      keep: opts.keep,
      keepVersions: opts.keepVersions,
    });
    process.stdout.write(`${JSON.stringify(plan, null, 2)}\n`);
    return;
  }

  if (mode === 'delete-blobs') {
    const res = deleteOrphanBlobs({
      dataDir: opts.dataDir,
      bucket: opts.bucket,
      minBlobAgeSec: opts.minBlobAgeSec,
    });
    process.stdout.write(`${JSON.stringify(res, null, 2)}\n`);
    return;
  }

  if (mode === 'apply') {
    const res = pruneReleases({
      dataDir: opts.dataDir,
      bucket: opts.bucket,
      keep: opts.keep,
      keepVersions: opts.keepVersions,
      wranglerConfig: opts.wranglerConfig,
      minBlobAgeSec: opts.minBlobAgeSec,
    });
    if (opts.json) {
      process.stdout.write(`${JSON.stringify(res, null, 2)}\n`);
      return;
    }
    if (res.skipped) {
      process.stdout.write(`prune: skipped (${res.reason})\n`);
      return;
    }
    const recentNote =
      res.skippedRecentBlobCount > 0
        ? `, skipped ${res.skippedRecentBlobCount} recent blob(s)`
        : '';
    process.stdout.write(
      `prune: deleted ${res.deletedObjectCount} object(s) and ${res.deletedOrphanBlobCount} orphan blob(s), reclaimed ${formatBytes(res.reclaimedBytes)} (kept ${res.keptVersions.length} version(s)${recentNote})\n`,
    );
    return;
  }
}

function isMainModule() {
  if (process.argv[1] === '-' || import.meta.url.endsWith('/[eval1]')) {
    return true;
  }
  if (!process.argv[1]) {
    return false;
  }
  try {
    return fs.realpathSync(process.argv[1]) === fs.realpathSync(fileURLToPath(import.meta.url));
  } catch {
    return pathToFileURL(path.resolve(process.argv[1])).href === import.meta.url;
  }
}

if (isMainModule()) {
  try {
    main();
  } catch (err) {
    process.stderr.write(`prune-r2-releases: ${err.message}\n`);
    process.exit(1);
  }
}
