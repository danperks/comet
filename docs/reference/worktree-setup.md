# Worktree setup

What a new worktree starts with, and how to set one up cheaply on a Mac that runs endpoint security.

## What Zeron does when it creates a worktree

1. `git worktree add` on a new `zeron/<name>` branch. The checkout is written with one worker per core (`checkout.workers=0`), unless your git config already sets `checkout.workers`.
2. Ignored files listed in `.worktreeinclude` are cloned from the project checkout (below).
3. In a Rust project, `target/` is cloned in the background from the repository's shared build cache under `~/.zeron/cargo-target/`.
4. The project's setup Action runs, if one is saved ([Project Actions](project-actions.md#worktree-setup)).

Steps 2 and 3 are copy-on-write clones: one `clonefile(2)` call per file or per whole directory, no extra disk until either side changes.

## `.worktreeinclude`

A new worktree has only what git tracks. Put a `.worktreeinclude` at the root of the project checkout to list the ignored files it should also start with, in `.gitignore` syntax:

```text
node_modules/
.env
.env.*
```

When Zeron creates a worktree, every path in the project checkout that matches a pattern and that git ignores is cloned to the same place in the worktree. A directory that is ignored as a whole is one clone, however many files it holds, and patterns match at any depth, so `node_modules/` also brings each workspace package's `node_modules`.

- Tracked files and untracked files git does not ignore are never brought over, so nothing arrives as a change.
- Nothing already in the worktree is replaced.
- Symbolic links are copied as links.
- Where the filesystem has no clones (not APFS, or another volume) the paths are copied file by file.
- More than 2,000 matches brings nothing over; the pattern is too broad.
- The file is read from the project checkout as it is on disk. It does not have to be committed; to keep it private, add it to `.git/info/exclude`.

The seed is the project checkout, so it is as fresh as that checkout: run the install there once, and again when dependencies move. Keep a setup Action that reconciles (`pnpm install --frozen-lockfile --prefer-offline`); it finds little or nothing to do.

## What a copy costs behind endpoint security

Measured on 2026-11-17 on an M5 Max running Cyberhaven, Santa and Kandji ESF, on scratch copies, with wall time and each daemon's CPU time (`ps`) around every run. The machine was busy throughout (load average 30–60, Cyberhaven at 0.3–0.9 of a core before any run), so each row is the range over two or three interleaved runs, and a Cyberhaven difference under about 3 CPU-seconds is noise. What the daemons see was not observed (that needs root); the event counts below are what each call produces.

The cost is per file created, not per byte: a 256 MB file copied in 0.1 s, and 3,000 small files took up to 100 s.

A slice of `node_modules` (3,025 files, 721 directories, 360 symlinks, 58 MB):

| Method | Calls that make files | Wall | Cyberhaven CPU above idle |
| --- | --- | --- | --- |
| `clonefile(2)` on the directory | 1 clone | 0.2–0.3 s | none measurable |
| `clonefile(2)` per file, 16 threads | 1 clone per file | 0.8–1.6 s | none measurable |
| `clonefile(2)` per file, serial | 1 clone per file | 3.4–3.8 s | none measurable |
| `link(2)` per file, serial | 1 link per file | 2.0–3.9 s | none measurable |
| read + write per file, 16 threads | create, write, close per file | 1.3–1.6 s | under 1 s |
| read + write per file, serial | create, write, close per file | 2.9–14 s | 0.5–3.5 s |
| `cp -Rl` (hardlinks) | 1 link per file, and more | 12–29 s | 1.6–4.3 s |
| `ditto --clone` / `ditto` | per file, and more | 15 s / 23 s | none measurable |
| `tar` pipe / `rsync -a` | per file, and more | 31 s / 37 s | up to 4 s |
| `cp -c -R` (clone per file) | 1 clone per file, and more | 50–78 s | 23–40 s |
| `cp -R` | per file, and more | 96–106 s | about 36 s (one run) |
| `rm -rf` of the copy | 1 unlink per file | 2–5 s | up to 9 s |

The first six rows are a small C program that makes only those calls.

The whole `node_modules` (30,003 files, 4,551 directories, 1,923 symlinks, 376 MB): one directory clone took 1.8 s, a clone per file on 16 threads 17 s, `cp -c -R` was stopped after 4 min 36 s with a quarter of the files done, and `cp -R` took 25 min with Cyberhaven at 0.7–1.3 of a core for the whole run.

So:

