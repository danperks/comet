import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { DatabaseSync } from 'node:sqlite';
import { describe, it } from 'node:test';
import { fileURLToPath } from 'node:url';

import {
  compareVersions,
  deleteOrphanBlobs,
  findReleasesDb,
  formatBytes,
  planPrune,
  pruneReleases,
} from './prune-r2-releases.mjs';

const SCRIPTS_DIR = path.dirname(fileURLToPath(import.meta.url));
const PRUNE_SCRIPT = path.join(SCRIPTS_DIR, 'prune-r2-releases.mjs');
const PUBLISH_SCRIPT = path.join(SCRIPTS_DIR, 'publish-fleet.sh');

const BUCKET = 'zeron-selfhost-releases';

function createFixture(t, { dbFilename = '9a8b7c6d5e4f.sqlite', withMultipartTable = true } = {}) {
  const dataDir = fs.mkdtempSync(path.join(os.tmpdir(), 'prune-r2-test-'));
  t.after(() => fs.rmSync(dataDir, { recursive: true, force: true }));

  const metaDir = path.join(dataDir, 'v3', 'r2', 'miniflare-R2BucketObject');
  const blobsDir = path.join(dataDir, 'v3', 'r2', BUCKET, 'blobs');
  fs.mkdirSync(metaDir, { recursive: true });
  fs.mkdirSync(blobsDir, { recursive: true });

  const dbPath = path.join(metaDir, dbFilename);
  const db = new DatabaseSync(dbPath);
  db.exec(`
    PRAGMA journal_mode = WAL;
    CREATE TABLE _mf_objects (
      key TEXT PRIMARY KEY,
      blob_id TEXT,
      version TEXT,
      size INTEGER,
      etag TEXT,
      uploaded INTEGER,
      checksums TEXT,
      http_metadata TEXT,
      custom_metadata TEXT
    );
  `);
  if (withMultipartTable) {
    db.exec(`
      CREATE TABLE _mf_multipart_parts (
        upload_id TEXT,
        part_number INTEGER,
        blob_id TEXT,
        size INTEGER,
        etag TEXT
      );
    `);
  }

  function writeBlob(blobId, content, { mtimeMs } = {}) {
    const filePath = path.join(blobsDir, blobId);
    fs.writeFileSync(filePath, content);
    if (mtimeMs !== undefined) {
      const sec = mtimeMs / 1000;
      fs.utimesSync(filePath, sec, sec);
    }
    return Buffer.byteLength(content);
  }

  function putObject(key, blobId, content, uploaded, { mtimeMs } = {}) {
    const size = writeBlob(blobId, content, { mtimeMs });
    db.prepare(
      'INSERT OR REPLACE INTO _mf_objects (key, blob_id, version, size, etag, uploaded) VALUES (?, ?, ?, ?, ?, ?)',
    ).run(key, blobId, 'v1', size, `etag-${blobId}`, uploaded);
    return size;
  }

  function addRelease(ver, uploaded, { macSize = 100, linuxSize = 80, mtimeMs } = {}) {
    const macKey = `zeron-${ver}-macos-arm64-app.tar.gz`;
    const linuxKey = `zeron-${ver}-linux-x86_64.tar.gz`;
    const macBlob = `blob-mac-${ver}`;
    const linuxBlob = `blob-linux-${ver}`;
    putObject(macKey, macBlob, Buffer.alloc(macSize, 0x61), uploaded, { mtimeMs });
    putObject(linuxKey, linuxBlob, Buffer.alloc(linuxSize, 0x62), uploaded + 1, { mtimeMs });
    return { macKey, linuxKey, macBlob, linuxBlob };
  }

  function setManifest(version, filesObj, uploaded = 9_999_000, { blobId = 'blob-manifest' } = {}) {
    const body = JSON.stringify({ version, files: filesObj });
    putObject('manifest.json', blobId, body, uploaded);
    putObject('latest.txt', 'blob-latest', `${version}\n`, uploaded);
  }

  function close() {
    db.close();
  }

  return {
    dataDir,
    metaDir,
    blobsDir,
    dbPath,
    db,
    writeBlob,
    putObject,
    addRelease,
    setManifest,
    close,
  };
}

