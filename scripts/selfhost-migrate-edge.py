#!/usr/bin/env python3
"""Copy a self-hosted edge's rooms and blobs into another edge's data dir.

    selfhost-migrate-edge.py SRC DST --from-worker NAME --to-worker NAME
                             [--bucket OLD=NEW ...] [--dry-run]

SRC and DST are wrangler `--persist-to` dirs (the `/data` of an edge volume;
the `v3/` inside is found automatically). DST must hold no rooms of its own.

workerd keys every Durable Object by HMAC(sha256(uniqueKey), room name), and
wrangler's uniqueKey is "<worker name>-<class>", so an edge whose worker has a
different name sees none of the old rooms. Each room's SQLite file records its
own name, so every room is re-keyed under the new worker name and copied with
SQLite's backup API, which is consistent while the source edge keeps running.
Alarms move with their rooms. R2 buckets are re-keyed the same way (their
metadata object is keyed by bucket name) and their blob files copied.

The trace store, cache and workflow state are not copied.
"""
import argparse
import hashlib
import hmac
import pathlib
import shutil
import sqlite3
import sys

CLASSES = ["ChatRoom", "SessionRoom", "DeviceRoom", "RegistryRoom", "PreviewRoom"]
R2_OBJECT_KEY = "miniflare-R2BucketObject"


def actor_id(unique_key: str, name: str) -> str:
    key = hashlib.sha256(unique_key.encode()).digest()
    base = hmac.new(key, name.encode(), hashlib.sha256).digest()[:16]
    mac = hmac.new(key, base, hashlib.sha256).digest()[:16]
    return (base + mac).hex()


def v3(root: str) -> pathlib.Path:
    path = pathlib.Path(root)
    return path if path.name == "v3" else path / "v3"


def open_ro(path: pathlib.Path) -> sqlite3.Connection:
    return sqlite3.connect(f"file:{path}?mode=ro", uri=True)


def backup(src: pathlib.Path, dst: pathlib.Path) -> None:
    tmp = dst.with_name(dst.name + ".part")
    tmp.unlink(missing_ok=True)
    source, target = open_ro(src), sqlite3.connect(tmp)
    try:
        source.backup(target)
    finally:
        target.close()
        source.close()
    tmp.rename(dst)


def room_name(path: pathlib.Path) -> str | None:
    db = open_ro(path)
    try:
        row = db.execute("SELECT name FROM __miniflare_do_name LIMIT 1").fetchone()
    except sqlite3.DatabaseError:
        return None
    finally:
        db.close()
    return row[0] if row and row[0] else None


def room_files(directory: pathlib.Path):
    for path in sorted(directory.glob("*.sqlite")):
        if path.name != "metadata.sqlite":
            yield path


def migrate_class(src: pathlib.Path, dst: pathlib.Path, old: str, new: str, cls: str, dry: bool) -> dict:
    src_dir = src / "do" / f"{old}-{cls}"
    dst_dir = dst / "do" / f"{new}-{cls}"
    stats = {"rooms": 0, "bytes": 0, "skipped": [], "alarms": 0}
    if not src_dir.is_dir():
        return stats
    if dst_dir.is_dir() and any(room_files(dst_dir)):
        sys.exit(f"{dst_dir} already holds rooms; migrate into an empty data dir")
    if not dry:
        dst_dir.mkdir(parents=True, exist_ok=True)
    remap: dict[str, str] = {}
    for path in room_files(src_dir):
        name = room_name(path)
        if name is None or actor_id(f"{old}-{cls}", name) != path.stem:
            stats["skipped"].append(path.name)
            continue
        new_id = actor_id(f"{new}-{cls}", name)
        remap[path.stem] = new_id
        stats["rooms"] += 1
        stats["bytes"] += path.stat().st_size
        if not dry:
            backup(path, dst_dir / f"{new_id}.sqlite")
    meta = src_dir / "metadata.sqlite"
    if meta.exists():
        db = open_ro(meta)
        alarms = db.execute("SELECT actor_id FROM _cf_ALARM").fetchall()
        db.close()
        stats["alarms"] = sum(1 for (aid,) in alarms if aid in remap)
        if not dry:
            out = dst_dir / "metadata.sqlite"
            backup(meta, out)
            with sqlite3.connect(out) as db:
                for (aid,) in alarms:
                    if aid in remap:
                        db.execute("UPDATE _cf_ALARM SET actor_id=? WHERE actor_id=?", (remap[aid], aid))
                    else:
                        db.execute("DELETE FROM _cf_ALARM WHERE actor_id=?", (aid,))
            db.close()
    return stats


def migrate_bucket(src: pathlib.Path, dst: pathlib.Path, old: str, new: str, dry: bool) -> dict:
    src_meta = src / "r2" / R2_OBJECT_KEY / f"{actor_id(R2_OBJECT_KEY, old)}.sqlite"
    dst_meta = dst / "r2" / R2_OBJECT_KEY / f"{actor_id(R2_OBJECT_KEY, new)}.sqlite"
    stats = {"objects": 0, "bytes": 0, "missing_blobs": 0}
    if not src_meta.exists():
        return stats
    if dst_meta.exists():
        sys.exit(f"{dst_meta} already exists; migrate into an empty data dir")
    db = open_ro(src_meta)
    objects = db.execute("SELECT blob_id, size FROM _mf_objects").fetchall()
    db.close()
    src_blobs = src / "r2" / old / "blobs"
    dst_blobs = dst / "r2" / new / "blobs"
    if not dry:
        dst_blobs.mkdir(parents=True, exist_ok=True)
        dst_meta.parent.mkdir(parents=True, exist_ok=True)
        backup(src_meta, dst_meta)
    for blob_id, size in objects:
        stats["objects"] += 1
        stats["bytes"] += size
        blob = src_blobs / blob_id if blob_id else None
        if blob is None or not blob.exists():
            stats["missing_blobs"] += 1
        elif not dry:
            shutil.copy2(blob, dst_blobs / blob_id)
    return stats


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("src")
    parser.add_argument("dst")
    parser.add_argument("--from-worker", required=True)
    parser.add_argument("--to-worker", required=True)
    parser.add_argument("--bucket", action="append", default=[], metavar="OLD=NEW")
    parser.add_argument("--dry-run", action="store_true")
    args = parser.parse_args()
    src, dst = v3(args.src), v3(args.dst)
    if not (src / "do").is_dir():
        sys.exit(f"{src} has no do/ dir")
    if src.resolve() == dst.resolve():
        sys.exit("SRC and DST are the same dir")
    total_skipped = 0
    for cls in CLASSES:
        s = migrate_class(src, dst, args.from_worker, args.to_worker, cls, args.dry_run)
        total_skipped += len(s["skipped"])
        print(f"{cls:13} {s['rooms']:6} rooms {s['bytes'] / 1e6:9.1f} MB  {s['alarms']} alarms  {len(s['skipped'])} skipped")
        for name in s["skipped"][:5]:
            print(f"  skipped {name}: no room name, or its id doesn't match {args.from_worker}")
    for pair in args.bucket:
        old, _, new = pair.partition("=")
        if not old or not new:
            sys.exit(f"--bucket wants OLD=NEW, got {pair}")
        s = migrate_bucket(src, dst, old, new, args.dry_run)
        print(f"r2 {old} -> {new}: {s['objects']} objects {s['bytes'] / 1e6:.1f} MB, {s['missing_blobs']} missing blobs")
    if args.dry_run:
        print("dry run: nothing written")
    sys.exit(1 if total_skipped else 0)


if __name__ == "__main__":
    main()