- A clone is still seen. Each `clonefile` call is an event the tools receive, and a clone of one file is as visible to them as a new file. The saving comes from cloning a directory in one call, which is one event for the whole tree.
- `cp`, `ditto`, `rsync` and `tar` are 5 to 30 times slower per file than the bare calls, and `cp -c`, which clones the data, is among the slowest. The likely reason is the attribute, flag and time calls they make on every file after creating it, each of which is another event; that was not observed. Use them for a single file, not for a tree.
- Where files must be made one by one, doing it in parallel matters more than whether each is a clone, a link or a copy.
- Deleting is per file whatever made the tree. A cloned tree costs almost nothing to make and the usual price to remove.

`git worktree add`, which writes every tracked file:

| Checkout | Files written | Wall |
| --- | --- | --- |
| 1,127-file repository | 1,127 | 1.4–2.7 s |
| same, `--no-checkout` then sparse to one app | 312 | 0.5–1.3 s |
| 6,429-file repository, `checkout.workers=1` (git's default) | 6,429 | 12–32 s |
| same, `checkout.workers=8` | 6,429 | 4–11 s |
| same, `checkout.workers=0` (one per core) | 6,429 | 3–7 s |
| same, `--no-checkout` then sparse to one crate | 310 | 1.5–1.6 s |
| same, files cloned from another checkout, then `git reset --hard` | 6,429 | 19–26 s |

A sparse checkout is the cheapest because it writes the fewest files, but the worktree then lacks most of the repository, which only suits work known to stay in one folder. Cloning a checkout's files and letting git fix the differences was no faster than a serial checkout: git still reads every file to find out it is unchanged.

`pnpm install --frozen-lockfile --offline` into a new worktree (9 workspace projects, 661 packages, about 36,000 entries, store warm):

| Method | Wall |
| --- | --- |
| `.worktreeinclude` seed: 9 directory clones | 2.3–2.8 s |
| then `pnpm install` to confirm it | 1.8–3.4 s |
| `package-import-method=clone` (pnpm's default on APFS) | 12–49 s |
| `package-import-method=clone-or-copy` | 32–43 s |
| `package-import-method=hardlink` | 57–67 s |
| `package-import-method=copy` | 62 s |
| `enable-global-virtual-store=true` | 50–71 s |

No increase in Cyberhaven's CPU was measurable for any of these; pnpm makes its files with bare parallel calls, so what differs is the wall time.

## Setup Action patterns

Keep the setup Action for what has to run, and let `.worktreeinclude` bring what only has to exist.

### pnpm

`.worktreeinclude`:

```text
node_modules/
.env
.env.*
```

Setup Action:

```sh
pnpm install --frozen-lockfile --prefer-offline
```

Once per machine, pin the store and the import method so every shell agrees on them:

```sh
pnpm config set --global store-dir "$(dirname "$(pnpm store path)")"
pnpm config set --global package-import-method clone-or-copy
```

pnpm refuses a `node_modules` that was installed from a different store, and its default store follows `PNPM_HOME`, which is not the same in every environment that starts a shell. `clone-or-copy` is what pnpm already picks on APFS; pinning it rules out the hardlink and copy paths, which measured slower.

Without a seed (no install in the project checkout) the same Action still works; it takes the time of a full install.

### Cargo

Nothing to configure. Zeron clones `target/` from the shared build cache in one call and removes it when the work in the worktree closes. Do not point worktrees at one shared `CARGO_TARGET_DIR`: cargo keys workspace crates by path, so concurrent worktrees overwrite each other's artifacts. Do not copy a `target/` in a setup Action either.

Removing a `target/` is one unlink per file, so the size of the shared cache is what closing a worktree costs. Measured on a cache that had grown to 507,431 files (148 GB): the clone took 58 s with no measurable Cyberhaven CPU, and `rm -rf` of that clone took 14 min 37 s with Cyberhaven using about 290 CPU-seconds more than idle. Keep the cache to what worker builds use, and rebuild it from clean now and then: old artifacts pile up in `debug/deps`, and profiles and targets that workers never build ride along into every worktree.

### Env files and other single files

List them in `.worktreeinclude`. In a script, `cp -c "$ZERON_PROJECT_ROOT/.env" .` is fine for one file.

### A directory, from a script

No stock tool clones a directory in one call (`cp -c -R` and `ditto --clone` clone file by file). When `.worktreeinclude` does not fit, this does it with the system Python:

```sh
python3 -c 'import ctypes,sys; sys.exit(ctypes.CDLL(None).clonefile(sys.argv[1].encode(), sys.argv[2].encode(), 0))' "$ZERON_PROJECT_ROOT/vendor" vendor
```

It fails if the destination exists or is on another volume.
