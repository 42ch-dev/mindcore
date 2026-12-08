# SemVer & Storage Compatibility Policy

`mindcore` follows SemVer 2.0. This document is the single source of truth for
how version numbers move and what storage compatibility is guaranteed. The
static rules below and the API diff are machine-checked by
`tooling/semver/check.mjs`. CI runs its static rules only (`--static`) on every
push and pull request; the API diff runs in `release.yml`'s read-only
`semver-gate` job, before `bind` creates the version's intent tag and the first
crate uploads. The dependency-follow rules and the choice
between a minor and a patch bump are reviewed with the release PR; the checkers
do not classify a change for you.

## Publish scope

Six crates are public and published to crates.io in dependency order; four
stay private and `cargo publish` refuses them.

| Crate                | Published to crates.io |
| -------------------- | ---------------------- |
| `mindcore-base`      | yes — public API       |
| `mindcore-spi`       | yes — public API       |
| `mindcore-sqlite`    | yes — public API       |
| `mindcore-knowledge` | yes — public API       |
| `mindcore-spoke`     | yes — public API       |
| `mindcore-runtime`   | yes — public API       |
| `mindcore-daemon`    | no — `publish = false` |
| `mindcore-binding`   | no — `publish = false` |
| `mindcore-reference` | no — `publish = false` |
| `mindcore-consumer-tests` | no — `publish = false` |

The registry order is the table's order: each public crate pins the registry
version of the crates it actually depends on, so publishing them in topological
order lets crates.io resolve every upload. The order is not a claim that every
crate depends on every earlier one.

## Pre-1.0 rules

While the workspace version is `0.x.y`:

- A **minor** bump (`0.x.0`) is the breaking-change release: API removals,
  signature changes and storage-format changes land only on minor bumps.
- A **patch** bump (`0.x.y`) carries fixes only — no API or storage-format
  changes.
- `cargo semver-checks` already encodes this convention: pre-1.0 it treats the
  minor position as the SemVer "major" position.

## Dependency-follow rules

- **SPOKE follow rule** — `spoke-schemas` and `spoke-operations` are part of
  the published crates' API surface, and so is `spoke-connect`:
  `mindcore-runtime`'s serving surface is assembled from its
  `RemoteServePorts` and `ConnectResponder` types. None of the three is ours
  to publish. All three are
  declared at the `0.20` minor line (`>=0.20.0, <0.21.0`) and follow the same
  version policy. `Cargo.lock` remains the build pin: it fixes the exact
  `0.20.x` version every checkout, CI run and `cargo publish --dry-run` builds
  against. A `spoke-*` **minor** bump forces a mindcore **minor** bump; a
  `spoke-*` **patch** bump may ship as a mindcore **patch**.
- **sqlx major rule** — `sqlx` types are public: `MindStore::pool()` hands
  callers a `sqlx::SqlitePool`. A sqlx **major** bump is therefore a breaking
  change for consumers and forces a mindcore major-level bump even while
  pre-1.0 — it must land on a minor bump, never a patch.

## Storage compatibility

`mindcore-sqlite` embeds its schema from `crates/mindcore-sqlite/migrations/`
via `sqlx::migrate!`.

- **Published migration files are immutable.** Once a release ships a migration
  file, its bytes never change; a checksum mismatch makes `sqlx` refuse an
  existing database.
- **New schema is append-only.** Changes arrive as new migration files with
  increasing version prefixes; shipped files are never edited or reordered.
- **`open` refuses an unknown applied set.** `MindStore::open` declines a
  database whose applied migrations no longer match the embedded set (sqlx's
  `VersionMissing`, or a checksum mismatch) rather than guessing an upgrade
  path.
- **First upload, then immutable.** The first upload to crates.io closed the
  pre-release window: its migration set is the published one and the rules
  above hold from there. A prerelease is Git-only and never uploads, but the
  merged release pull request still runs `tooling/migrations/check.mjs` before
  the workflow can tag its merge commit — the release PR writes the lock and
  the migration-lock gate fails when the lock does not cover every migration in
  that commit — so a tagged prerelease carries the locked set recorded by the
  tag without claiming a registry version. A prerelease does not move the
  *API* baseline: that baseline is the latest stable `v*` tag, so an alpha
  claims no compatible API.