describe('findReleasesDb', () => {
  it('locates the releases sqlite DB dynamically among multiple buckets and noise files', (t) => {
    const fx = createFixture(t, { dbFilename: 'feedface1234.sqlite' });

    // Unrelated bucket DB (e.g. zeron-selfhost-blobs)
    const otherDbPath = path.join(fx.metaDir, '0000aaaa1111.sqlite');
    const otherDb = new DatabaseSync(otherDbPath);
    otherDb.exec('CREATE TABLE _mf_objects (key TEXT PRIMARY KEY, blob_id TEXT, size INTEGER, uploaded INTEGER);');
    otherDb.prepare('INSERT INTO _mf_objects VALUES (?, ?, ?, ?)').run('attachment/123', 'b1', 10, 100);
    otherDb.close();

    // Empty / non-sqlite file that sorts before the real DB
    fs.writeFileSync(path.join(fx.metaDir, '000000000000.sqlite'), 'not a sqlite db');

    // Empty sqlite DB with no tables
    const emptyDbPath = path.join(fx.metaDir, '111111111111.sqlite');
    const emptyDb = new DatabaseSync(emptyDbPath);
    emptyDb.close();

    fx.setManifest('0.2.126.202611302000', {});
    fx.close();

    assert.equal(findReleasesDb(fx.dataDir), fx.dbPath);
  });

  it('returns null and skips gracefully when data dir or DB is missing or empty', (t) => {
    const missingDir = path.join(os.tmpdir(), `prune-r2-nonexistent-${Date.now()}`);
    assert.equal(findReleasesDb(missingDir), null);

    const plan = planPrune({ dataDir: missingDir, bucket: BUCKET, keep: 3 });
    assert.equal(plan.skipped, true);
    assert.deepEqual(plan.deleteKeys, []);

    const blobs = deleteOrphanBlobs({ dataDir: missingDir, bucket: BUCKET });
    assert.equal(blobs.skipped, true);
    assert.equal(blobs.deletedCount, 0);

    const res = pruneReleases({ dataDir: missingDir, bucket: BUCKET, keep: 3 });
    assert.equal(res.skipped, true);
    assert.equal(res.deletedObjectCount, 0);

    // Empty DB (exists, has _mf_objects, but no manifest.json / latest.txt)
    const fx = createFixture(t);
    fx.close();
    assert.equal(findReleasesDb(fx.dataDir), null);
    const emptyPlan = planPrune({ dataDir: fx.dataDir, bucket: BUCKET, keep: 3 });
    assert.equal(emptyPlan.skipped, true);
  });
});

