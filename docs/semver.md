# SemVer & Storage Compatibility Policy

`mindcore` follows the versioning policy defined here. This document is the single source of truth
for how version numbers move; storage compatibility is defined by
[Storage compatibility](storage-compatibility.md). The static rules below and the API diff are
machine-checked by
`tooling/semver/check.mjs`. CI runs its static rules only (`--static`) on every
push and pull request; the API diff runs in `release.yml`'s read-only
`semver-gate` job, before `bind` creates the version's intent tag and the first
crate uploads. The dependency-follow rules and the choice
between a minor and a patch bump are reviewed with the release PR; the checkers
do not classify a change for you.

## Publish scope

Six crates are public and published to crates.io in dependency order; three
stay private and `cargo publish` refuses them.

| Crate                | Published to crates.io |
| -------------------- | ---------------------- |
| `mindcore-base`      | yes — public API       |
| `mindcore-spi`       | yes — public API       |
| `mindcore-sqlite`    | yes — public API       |
| `mindcore-runtime`   | yes — public API       |
| `mindcore-nshm`      | yes — public API       |
| `mindcore-cli`       | yes — public API       |
| `mindcore-daemon`    | no — `publish = false` |
| `mindcore-reference` | no — `publish = false` |
| `mindcore-consumer-tests` | no — `publish = false` |

The registry order is the table's order: each public crate pins the registry
version of the crates it actually depends on, so publishing them in topological
order lets crates.io resolve every upload. The order is not a claim that every
crate depends on every earlier one.

## Cargo features

The knowledge, SPOKE and deliberation layers are additive Cargo features of
`mindcore-runtime`, not separate crates. `mindcore-sqlite`, `mindcore-spi` and
`mindcore-nshm` carry their own feature switches; each crate's `Cargo.toml` is
the declaration of its feature set and default features. Feature names, their
implication chains and each publishable crate's default feature set are part of
the published contract:

- Adding a feature or an additive implication is backwards-compatible, but it
  adds public API surface, so it lands on a minor bump under the pre-stable
  rules.
- Removing or renaming a feature, or changing a default feature set so a host
  that relies on the default closure loses a module or links a new transport,
  is a breaking change and lands on a minor bump while pre-stable.
- The private `test-scoring` probe of `mindcore-spi` and the `test-gates` seams
  of `mindcore-runtime` and `mindcore-sqlite` are test-only and are never part of
  a host's feature contract; `tooling/semver/check.mjs` rejects `test-scoring`
  in `mindcore-spi`.

## Pre-stable rules

While the workspace is pre-stable:

- A **minor** bump is the breaking-change release: API removals,
  signature changes and storage-format changes land only on minor bumps.
- A **patch** bump carries fixes only — no API or storage-format changes.
- `cargo semver-checks` encodes this convention by treating the
  minor position as the major compatibility position before stability.

## Dependency-follow rules

- **SPOKE follow rule** — `spoke-schemas` and `spoke-operations` are part of
  the published crates' API surface, and so is `spoke-connect`:
  `mindcore-runtime`'s serving surface is assembled from its
  `RemoteServePorts` and `ConnectResponder` types. None of the three is ours
  to publish. All three follow the dependency requirements declared in the root `Cargo.toml`;
  `Cargo.lock` remains the build pin for every checkout, CI run and `cargo publish --dry-run`.
  A `spoke-*` **minor** bump forces a mindcore **minor** bump; a
  `spoke-*` **patch** bump may ship as a mindcore **patch**.
- **sqlx major rule** — `sqlx` types remain public through
  `StoreError::Sqlx(sqlx::Error)`, even though the store now owns a connection handle rather than
  exposing a pool. A sqlx **major** bump is therefore a breaking change for consumers and forces a
  mindcore breaking-release bump while pre-stable — it must land on a minor bump, never a patch.

## Storage compatibility

Storage compatibility has one contract page:
[Storage compatibility](storage-compatibility.md). It defines the append-only migration set,
published-set lock, typed schema refusals and recovery boundaries. This page defines version-number
policy; a storage-format change still follows the pre-stable breaking-release rule above.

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
(`mindcore-daemon`, `mindcore-reference`, `mindcore-consumer-tests`) is never packaged,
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