`tooling/migrations/check.mjs` guards this policy in CI. It compares against the newest
`migrations-v*` tag — created when `mindcore-sqlite` is uploaded, which is the point the set reached
consumers — and falls back to the newest stable `v*` release for history before that tag existed.
The release dispatch runs it with `--write-lock` when it cuts the release branch;
`release.yml`'s `semver-gate` runs the same command on the merge commit before the tag and fails if
completing the lock would change it, which catches a migration merged after the branch was cut whose
lock entry the merge commit still lacks. That gate runs after
`prepare`'s intent reconciliation and before the first upload; binding the version (`bind`) follows
the gate and precedes every upload, so a rejected gate leaves neither a `release-v<version>` intent
nor a stable tag — though the reconciliation may already have backfilled an older
`migrations-v<version>`. A missing `mindcore-sqlite@<version>` (a 404) reports that one crate only —
never that the rest of the cohort is absent.

## Machine enforcement

`node tooling/semver/check.mjs` fails the build when:

- a publishable crate still declares `publish = false`;
- an internal `path` dependency in a publishable crate's packaged dependency
  tables (`[dependencies]`, `[build-dependencies]`, and their `target.*`
  variants) lacks `version`, including one inherited from
  `[workspace.dependencies]` (it could not resolve on crates.io; path
  dev-dependencies are exempt because cargo drops them);
- `mindcore-spi` declares the `test-scoring` feature — a test-only probe that
  must never ship;
- `[workspace.package] version` is not valid SemVer.

Every static rule above applies to the six public crates. A private crate
(`mindcore-daemon`, `mindcore-binding`, `mindcore-reference`, `mindcore-consumer-tests`) is never packaged,
so its `publish = false` and a versionless internal `path` dependency are both
legal there.

Once a stable `v*` tag exists it additionally runs
`cargo semver-checks check-release -p <crate> --baseline-rev <tag>` for each
publishable crate. The baseline is the newest stable `v*` tag — on a tag
commit, the previous stable release reachable from its parent. A prerelease tag
never qualifies: it is Git-only, claims no registry version, and would otherwise
be compared against as if it had shipped one. A crate the baseline kept private
(`publish = false`, or absent from that tree) is skipped too: that release never
shipped it, so it owes no compatible API until its first upload. The API diff
fails the build only on a release tag commit (when the tag itself must carry a
compatible API), unless `--blocking` is passed: the flag forces the diff to
block everywhere, which is how `release.yml`'s `semver-gate` job checks the
merged release PR before `finalize` creates the tag. A partial upload is not a
baseline either: a version whose cohort never completed has no `v<version>` tag,
so nothing diffs against what it did upload — that compatibility is reviewed,
not enforced. Off a tag commit without
the flag, violations are reported as non-blocking warnings, so a breaking
change can land on `main` and be enforced by a release PR's version bump. CI
passes `--static` and never runs the diff: it builds rustdoc JSON for the
current and the baseline tree of every published crate, and its verdict there
is a warning the release gate would repeat anyway. A
shallow clone that hides every `v*` tag is an error — fetch the tags and their
history (`actions/checkout: fetch-depth: 0`) — not a pass. No stable `v*` tag
— a fresh repository, or one whose history holds only prerelease tags — prints
`no baseline tag; API diff check skipped` and passes, as does a release tag with
no previous stable `v*` tag, the first release: there is no predecessor to
compare against, so the API diff does not run (rather than
comparing the tag against itself), and `tooling/migrations/check.mjs` treats
the working tree as the first published set.

`semver-gate` skips the SemVer check (`tooling/semver/check.mjs`, API diff
included) for a prerelease version (one with a `-` suffix): a prerelease is
tagged and released from Git but never uploads, so it claims no registry version
and owes no compatible API to one. The migration-lock gate
(`tooling/migrations/check.mjs`) still runs on the merged release pull request
before the tag, because the tag records the locked set. Stable releases run
both.
