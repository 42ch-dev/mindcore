# Storage compatibility

`MindStore::open` owns one SQLite file and one embedded migration set
(`crates/mindcore-sqlite/migrations/`, compiled in by `sqlx::migrate!`). This page is the contract
those files are held to from the first published release onward, and the matrix of databases `open`
accepts.

## Published set

The published set is `tooling/migrations/migrations.lock.json` as it stands at the newest
`migrations-v*` marker: an ordered array of `{ "file", "sha256" }` entries naming every migration
file that has reached the registry. `release.yml` pushes that marker once `mindcore-sqlite` is
uploaded, which happens before the full cohort finishes, so the marker — not the later `v<version>`
tag — records what consumers have. Only for history before any marker existed does the newest stable
`v*` release stand in.

A prerelease tag is not publication: a prerelease never uploads, so the lock at a `v*` tag with a
`-` suffix can list appended files that no registry version contains. The working tree's lock is the
same file and may also list files that no release has published. A file is published when a release
uploads `mindcore-sqlite` with the entry in its lock; the `migrations-v*` marker records that upload,
and history before any marker uses the newest stable `v*` release as the published baseline.
Published files are immutable.

## What `open` accepts

`open` runs the embedded migrator, which compares the embedded set with the rows in the database's
`_sqlx_migrations` table. There is no other compatibility path.

| Applied state, relative to the embedded set | Result |
| --- | --- |
| Applied set exactly the embedded one: every embedded version applied, every checksum equal | Accepted; the database reopens with its records. |
| Prefix: an earlier release's set, later files pending | Accepted; the pending files are applied in order. |
| Superset: an applied version the embedded set does not contain | Refused with SQLx `VersionMissing(<version>)`. |
| Subset with a gap: the schema is present but a recorded version is not | Refused with SQLx `ExecuteMigration` — the pending file reruns against tables it already created. |
| Divergent: an applied version is embedded but its SQL changed | Refused with SQLx `VersionMismatch(<version>)` (checksum mismatch). |

At the historical `0.1.0` release the embedded set was the single `0001_init.sql`, so `open` ran it
and created a database that already had that schema and recorded `{1}` in `_sqlx_migrations`. It
accepted a database recorded as exactly `{1}`; any other recorded row set was refused, and with no
later file there was nothing to append either.

Later releases only append, so a database recorded at the set of release *N* opens under release
*N* and under every later release — the appended files are pending there and the migrator applies
them in order. This is the only forward movement. It does not open under an earlier release (its row
set is a superset there), and it does not open under any release that rewrote or removed a file it
applied. `open` never repairs, downgrades or interprets a database: the only outcomes are "reopen",
"append the pending files", and "refused with one of the errors above".

A `VersionMissing` or `VersionMismatch` refusal is not recoverable in place. Neither is a busy,
locked, unreadable or permission-denied database — those are retried after the cause is fixed, and
are not migration mismatches.

## Rules for the migration set

1. A file in the published baseline's lock is immutable: its bytes may not change, because SQLx
   records a checksum of each applied file, and any edit makes every database that applied it
   unopenable. The baseline is the newest `migrations-v*` marker, or the newest stable `v*` release
   for history before any marker existed. Before the baseline includes the file, a change to the
   file and its hash is visible to review, not to the script.
2. A schema change appends a new file named `NNNN_<description>.sql`, where `NNNN` is greater than
   every locked prefix. It never edits, renames, splits or deletes a file a published set shipped in
   its lock, and never backfills a lower number.
3. Appending is the only way a database reaches a new schema: the appended file runs on an existing
   database and must be written to apply on top of the published schema, not to recreate it.
4. A lock entry is what a change adds; it makes the file's bytes part of that change's review. An
   ordinary change may add the entry by hand in the same change, otherwise `--write-lock` adds every
   migration present when the release branch is cut; a migration that lands later must already carry
   its lock entry, or the merge-time gate fails when completing the lock would change it. A file is
   published when a release uploads `mindcore-sqlite` with the entry in its lock — the
   `migrations-v*` marker records the upload, and the historical stable `v*` fallback covers history
   before any marker — and rule 1's immutability and the baseline comparison apply to that published
   baseline: before a file is part of it, a change to the file and its hash is visible to review,
   not to the script. A published file's lock entry is never rewritten afterwards.

## Enforcement

`node tooling/migrations/check.mjs` (run with no arguments, from any directory) reads the lock and
the migrations directory and fails when:

- a locked file is missing;
- a locked file's `sha256` differs from the lock;
- a `NNNN_*.sql` file is present but unlocked and its prefix does not come after every locked
  prefix;
- a `*.sql` file is present that is not a `NNNN_*.sql` name — SQLx would run shorter prefixes,
  but this contract requires exactly four digits, so the file is reported, not skipped.

The comparison runs against two locks: the working tree's and the lock shipped at the baseline
`migrations-v*` marker, falling back to the newest stable `v*` release only for history before that
marker existed. The baseline comparison is what closes the remaining hole — editing a published
migration and bumping its lock hash in the same change still fails, because the lock that shipped at
the published baseline records the shipped bytes.

An unlocked file with a greater prefix is an append and passes; once its lock entry lands, its bytes
are reviewed; the release that uploads `mindcore-sqlite` publishes the file, recorded by its
`migrations-v*` marker. The script prints the locked set, the present set and the
appended-but-unlocked files, reports every violation it found, and exits non-zero if there was any.

The release dispatch runs `node tooling/migrations/check.mjs --write-lock` when it cuts the release
branch: it performs every check above first, and rewrites the lock to every present migration only if
all of them pass. A migration merged after the branch is cut is not in that lock, so the merge-time
gate fails when the merge commit still lacks its lock entry — completing the lock would change it —
instead of tagging it. A failed check never rewrites the lock — the run exits non-zero and
`migrations.lock.json` keeps its previous contents.

Appending to the lock by hand is deliberate for ordinary changes: it makes a migration's lock entry a
reviewed change rather than a side effect of adding a file, so the release that publishes the file
rests on reviewed bytes. `--write-lock` is only the release-time fold of migrations already merged
and reviewed, and a second run on an unchanged tree is a no-op.

## Version 0.1.0 (historical)

`0.1.0` is the first release, so its published set was the single `0001_init.sql` at that tag — the
`v0.1.0` lock, before any `migrations-v*` marker existed — and this page's matrix starts there. That
historical statement is not the current working lock: `tooling/migrations/migrations.lock.json` has
since appended `0002` through `0020`. The `v0.2.0-alpha.1` tag carries all twenty in its lock, but
that prerelease never uploaded, so those nineteen are published only when a release uploads
`mindcore-sqlite` with their lock entries, recorded by its `migrations-v*` marker.

- There is no data-movement path. Nothing reads a database produced by another product, by a
  fork's schema, or by a pre-release checkout of this repository and converts it. A database from a
  pre-release checkout is not an accepted applied set: if its `0001_init.sql` differs from the
  locked one, `open` refuses it with `VersionMismatch(1)` and the file must be recreated (move it
  aside first if the records matter to you).
- There is no upgrade tool, no downgrade, no rewriting of the schema and no compatibility shim. Forward
  movement happens only by the migrator applying appended files, and only from a published set.
- A store that refuses to open is not converted; the supported recovery is to recreate the
  database, which loses its records.
