# SemVer and storage compatibility policy

`mindcore` follows the versioning policy on this page. This document is the single source of truth for how version numbers move. Storage compatibility is defined in [Storage compatibility](storage-compatibility.md).

`tooling/semver/check.mjs` checks the static rules and the API diff. CI runs the static rules only (`--static`) on every push and pull request. The API diff runs in `release.yml`'s read-only `semver-gate` job, before `bind` creates the version's intent tag and the first crate uploads. Reviewers check the dependency-follow rules and the choice between a minor and a patch bump on the release pull request. The checkers do not classify changes for you.

## Publish scope

Six crates are public and publish to crates.io in dependency order. Three private crates under `crates/` (plus the app-owned `mind-viewer-folder-source` workspace member under `apps/mind-viewer/ext/folder-source`, also `publish = false`) stay private, and `cargo publish` refuses them.

| Crate | Published to crates.io |
| --- | --- |
| `mindcore-base` | yes, public API |
| `mindcore-spi` | yes, public API |
| `mindcore-sqlite` | yes, public API |
| `mindcore-runtime` | yes, public API |
| `mindcore-nshm` | yes, public API |
| `mindcore-cli` | yes, public API |
| `mindcore-daemon` | no, `publish = false` |
| `mindcore-reference` | no, `publish = false` |
| `mindcore-consumer-tests` | no, `publish = false` |

Publishing follows the table's topological order. Each public crate pins the registry version of the crates it depends on, so this order lets crates.io resolve every upload. The order does not claim that every crate depends on every earlier crate.

## Cargo features

The knowledge, SPOKE, and deliberation layers are additive Cargo features of `mindcore-runtime`, not separate crates. `mindcore-sqlite`, `mindcore-spi`, and `mindcore-nshm` define their own feature switches. Each crate's `Cargo.toml` declares its feature set and default features.

Feature names, implication chains, and each publishable crate's default feature set are part of the published contract:

- Adding a feature or an additive implication is backwards-compatible. It adds public API, so it lands on a minor bump under pre-stable rules.
- Removing or renaming a feature is a breaking change and lands on a minor bump while pre-stable. Changing a default feature set so a host using the default closure loses a module or links a new transport is also a breaking change.
- The `test-scoring` probe in `mindcore-spi` and the `test-gates` hooks in `mindcore-runtime` and `mindcore-sqlite` are test-only. They are not part of a host's feature contract. `tooling/semver/check.mjs` rejects `test-scoring` in `mindcore-spi`.

## Pre-stable rules

While the workspace is pre-stable, these rules apply:

- A **minor** bump is the breaking-change release. API removals, signature changes, and storage-format changes land only on minor bumps.
- A **patch** bump carries fixes only. It contains no API or storage-format changes.
- `cargo semver-checks` treats the minor position as the major compatibility position before stability.

## Dependency-follow rules

Two upstream dependency rules govern version bumps:

- **SPOKE follow rule.** `spoke-schemas`, `spoke-operations`, and `spoke-connect` are part of the published crates' public API. `mindcore-runtime` builds its serving API from `spoke-connect`'s `RemoteServePorts` and `ConnectResponder` types. Mindcore does not publish these three crates. All three follow the dependency requirements in the root `Cargo.toml`. `Cargo.lock` pins the build for every checkout, CI run, and `cargo publish --dry-run`. A `spoke-*` minor bump forces a mindcore minor bump. A `spoke-*` patch bump may ship as a mindcore patch.
- **sqlx major rule.** `sqlx` types stay public through `StoreError::Sqlx(sqlx::Error)`, even though the store owns a connection handle instead of exposing a pool. A `sqlx` major bump is a breaking change for consumers. While pre-stable, it must land on a minor bump, never a patch.

## Storage compatibility

[Storage compatibility](storage-compatibility.md) is the single contract page for storage compatibility. It defines the append-only migration set, published-set lock, typed schema refusals, and recovery boundaries. This page defines version-number policy. A storage-format change follows the pre-stable breaking-release rule.

## Machine enforcement

`node tooling/semver/check.mjs` fails the build when any of these conditions holds:

- A publishable crate sets `publish` to a value other than unset, `true`, or `["crates-io"]` (for example, `publish = false`).
- An internal `path` dependency in a publishable crate's packaged dependency tables lacks `version`. Packaged tables are `[dependencies]`, `[build-dependencies]`, and their `target.*` variants. This check includes dependencies inherited from `[workspace.dependencies]`, because Cargo cannot resolve them on crates.io. Path `dev-dependencies` are exempt because Cargo drops them when packaging.
- `mindcore-spi` declares the `test-scoring` feature. It is a test-only probe and must not ship.
- `[workspace.package] version` is not valid SemVer.

Every static rule applies to the six public crates. The three private crates under `crates/` (`mindcore-daemon`, `mindcore-reference`, and `mindcore-consumer-tests`) plus the app-owned `mind-viewer-folder-source` workspace member under `apps/mind-viewer/ext/folder-source` are never packaged. Both `publish = false` and versionless internal `path` dependencies are legal in private crates.

### API diff checks

Once a stable `v*` tag exists, `node tooling/semver/check.mjs` runs `cargo semver-checks check-release -p <crate> --baseline-rev <tag>` for each publishable crate.

These baseline rules apply:

- The baseline is the newest stable `v*` tag. On a tag commit, it is the previous stable release reachable from its parent.
- A prerelease tag never qualifies as a baseline. It is Git-only and claims no registry version.
- A crate that the baseline kept private (`publish = false` or absent from that tree) is skipped until its first upload.
- A partial upload is not a baseline. A version whose cohort did not complete has no `v<version>` tag, so no automated diff compares against it. Reviewers check that compatibility manually.

These blocking and clone rules apply:

- Without `--blocking`, the API diff fails the build only on a release tag commit. Off a tag commit, violations appear as non-blocking warnings. A breaking change can then land on `main` and be enforced by a release pull request's version bump.
- With `--blocking`, the API diff fails anywhere. `release.yml`'s `semver-gate` job passes `--blocking` to check the merged release pull request before `finalize` creates the tag.
- CI passes `--static` and never runs the diff. Running the diff builds rustdoc JSON for the current and baseline trees of every published crate, and its off-tag verdict repeats the release gate warning.
- A shallow clone that hides every `v*` tag fails with an error instead of passing. Fetch the tags and their history (`actions/checkout` with `fetch-depth: 0`).
- When no stable `v*` tag exists (in a fresh repository, or when history holds only prerelease tags), the script prints `no baseline tag; API diff check skipped` and passes.
- A release tag with no previous stable `v*` tag is the first release. The API diff does not run against itself. `tooling/migrations/check.mjs` treats the working tree as the first published set.

### Prerelease gate behavior

`semver-gate` skips `tooling/semver/check.mjs` (including the API diff) for a prerelease version (one with a `-` suffix). A prerelease is tagged and released from Git, never uploads to crates.io, claims no registry version, and owes no compatible API to a registry version.

The migration-lock gate (`tooling/migrations/check.mjs`) still runs on the merged release pull request before tagging, because the tag records the locked set. Stable releases run both gates.