describe('planPrune', () => {
  it('keeps newest N versions, active manifest version/files, keepVersions, and non-tarball keys', (t) => {
    const fx = createFixture(t);

    const v1 = fx.addRelease('0.2.126.202611251000', 1000);
    const v2 = fx.addRelease('0.2.126.202611261000', 2000);
    const v3 = fx.addRelease('0.2.126.202611271000', 3000);
    const v4 = fx.addRelease('0.2.126.202611281000', 4000);
    const v5 = fx.addRelease('0.2.126.202611291000', 5000);

    // Non-tarball objects that must never be deleted
    fx.putObject('install.sh', 'blob-install', '#!/bin/sh\n', 500);
    fx.putObject('notes/changelog.md', 'blob-notes', '# Changes\n', 500);
    fx.putObject('zeron-0.2.0-windows-x86_64.zip', 'blob-win', 'zipdata', 500);

    // Manifest points to v1 (rollback!) AND explicitly lists v2's linux tarball
    fx.setManifest('0.2.126.202611251000', {
      [v1.macKey]: { sha256: 'aaa' },
      [v1.linuxKey]: { sha256: 'bbb' },
      [v2.linuxKey]: { sha256: 'ccc' },
    });
    fx.close();

    // Keep newest 2 (v5, v4) + manifest version (v1) + manifest explicit file (v2.linuxKey) + keepVersions ([v3])
    const plan = planPrune({
      dataDir: fx.dataDir,
      bucket: BUCKET,
      keep: 2,
      keepVersions: ['0.2.126.202611271000'],
    });

    assert.equal(plan.skipped, false);
    assert.equal(plan.manifestVersion, '0.2.126.202611251000');
    assert.deepEqual(
      plan.deleteKeys.map((item) => item.key),
      [v2.macKey],
    );
    assert.equal(plan.deleteBytes, 100);
  });

  it('sorts by max uploaded timestamp descending and tie-breaks by version descending', (t) => {
    const fx = createFixture(t);

    // Same uploaded timestamp across three versions; numeric-aware version tie-break picks 0.2.10 > 0.2.9 > 0.2.2
    const v2 = fx.addRelease('0.2.2', 5000);
    const v9 = fx.addRelease('0.2.9', 5000);
    const v10 = fx.addRelease('0.2.10', 5000);
    fx.setManifest('0.2.10', {
      [v10.macKey]: { sha256: 'x' },
      [v10.linuxKey]: { sha256: 'y' },
    });
    fx.close();

    const plan = planPrune({ dataDir: fx.dataDir, bucket: BUCKET, keep: 2 });
    assert.deepEqual(plan.keptVersions, ['0.2.10', '0.2.9']);
    assert.deepEqual(
      plan.deleteKeys.map((k) => k.key).sort(),
      [v2.linuxKey, v2.macKey].sort(),
    );
    assert.ok(compareVersions('0.2.10', '0.2.9') > 0);
  });

  it('prunes down to FLEET_KEEP_RELEASES=3 by default and respects keep=0 disabled', (t) => {
    const fx = createFixture(t);

    const v1 = fx.addRelease('0.2.126.202611200000', 1000);
    const v2 = fx.addRelease('0.2.126.202611210000', 2000);
    fx.addRelease('0.2.126.202611220000', 3000);
    fx.addRelease('0.2.126.202611230000', 4000);
    const v5 = fx.addRelease('0.2.126.202611240000', 5000);

    fx.setManifest('0.2.126.202611240000', {
      [v5.macKey]: { sha256: 'm' },
      [v5.linuxKey]: { sha256: 'l' },
    });
    fx.close();

    const plan3 = planPrune({ dataDir: fx.dataDir, bucket: BUCKET, keep: 3 });
    assert.deepEqual(plan3.keptVersions, [
      '0.2.126.202611240000',
      '0.2.126.202611230000',
      '0.2.126.202611220000',
    ]);
    assert.deepEqual(
      plan3.deleteKeys.map((k) => k.key).sort(),
      [v1.linuxKey, v1.macKey, v2.linuxKey, v2.macKey].sort(),
    );

    const planDisabled = planPrune({ dataDir: fx.dataDir, bucket: BUCKET, keep: 0 });
    assert.equal(planDisabled.skipped, true);
    assert.deepEqual(planDisabled.deleteKeys, []);
  });

  it('handles corrupt or missing manifest.json blob gracefully while still applying retention', (t) => {
    const fx = createFixture(t);
    const v1 = fx.addRelease('0.2.126.202611200000', 1000);
    fx.addRelease('0.2.126.202611210000', 2000);
    fx.putObject('manifest.json', 'blob-bad-manifest', '{not valid json', 3000);
    fx.putObject('latest.txt', 'blob-latest', '0.2.126.202611210000\n', 3000);
    fx.close();

    const plan = planPrune({
      dataDir: fx.dataDir,
      bucket: BUCKET,
      keep: 1,
      keepVersions: [],
    });
    assert.equal(plan.skipped, false);
    assert.equal(plan.manifestVersion, null);
    assert.deepEqual(
      plan.deleteKeys.map((k) => k.key).sort(),
      [v1.linuxKey, v1.macKey].sort(),
    );
  });
});

