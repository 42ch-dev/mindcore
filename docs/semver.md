# SemVer and storage compatibility policy

`mindcore` follows the versioning policy on this page. This document is the single source of truth for how version numbers move. Storage compatibility is defined in [Storage compatibility](storage-compatibility.md).

`tooling/semver/check.mjs` checks the static rules and the API diff. CI runs the static rules only (`--static`) on every push and pull request. The release workflow runs the static rules and the migration-lock check for every release (stable and prerelease), and runs the API diff only for stable releases whose version bump still owes a compatible API, before `bind` creates the version's intent tag and the first crate uploads. Reviewers check the dependency-follow rules and the choice between a minor and a patch bump on the release pull request. The checkers do not classify changes for you.

## Publish scope

`PUBLISHABLE` in `tooling/semver/check.mjs` lists the crates that publish to crates.io, and each crate's `Cargo.toml` declares whether it sets `publish = false`.

Publishing follows the topological order of `PUBLISHABLE`. Each public crate pins the registry version of the crates it depends on, so this order lets crates.io resolve every upload. The order does not claim that every crate depends on every earlier crate.

`mindcore-embed` and `mindcore-embed-nshm` are outer adapter crates in `PUBLISHABLE` and follow its topological order. No core crate depends on either one, so core dependency closures keep HTTP and TLS transports out. `mindcore-embed` builds the canonical shared `EmbeddingIdentity` (provider, model, model version, and dimension, with no host application name), so consumers share one SQLite vector partition only when all four values match.

Entry-point crates are the supported surface for hosts. Their internal foundation crates publish alongside them because crates.io requires transitive dependencies in a public dependency graph to publish with the entry-point crates. Private crates under `crates/` and app-owned Native Shell module crates under `apps/mind-viewer/ext/` set `publish = false` and refuse `cargo publish`. They build only from a checkout as delivery tools, viewer extensions, and internal test crates, not as supported public APIs.