describe('deleteOrphanBlobs', () => {
  it('removes only unreferenced regular files older than minBlobAgeSec and preserves multipart & referenced blobs', (t) => {
    const fx = createFixture(t);
    const nowMs = 1_700_000_000_000;
    const oldMtime = nowMs - 120_000;
    const recentMtime = nowMs - 10_000;

    const v1 = fx.addRelease('0.2.126.202611300100', 1000, { mtimeMs: oldMtime });
    fx.setManifest('0.2.126.202611300100', { [v1.macKey]: { sha256: 'a' } });

    // In-flight multipart part blob (must be preserved even if old)
    fx.writeBlob('blob-multipart-part', Buffer.alloc(256, 0x70), { mtimeMs: oldMtime });
    fx.db
      .prepare('INSERT INTO _mf_multipart_parts (upload_id, part_number, blob_id, size, etag) VALUES (?, ?, ?, ?, ?)')
      .run('up-1', 1, 'blob-multipart-part', 256, 'etag-mp');

    // Orphan blobs: two old (delete), one recent (skip)
    fx.writeBlob('orphan-old-1', Buffer.alloc(1024, 0x01), { mtimeMs: oldMtime });
    fx.writeBlob('orphan-old-2', Buffer.alloc(2048, 0x02), { mtimeMs: oldMtime });
    fx.writeBlob('orphan-recent', Buffer.alloc(4096, 0x03), { mtimeMs: recentMtime });

    // Non-regular entries in blobs/ (directory + symlink) must never be deleted
    const subDir = path.join(fx.blobsDir, 'unexpected-subdir');
    fs.mkdirSync(subDir);
    const symlinkPath = path.join(fx.blobsDir, 'unexpected-symlink');
    fs.symlinkSync(path.join(fx.blobsDir, 'blob-manifest'), symlinkPath);

    fx.close();

    const res = deleteOrphanBlobs({
      dataDir: fx.dataDir,
      bucket: BUCKET,
      minBlobAgeSec: 60,
      nowMs,
    });

    assert.equal(res.skipped, false);
    assert.deepEqual(res.deletedBlobs, ['orphan-old-1', 'orphan-old-2']);
    assert.equal(res.deletedCount, 2);
    assert.equal(res.reclaimedBytes, 3072);
    assert.equal(res.skippedRecentCount, 1);

    // Verify filesystem state
    assert.equal(fs.existsSync(path.join(fx.blobsDir, 'orphan-old-1')), false);
    assert.equal(fs.existsSync(path.join(fx.blobsDir, 'orphan-old-2')), false);
    assert.equal(fs.existsSync(path.join(fx.blobsDir, 'orphan-recent')), true);
    assert.equal(fs.existsSync(path.join(fx.blobsDir, 'blob-multipart-part')), true);
    assert.equal(fs.existsSync(path.join(fx.blobsDir, v1.macBlob)), true);
    assert.equal(fs.existsSync(path.join(fx.blobsDir, v1.linuxBlob)), true);
    assert.equal(fs.existsSync(path.join(fx.blobsDir, 'blob-manifest')), true);
    assert.equal(fs.existsSync(path.join(fx.blobsDir, 'blob-latest')), true);
    assert.equal(fs.existsSync(subDir), true);
    assert.equal(fs.lstatSync(symlinkPath).isSymbolicLink(), true);
  });

  it('works cleanly when _mf_multipart_parts table does not exist', (t) => {
    const fx = createFixture(t, { withMultipartTable: false });
    const nowMs = 1_700_000_000_000;
    fx.setManifest('0.2.126.202611300100', {});
    fx.writeBlob('orphan-1', Buffer.alloc(512, 0x05), { mtimeMs: nowMs - 300_000 });
    fx.close();

    const res = deleteOrphanBlobs({
      dataDir: fx.dataDir,
      bucket: BUCKET,
      minBlobAgeSec: 60,
      nowMs,
    });
    assert.deepEqual(res.deletedBlobs, ['orphan-1']);
    assert.equal(res.reclaimedBytes, 512);
  });
});

describe('pruneReleases end-to-end', () => {
  it('deletes old release objects and sweeps orphan blobs without double-counting bytes', (t) => {
    const fx = createFixture(t);
    const nowMs = 1_700_000_000_000;
    const oldMtime = nowMs - 300_000;
    const recentMtime = nowMs - 5_000;

    // v1 has a recent mtime to verify just-deleted blobs are still swept immediately
    const v1 = fx.addRelease('0.2.126.202611200000', 1000, { macSize: 500, linuxSize: 300, mtimeMs: recentMtime });
    const v2 = fx.addRelease('0.2.126.202611210000', 2000, { macSize: 600, linuxSize: 400, mtimeMs: oldMtime });
    const v3 = fx.addRelease('0.2.126.202611220000', 3000, { macSize: 700, linuxSize: 500, mtimeMs: oldMtime });
    fx.setManifest('0.2.126.202611220000', {
      [v3.macKey]: { sha256: 'm3' },
      [v3.linuxKey]: { sha256: 'l3' },
    });

    // Pre-existing orphans: one old (delete), one recent unrelated (must keep!)
    fx.writeBlob('preexisting-old-orphan', Buffer.alloc(200, 0x09), { mtimeMs: oldMtime });
    fx.writeBlob('inflight-upload-blob', Buffer.alloc(999, 0x08), { mtimeMs: recentMtime });
    fx.close();

    // Simulate wrangler r2 object delete:
    // - removes the row from _mf_objects
    // - unlinks the macOS blob itself, leaves the Linux blob behind as an orphan
    const deletedViaWrangler = [];
    const res = pruneReleases({
      dataDir: fx.dataDir,
      bucket: BUCKET,
      keep: 1,
      nowMs,
      minBlobAgeSec: 60,
      deleteObject: (key, item) => {
        deletedViaWrangler.push(key);
        const wdb = new DatabaseSync(fx.dbPath);
        try {
          wdb.prepare('DELETE FROM _mf_objects WHERE key = ?').run(key);
        } finally {
          wdb.close();
        }
        if (key.includes('-macos-') && item.blobId) {
          fs.unlinkSync(path.join(fx.blobsDir, item.blobId));
        }
      },
    });

    assert.equal(res.skipped, false);
    assert.equal(res.deletedObjectCount, 4);
    assert.deepEqual(
      deletedViaWrangler.sort(),
      [v1.linuxKey, v1.macKey, v2.linuxKey, v2.macKey].sort(),
    );
    // Orphan sweep should remove v1.linuxBlob (300), v2.linuxBlob (400), preexisting-old-orphan (200)
    assert.deepEqual(
      res.deletedOrphanBlobs.sort(),
      [v1.linuxBlob, v2.linuxBlob, 'preexisting-old-orphan'].sort(),
    );
    assert.equal(res.deletedOrphanBlobCount, 3);
    assert.equal(res.skippedRecentBlobCount, 1);
    // Exact total bytes: v1(500+300) + v2(600+400) + preexisting(200) = 2000 (no double counting!)
    assert.equal(res.reclaimedBytes, 2000);
    assert.equal(fs.existsSync(path.join(fx.blobsDir, 'inflight-upload-blob')), true);
    assert.equal(fs.existsSync(path.join(fx.blobsDir, v3.macBlob)), true);
    assert.equal(fs.existsSync(path.join(fx.blobsDir, v3.linuxBlob)), true);
  });
});