Machine configuration owns version authority. `Cargo.toml` declares dependency ranges, `Cargo.lock` records resolved versions, [release tags](https://github.com/42ch-dev/mindcore/tags) carry published identities, and `tooling/semver/check.mjs` checks the policy.

## Cargo features

The knowledge, SPOKE, and deliberation layers are additive Cargo features of `mindcore-runtime`, not separate crates. `mindcore-sqlite`, `mindcore-spi`, `mindcore-nshm`, `mindcore-embed`, and `mindcore-cli` define their own feature switches. Each crate's `Cargo.toml` declares its feature set and default features.

`mindcore-runtime` defaults to `default = ["spoke", "deliberation"]`, which includes the `Mind` facade, the SPOKE protocol adapter, and the reasoner-driven settlement path with no transport. Set `default-features = false` to select a narrower or serving build:

| Selection | What it compiles |
| --- | --- |
| `features = ["knowledge"]` | Document grammar, compiler, and bare-Git store only. No SQLite and no SPOKE protocol adapter. |
| `features = ["spoke"]` | `knowledge` plus the `Mind` facade, the SPOKE protocol adapter, and the in-process entry points. Transport-free. |
| `features = ["deliberation"]` | The reasoner-driven settlement path (`Mind::deliberate`). Enables `spoke` and forwards `mindcore-spi/deliberation`. |
| `features = ["serving"]` | The Connect serving API. Enables `deliberation`, `spoke`, and `mindcore-sqlite/serving`, and adds `spoke-connect` with its remote adapter plus `tokio-completion`. |

`tokio-completion` is the host-selected async executor adapter and stays off by default. `mindcore-sqlite` also defines `serving` (which adds `spoke-connect`) and `test-gates`. `mindcore-spi` enables `deliberation` by default and turns it off with `default-features = false`.

`mindcore-nshm` sets `default = []`. It depends on `mindcore-runtime` with `default-features = false, features = ["spoke"]`, so its default closure links no transport and does not pull `mindcore-runtime/deliberation`. The default build is not persistence-only: it exports the pull-based absorb Reasoner bridge `handle.absorbStep` and `handle.absorbAnswer`. Its `deliberation` feature forwards `mindcore-runtime/deliberation` and adds `handle.deliberate`, `handle.deliberateStep`, and `handle.deliberateAnswer` with their DTOs, and gates the Rust-only `MindcoreClient::set_providers` seam. Neither selection adds a transport or HTTP client. The separate crate `mindcore-embed-nshm` defines no Cargo features of its own.

`mindcore-embed` is the embedding adapter and canonical identity crate. `mindcore-embed-nshm` registers the Native Shell module `"mindcore-embed"` on top of `mindcore-embed`, `mindcore-nshm`, and `mindcore-spi`. `mindcore-embed` exposes additive Cargo features:

- `http` (default) exposes `HttpEmbedder`, a blocking OpenAI-compatible client over `ureq` with rustls TLS.
- `local-discover` (default, implies `http`) exposes explicit opt-in, loopback-only `discover_local()` for Ollama and LM Studio.
- `local-embedded` (off by default) exposes the `LocalEmbedder` extension trait without adding an ML dependency to the default build.

`mindcore-cli` sets `default = []` and exposes two opt-in Cargo features:

- `deliberation` forwards `mindcore-runtime/deliberation` and compiles the `deliberate` subcommand and `mind_deliberate` MCP tool, which still require an installed `Reasoner` at runtime. It adds no transport or HTTP client, and the binary stays network-free.
- `embed` enables the optional `mindcore-embed` dependency with `default-features = false, features = ["http"]`, so it adds the HTTP `HttpEmbedder` without `mindcore-embed`'s default `local-discover` feature. It compiles non-credential `--embed-endpoint` and `--embed-model` flags (and `MINDCORE_EMBED_ENDPOINT` and `MINDCORE_EMBED_MODEL`), the admin `reindex` command, and the admin `mind_reindex_vectors` MCP tool. `embed` is not in `default`: a default `mindcore-cli` build links no HTTP client and stays network-free, and `embed` itself accepts no API key or credential.

Feature names, implication chains, and each publishable crate's default feature set are part of the published contract:

- Adding, removing, or renaming a feature and changing a default feature set are contract changes that land on a minor bump under pre-stable rules and never on a patch. Removing a feature, renaming a feature, and changing defaults are breaking under those pre-stable rules, including any default change that drops a module a default host links or links a new transport or HTTP client. An additive implication also lands on a minor bump while pre-stable.
- The `test-scoring` probe in `mindcore-spi` and the `test-gates` hooks in `mindcore-runtime` and `mindcore-sqlite` are test-only. They are excluded from a host's feature contract and are never part of a publishable feature guarantee. `tooling/semver/check.mjs` rejects `test-scoring` in `mindcore-spi`.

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

Every static rule applies to the crates listed in `PUBLISHABLE` in `tooling/semver/check.mjs`. Private crates under `crates/` and app-owned module crates under `apps/mind-viewer/ext/` are never packaged. Both `publish = false` and versionless internal `path` dependencies are legal in private crates.

### API diff checks

Once a stable `v*` tag exists, `node tooling/semver/check.mjs` runs `cargo semver-checks check-release -p <crate> --baseline-rev <tag>` for each publishable crate that owes a compatible API.

These baseline rules apply:

- The baseline is the newest stable `v*` tag. On a tag commit, it is the previous stable release reachable from its parent.
- A prerelease tag never qualifies as a baseline. It is Git-only and claims no registry version.
- A crate that the baseline kept private (`publish = false` or absent from that tree) is skipped until its first upload.
- A partial upload is not a baseline. A version whose cohort did not complete has no `v<version>` tag, so no automated diff compares against it. Reviewers check that compatibility manually.

Strategy B — breaking-permitted bumps and changed-crate selection:

- A major bump, or a pre-stable minor bump (the breaking release while the workspace is pre-stable), permits breaking changes under the pre-stable rules above. `check.mjs` skips `cargo semver-checks` cleanly for those bumps and still runs the static manifest rules.
- A patch bump within the same minor line, or a minor or patch bump after stability, still owes a compatible API. For those bumps, `selectSemverCrates` selects only publishable crates whose own files or transitive workspace or lockfile dependencies changed since the baseline tag. Version-only release churn (the workspace version, internal dependency pins and workspace package entries in `Cargo.lock`) is normalized away. Any ambiguity — a Git failure, an unreadable manifest, an unknown root path, a workspace-configuration change or an external lockfile change — fails closed to every publishable crate.
- `--crate <name>` restricts a run to the named publishable crates, and `--list-crates` prints the fail-closed changed-crate selection as a JSON array. The release workflow plans the selection once, then runs `--blocking --crate <crate>` per selected crate in parallel behind the `semver-gate` aggregate.

These blocking and clone rules apply:

- Without `--blocking`, the API diff fails the build only on a release tag commit. Off a tag commit, violations appear as non-blocking warnings. A breaking change can then land on `main` and be enforced by a release pull request's version bump.
- With `--blocking`, the API diff fails anywhere. `release.yml`'s `semver-crate` matrix passes `--blocking` per changed crate to check the merged release pull request before `semver-gate` lets `bind` create the intent tag and `finalize` create the release tag.
- CI passes `--static` and never runs the diff. Running the diff builds rustdoc JSON for the current and baseline trees of every published crate, and its off-tag verdict repeats the release gate warning.
- A shallow clone that hides every `v*` tag fails with an error instead of passing. Fetch the tags and their history (`actions/checkout` with `fetch-depth: 0`).
- When no stable `v*` tag exists (in a fresh repository, or when history holds only prerelease tags), the script prints `no baseline tag; API diff check skipped` and passes.
- A release tag with no previous stable `v*` tag is the first release. The API diff does not run against itself. `tooling/migrations/check.mjs` treats the working tree as the first published set.

### Prerelease gate behavior

For a prerelease version (one with a `-` suffix), the release gate runs only `semver-static` (`tooling/semver/check.mjs --static`) and the migration-lock check. The stable-only API diff jobs (`semver-plan`, `semver-crate`) and `nsh-compat-gate` stay skipped, and the `semver-gate` aggregator accepts their skips only when the static gate succeeded. A prerelease is tagged and released from Git, never uploads to crates.io, claims no registry version, and owes no compatible API to a registry version.

The migration-lock gate (`tooling/migrations/check.mjs`) still runs on the merged release pull request before tagging, because the tag records the locked set. Stable releases run both gates.