describe('CLI invocation and publish-fleet.sh integration', () => {
  it('supports stdin piping via node --input-type=module - (as invoked in docker exec)', (t) => {
    const fx = createFixture(t);
    const v1 = fx.addRelease('0.2.126.202611200000', 1000);
    const v2 = fx.addRelease('0.2.126.202611210000', 2000);
    fx.setManifest('0.2.126.202611210000', {
      [v2.macKey]: { sha256: 'a' },
      [v2.linuxKey]: { sha256: 'b' },
    });
    fx.close();

    const scriptSource = fs.readFileSync(PRUNE_SCRIPT, 'utf8');
    const stdout = execFileSync(
      process.execPath,
      [
        '--no-warnings',
        '--input-type=module',
        '-',
        '--plan',
        '--data-dir',
        fx.dataDir,
        '--bucket',
        BUCKET,
        '--keep',
        '1',
      ],
      { input: scriptSource, encoding: 'utf8' },
    );

    const parsed = JSON.parse(stdout);
    assert.equal(parsed.skipped, false);
    assert.deepEqual(
      parsed.deleteKeys.map((k) => k.key).sort(),
      [v1.linuxKey, v1.macKey].sort(),
    );
  });

  it('supports --delete-blobs CLI mode directly', (t) => {
    const fx = createFixture(t);
    fx.setManifest('0.2.126.202611210000', {});
    fx.writeBlob('old-orphan', Buffer.alloc(256, 0x0a), { mtimeMs: Date.now() - 120_000 });
    fx.close();

    const stdout = execFileSync(
      process.execPath,
      [
        '--no-warnings',
        PRUNE_SCRIPT,
        '--delete-blobs',
        '--data-dir',
        fx.dataDir,
        '--bucket',
        BUCKET,
        '--min-blob-age-sec',
        '60',
      ],
      { encoding: 'utf8' },
    );

    const parsed = JSON.parse(stdout);
    assert.equal(parsed.deletedCount, 1);
    assert.deepEqual(parsed.deletedBlobs, ['old-orphan']);
    assert.equal(parsed.reclaimedBytes, 256);
  });

  it('publish-fleet.sh validates FLEET_KEEP_RELEASES and handles --prune-only with keep=0 locally', () => {
    const out = execFileSync('bash', [PUBLISH_SCRIPT, '--prune-only'], {
      env: { ...process.env, FLEET_KEEP_RELEASES: '0' },
      encoding: 'utf8',
    });
    assert.match(out, /pruning disabled \(FLEET_KEEP_RELEASES=0\)/);

    const help = execFileSync('bash', [PUBLISH_SCRIPT, '--help'], { encoding: 'utf8' });
    assert.match(help, /--prune-only/);
    assert.match(help, /FLEET_KEEP_RELEASES/);
    assert.match(help, /FLEET_PRUNE_TARGET_DAYS/);

    assert.throws(
      () =>
        execFileSync('bash', [PUBLISH_SCRIPT, '--prune-only'], {
          env: { ...process.env, FLEET_KEEP_RELEASES: '-1' },
          stdio: 'pipe',
        }),
      /FLEET_KEEP_RELEASES must be a non-negative integer/,
    );

    for (const bad of ['-1', 'abc', '1.5']) {
      assert.throws(
        () =>
          execFileSync('bash', [PUBLISH_SCRIPT, '--prune-only'], {
            env: { ...process.env, FLEET_KEEP_RELEASES: '0', FLEET_PRUNE_TARGET_DAYS: bad },
            stdio: 'pipe',
          }),
        /FLEET_PRUNE_TARGET_DAYS must be a non-negative integer/,
      );
    }

    const okZero = execFileSync('bash', [PUBLISH_SCRIPT, '--prune-only'], {
      env: { ...process.env, FLEET_KEEP_RELEASES: '0', FLEET_PRUNE_TARGET_DAYS: '0' },
      encoding: 'utf8',
    });
    assert.match(okZero, /pruning disabled \(FLEET_KEEP_RELEASES=0\)/);

    // Leading zeros (e.g. "08") must not trigger Bash octal parsing errors
    const okLeadingZero = execFileSync('bash', [PUBLISH_SCRIPT, '--prune-only'], {
      env: { ...process.env, FLEET_KEEP_RELEASES: '0', FLEET_PRUNE_TARGET_DAYS: '08' },
      encoding: 'utf8',
    });
    assert.match(okLeadingZero, /pruning disabled \(FLEET_KEEP_RELEASES=0\)/);

    assert.throws(
      () => execFileSync('bash', [PUBLISH_SCRIPT, '--bogus-flag'], { stdio: 'pipe' }),
      /unknown option: --bogus-flag/,
    );
  });

  it('publish-fleet.sh prune_remote_target prunes stale release artifacts while preserving warm caches and debug/', (t) => {
    const tmpRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'prune-target-test-'));
    t.after(() => fs.rmSync(tmpRoot, { recursive: true, force: true }));

    const binDir = path.join(tmpRoot, 'bin');
    fs.mkdirSync(binDir);
    const captureArgs = path.join(tmpRoot, 'ssh-args.txt');
    const sshStub = path.join(binDir, 'ssh');
    fs.writeFileSync(
      sshStub,
      `#!/bin/sh
printf '%s\\n' "$@" >> "${captureArgs}"
last=""
for arg in "$@"; do last="$arg"; done
exec sh -c "$last"
`,
      { mode: 0o755 },
    );

    // Disabled when FLEET_PRUNE_TARGET_DAYS=0: must not invoke ssh at all
    const disabledOut = execFileSync(
      'bash',
      ['-c', 'source "$1" && prune_remote_target', '_', PUBLISH_SCRIPT],
      {
        env: {
          ...process.env,
          PATH: `${binDir}:${process.env.PATH}`,
          FLEET_HOST: 'test@example.invalid',
          FLEET_PRUNE_TARGET_DAYS: '0',
        },
        encoding: 'utf8',
      },
    );
    assert.match(disabledOut, /remote target pruning disabled \(FLEET_PRUNE_TARGET_DAYS=0\)/);
    assert.equal(fs.existsSync(captureArgs), false);

    // Build a synthetic Cargo target dir (with a space + trailing slash to exercise quoting & normalization)
    const targetDir = path.join(tmpRoot, 'cargo target');
    const repoRoot = path.dirname(SCRIPTS_DIR);
    const nowSec = Math.floor(Date.now() / 1000);
    const oldSec = nowSec - 10 * 86400;
    const recentSec = nowSec - 3600;

    function touchFile(relPath, { atime = nowSec, mtime = nowSec } = {}) {
      const full = path.join(targetDir, relPath);
      fs.mkdirSync(path.dirname(full), { recursive: true });
      fs.writeFileSync(full, 'x');
      fs.utimesSync(full, atime, mtime);
      return full;
    }

    // 1. release/incremental: one stale dir (delete), one recent dir (keep)
    const staleIncDir = path.join(targetDir, 'release', 'incremental', 'stale_crate-abc123');
    const freshIncDir = path.join(targetDir, 'release', 'incremental', 'fresh_crate-def456');
    touchFile('release/incremental/stale_crate-abc123/s-old/dep-graph.bin', { atime: oldSec, mtime: oldSec });
    fs.utimesSync(staleIncDir, oldSec, oldSec);
    touchFile('release/incremental/fresh_crate-def456/s-new/dep-graph.bin', { atime: recentSec, mtime: recentSec });
    fs.utimesSync(freshIncDir, recentSec, recentSec);

    // 2. release/deps:
    //    - stale hash aaaaaaaaaaaaaaaa: old mtime & old atime -> delete all
    const staleRlib = touchFile('release/deps/libstale-aaaaaaaaaaaaaaaa.rlib', { atime: oldSec, mtime: oldSec });
    const staleRmeta = touchFile('release/deps/libstale-aaaaaaaaaaaaaaaa.rmeta', { atime: oldSec, mtime: oldSec });
    const staleDep = touchFile('release/deps/stale-aaaaaaaaaaaaaaaa.d', { atime: oldSec, mtime: oldSec });
    const staleBin = touchFile('release/deps/zeron-1111111111111111', { atime: oldSec, mtime: oldSec });
    //    - warm-by-atime hash bbbbbbbbbbbbbbbb: .rlib linked recently (fresh atime, old mtime),
    //      sibling .rmeta & .d both old -> keep ALL siblings for hash bbbbbbbbbbbbbbbb
    const warmRlib = touchFile('release/deps/libwarm-bbbbbbbbbbbbbbbb.rlib', { atime: recentSec, mtime: oldSec });
    const warmRmeta = touchFile('release/deps/libwarm-bbbbbbbbbbbbbbbb.rmeta', { atime: oldSec, mtime: oldSec });
    const warmDep = touchFile('release/deps/warm-bbbbbbbbbbbbbbbb.d', { atime: oldSec, mtime: oldSec });
    //    - recent hash cccccccccccccccc: fresh mtime -> keep
    const recentRlib = touchFile('release/deps/librecent-cccccccccccccccc.rlib', { atime: recentSec, mtime: recentSec });
    //    - warm-by-fingerprint hash dddddddddddddddd: .so old, .fingerprint json accessed recently -> keep
    const fpWarmSo = touchFile('release/deps/libfpwarm-dddddddddddddddd.so', { atime: oldSec, mtime: oldSec });
    touchFile('release/.fingerprint/fpwarm-dddddddddddddddd/lib-fpwarm.json', { atime: recentSec, mtime: oldSec });

    // 3. release/build:
    //    - stale dir eeeeeeeeeeeeeeee: old dir & old inner files -> delete whole dir
    const staleBuildDir = path.join(targetDir, 'release', 'build', 'stale-eeeeeeeeeeeeeeee');
    touchFile('release/build/stale-eeeeeeeeeeeeeeee/out/gen.rs', { atime: oldSec, mtime: oldSec });
    fs.utimesSync(path.join(staleBuildDir, 'out'), oldSec, oldSec);
    fs.utimesSync(staleBuildDir, oldSec, oldSec);
    //    - warm-by-inner-atime dir ffffffffffffffff: old dir, inner static lib accessed recently -> keep whole dir
    const warmBuildDir = path.join(targetDir, 'release', 'build', 'luau-sys-ffffffffffffffff');
    const warmBuildLib = touchFile('release/build/luau-sys-ffffffffffffffff/out/libluau.a', { atime: recentSec, mtime: oldSec });
    const warmBuildOut = touchFile('release/build/luau-sys-ffffffffffffffff/output', { atime: oldSec, mtime: oldSec });
    fs.utimesSync(path.join(warmBuildDir, 'out'), oldSec, oldSec);
    fs.utimesSync(warmBuildDir, oldSec, oldSec);
    //    - warm-by-fingerprint build dir 2222222222222222: old build dir, warm .fingerprint -> keep whole dir
    const fpWarmBuildDir = path.join(targetDir, 'release', 'build', 'ring-2222222222222222');
    const fpWarmBuildBin = touchFile('release/build/ring-2222222222222222/build-script-build', { atime: oldSec, mtime: oldSec });
    fs.utimesSync(fpWarmBuildDir, oldSec, oldSec);
    touchFile('release/.fingerprint/ring-2222222222222222/build-script-build-script-build.json', { atime: recentSec, mtime: oldSec });

    // 4. debug/: deps & build must NEVER be touched (even if old); active debug/incremental stays
    const debugDep = touchFile('debug/deps/libdbg-9999999999999999.rlib', { atime: oldSec, mtime: oldSec });
    const debugBuildDir = path.join(targetDir, 'debug', 'build', 'dbg-8888888888888888');
    touchFile('debug/build/dbg-8888888888888888/out/gen.rs', { atime: oldSec, mtime: oldSec });
    fs.utimesSync(debugBuildDir, oldSec, oldSec);
    const activeDebugInc = path.join(targetDir, 'debug', 'incremental', 'active_dbg-xyz');
    touchFile('debug/incremental/active_dbg-xyz/s-now/dep-graph.bin', { atime: recentSec, mtime: recentSec });
    fs.utimesSync(activeDebugInc, recentSec, recentSec);

    const out = execFileSync(
      'bash',
      ['-c', 'source "$1" && prune_remote_target', '_', PUBLISH_SCRIPT],
      {
        env: {
          ...process.env,
          PATH: `${binDir}:${process.env.PATH}`,
          FLEET_HOST: 'test@example.invalid',
          FLEET_SRC: repoRoot,
          FLEET_TARGET: `${targetDir}/`,
          FLEET_PRUNE_TARGET_DAYS: '3',
        },
        encoding: 'utf8',
      },
    );

    assert.match(out, /pruning stale remote Cargo target artifacts in test@example\.invalid:/);
    assert.match(out, /target prune: removed 1 incremental dir\(s\), 4 release\/deps entry\(ies\), 1 release\/build dir\(s\)/);

    // Stale release artifacts removed
    assert.equal(fs.existsSync(staleIncDir), false);
    assert.equal(fs.existsSync(staleRlib), false);
    assert.equal(fs.existsSync(staleRmeta), false);
    assert.equal(fs.existsSync(staleDep), false);
    assert.equal(fs.existsSync(staleBin), false);
    assert.equal(fs.existsSync(staleBuildDir), false);

    // Warm / recent release artifacts preserved
    assert.equal(fs.existsSync(freshIncDir), true);
    assert.equal(fs.existsSync(warmRlib), true);
    assert.equal(fs.existsSync(warmRmeta), true);
    assert.equal(fs.existsSync(warmDep), true);
    assert.equal(fs.existsSync(recentRlib), true);
    assert.equal(fs.existsSync(fpWarmSo), true);
    assert.equal(fs.existsSync(warmBuildDir), true);
    assert.equal(fs.existsSync(warmBuildLib), true);
    assert.equal(fs.existsSync(warmBuildOut), true);
    assert.equal(fs.existsSync(fpWarmBuildDir), true);
    assert.equal(fs.existsSync(fpWarmBuildBin), true);

    // debug/ artifacts untouched
    assert.equal(fs.existsSync(debugDep), true);
    assert.equal(fs.existsSync(debugBuildDir), true);
    assert.equal(fs.existsSync(activeDebugInc), true);
  });

  it('publish-fleet.sh --prune-only pipes prune-r2-releases.mjs into docker exec over ssh', (t) => {
    const binDir = fs.mkdtempSync(path.join(os.tmpdir(), 'prune-ssh-stub-'));
    t.after(() => fs.rmSync(binDir, { recursive: true, force: true }));
    const captureArgs = path.join(binDir, 'ssh-cmd.txt');
    const captureStdin = path.join(binDir, 'ssh-stdin.mjs');

    const sshStub = path.join(binDir, 'ssh');
    fs.writeFileSync(
      sshStub,
      `#!/bin/sh
printf '%s\n' "$@" > "${captureArgs}"
cat > "${captureStdin}"
echo "prune: deleted 2 object(s) and 1 orphan blob(s), reclaimed 180 MiB (kept 3 version(s))"
`,
      { mode: 0o755 },
    );

    const out = execFileSync('bash', [PUBLISH_SCRIPT, '--prune-only'], {
      env: {
        ...process.env,
        PATH: `${binDir}:${process.env.PATH}`,
        FLEET_HOST: 'test@example.invalid',
        FLEET_EDGE: 'zeron-edge',
        FLEET_BUCKET: BUCKET,
        FLEET_KEEP_RELEASES: '2',
      },
      encoding: 'utf8',
    });

    assert.match(out, /pruning old R2 releases \(keeping 2\)/);
    assert.match(out, /prune: deleted 2 object\(s\) and 1 orphan blob\(s\)/);

    const recordedCmd = fs.readFileSync(captureArgs, 'utf8');
    assert.match(recordedCmd, /docker exec -i -w \/app 'zeron-edge' node --no-warnings --input-type=module -/);
    assert.match(recordedCmd, /'--apply'/);
    assert.match(recordedCmd, /'--data-dir' '\/data'/);
    assert.match(recordedCmd, new RegExp(`'--bucket' '${BUCKET}'`));
    assert.match(recordedCmd, /'--keep' '2'/);
    assert.match(recordedCmd, /'--config' 'wrangler\.selfhost\.jsonc'/);
    assert.doesNotMatch(recordedCmd, /--keep-version/);

    assert.equal(
      fs.readFileSync(captureStdin, 'utf8'),
      fs.readFileSync(PRUNE_SCRIPT, 'utf8'),
    );
  });

  it('formats byte counts cleanly', () => {
    assert.equal(formatBytes(0), '0 B');
    assert.equal(formatBytes(512), '512 B');
    assert.equal(formatBytes(1536), '1.50 KiB');
    assert.equal(formatBytes(180 * 1024 * 1024), '180 MiB');
  });
});
