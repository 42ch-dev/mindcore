# Release to crates.io

Releases run through two workflows, `.github/workflows/new-release.yml` and `.github/workflows/release.yml`.

1. Dispatch `new-release.yml` (`workflow_dispatch`).
   It bumps the workspace version, updates internal dependency pins, refreshes the Native Shell API compatibility record with the pinned Rust toolchain, pinned `nsh` CLI, and Cargo cache, renders the changelog section, and opens a pull request labelled `release`.
   This is the only release path, including same-core prereleases prepared by an agent.
   See [Anticipated versions and agent prereleases](#anticipated-versions-and-agent-prereleases).
2. Review and merge that pull request with the `release` label.
3. Wait for `release.yml` to run on the merge commit.
   `prepare` resolves the version, validates the `CHANGELOG.md` section, and reconciles earlier release intents.
   The release gate is split into parallel read-only jobs behind the `semver-gate` aggregate:
   `semver-static` runs the static manifest rules and the migration-lock check for every release (stable and prerelease);
   `semver-plan` and the parallel `semver-crate` matrix run the API diff for stable releases on a compatible-version bump, checking only the publishable crates whose files or transitive dependencies changed since the baseline tag (Strategy B skips the diff cleanly on a breaking-permitted major or pre-stable minor bump);
   `nsh-compat-gate` runs the Native Shell API compatibility record check for stable releases only.
   `bind` creates the `release-v<version>` intent tag on that merge commit only after `semver-gate` passes.
   If the gate rejects the commit, no current-version intent tag and no stable tag are created, though reconciliation may already have backfilled an older migration marker.
   The verify and publish chain in `.github/workflows/release.yml` uploads the publishable cohort in dependency order, and `tag-sqlite` marks the published migration set right after the SQLite upload.
   Only after the whole cohort publishes does `finalize` verify the source binding, create the annotated `v<version>` tag on the merge commit, and create the GitHub Release from that version's changelog section.

`semver-static`, `semver-plan`, `semver-crate`, `nsh-compat-gate` and the `semver-gate` aggregate run with `contents: read`, no `id-token`, and check out the merge commit without persisted Git credentials.
`cargo semver-checks` builds dependencies, and their build scripts must never run with a token that can write repository refs.
`semver-crate` restores the main-saved lint Rust cache read-only, and `nsh-compat-gate` and the verify jobs restore the main-saved Native Shell Cargo registry/git cache without writing any cache entry.

## Refresh and gate Native Shell API compatibility

`tooling/release/refresh-nsh-api.mjs` owns the `nsh-api/` compatibility ledger for every crate in `PUBLISHABLE` that carries `crates/<crate>/nsh-api/`.

`new-release.yml` installs the pinned Rust toolchain, restores the Cargo registry cache, and installs the pinned `nsh` archive (version and SHA-256 from `NSH_VERSION` and `NSH_ARCHIVE_SHA256` in `.github/workflows/ci.yml`) before it opens a release pull request.
`new-release.yml` strips the persisted checkout credential before the refresh because the refresh builds the nshm, and authenticates only the `Push release branch` step.
Right after `bump-version.mjs` it runs `refresh-nsh-api.mjs`, which for each discovered crate:

1. Finds the baseline with `baselineTag` in `tooling/git/baseline.mjs`: the newest stable `v*` tag. Prerelease tags are Git-only and never a baseline.
2. Restores `<crate>/nsh-api/since.txt` from that tag byte for byte. When there is no stable baseline tag, or the crate directory did not exist at the baseline, it removes a provisional `since.txt` so `record` starts the ledger at the current version. A Git lookup failure, or an existing crate at the baseline without `since.txt`, fails the job.
3. Runs `nsh compat record <crate>` with `SQLX_OFFLINE=true`, stamps new entries with the crate's current version, and removes the stray `<crate>/.nsh/` directory `nsh` creates.
4. Runs `nsh compat check <crate>` with `SQLX_OFFLINE=true`; any non-zero exit or tool error fails the job, and `.nsh/` is removed in a `finally` path even on failure.

The release pull request stages `crates/*/nsh-api/` alongside the version bump.

`nsh-compat-gate` repeats the check in parallel on stable releases only: it restores the Native Shell Cargo registry/git cache, installs the same pinned `nsh` CLI, and runs `refresh-nsh-api.mjs --check`. The check-only mode performs no restore, record, or ledger write; it runs `nsh compat check` for each discovered crate fail-closed and cleans stray `.nsh/` directories.
A prerelease skips this stable-only job, and the `semver-gate` aggregate accepts the skip only when `semver-static` succeeded.

Baseline semantics:

- `nsh compat check` compares the working tree against the published baseline on the registry and checks that the ledger is fresh and packaged.
- A crate with no published baseline (an unpublished crate or an unpublished version line) is a note and exits zero; an unreadable baseline or a tool or network error exits non-zero and fails the gate.
- Prereleases are Git-only, so every release pull request still refreshes `since.txt` with the prerelease version when `new-release.yml` runs, and a prerelease `compat check` still fails closed on tool or network errors.
- A stable target restores the stable baseline, re-records the ledger as the stable version, and must pass the compatibility check before any tag or upload exists.

## Understand baselines and prereleases

`semver-gate` uses the newest stable `v*` tag as its baseline.
Prerelease tags never qualify because they are Git-only and were never published to the registry.
When no stable tag exists yet, the API diff is skipped.
Any crate that the baseline tag kept private is also skipped, because it owes no compatible API until its first upload.

The automated diff covers only the last complete stable cohort.
Crates uploaded under a version that never received a `v<version>` tag sit outside the baseline.
Keeping a partial upload compatible is a maintainer review responsibility.

No manual publish step exists.
Publishing starts automatically after the release pull request merges.
Any SemVer prerelease (`<core>-<identifier>`) skips both the API diff and the verify and publish chain, so it never reaches crates.io or claims a version there.
The migration-lock step still runs for prereleases, because a tagged prerelease records the locked migration set it carries from Git even though it never uploads to crates.io.
Stable versions are always gated.

`finalize` creates `v<version>` only after the whole cohort publishes.
If the chain fails mid-way, some crates stay on the registry with **no stable tag**.
Any tags left behind are bookkeeping rather than a completed release.

| Tag | Meaning |
| --- | --- |
| `release-v<version>` | Intent tag binding this version to this merge commit (`bind`, after the gate) |
| `migrations-v<version>` | Migration set that reached the registry (`tag-sqlite`, after the SQLite upload) |
| `v<version>` | Completed release tag (`finalize`, only after the full cohort) |

An intent whose `mindcore-sqlite@<version>` is missing on crates.io stays an intent.
`prepare` logs it as unresolved and writes no tag, because a `404` proves only that one crate is missing rather than that the rest of the cohort never shipped.

## Recover from a failed release

Stop if you cannot tell whether anything reached the registry.
A `404` for one crate version does not prove the rest of the cohort never shipped.
Never hand-edit, delete, or retag `release-v<version>`, `migrations-v<version>`, or `v<version>`.

Choose the recovery action that matches the failure.

- **Zero-upload or partial-upload uncertainty.** Stop and escalate to the owner.
  Do not delete the intent tag or retry the same version from a corrected commit.
  Recover with a new prerelease dispatch at a new version or an owner-authorized recovery action.
- **Transient registry failure (`5xx`, timeout, or lost connection).** Rerun the failed `verify-*` and `publish-*` pair on the same commit.
  Each pair is idempotent and skips versions already on crates.io, so the rerun uploads only what is missing.
  `finalize` then tags the original merge commit.
- **Defect in already-published crates.** Treat the merged release pull request as history.
  Leave the merge, intent tag, and uploaded versions in place, and do not reopen or rebase the pull request.
  Because registry versions are immutable and a rerun cannot fix published code, dispatch a new fix-forward prerelease or wait for an owner-authorized recovery action.
  Because no `v<version>` tag was created, the automated diff still compares against the last complete cohort.
  Keep the partially uploaded versions compatible through maintainer review unless they are yanked or explicitly treated as breaking.
- **Yanking.** `cargo yank` operates per version.
  Yank only the versions that the chain uploaded, never a crate version it never reached.

Running `gh run rerun` replays the same merge commit end to end.
Uploads skip existing versions, and `finalize` accepts a tag that already points at that commit and leaves an existing GitHub Release alone.

## Anticipated versions and agent prereleases

crates.io and the `v*` tags are the released-version authority, never the workspace version.
`Cargo.toml` holds the current `[workspace.package] version`.
`CHANGELOG.md` holds sections prepared for it and for the next version.
A prepared section does not prove that a version shipped.
Check crates.io and the repository [tags](https://github.com/42ch-dev/mindcore/tags) for what actually shipped.
A version already prepared on `main` is not re-cut as itself.

Cut every release by dispatching `new-release.yml` with its `version` input.
There is no `prerelease` checkbox and no manual release branch, pull request, tag, or GitHub Release path.

An agent-prepared release is a prerelease (`X.Y.Z-<identifier>`) dispatched against `main`.
`next-version.mjs` and `bump-version.mjs` infer prerelease handling from the SemVer `-` suffix, and keep the `--prerelease` flag for strict same-core validation.
A higher-core prerelease follows the forward-only rule.
A same-core prerelease requires an untagged core (`v<core>`) matching the workspace `major.minor.patch`, and refuses an already-tagged target (`v<version>`).
From a stable workspace, any same-core prerelease is accepted.
From a prerelease workspace, only a strictly higher same-core prerelease is accepted.

Read the target core from workspace configuration before dispatching.

```bash
set -e
# Read the core from the workspace configuration; the maintainer chooses only
# the prerelease identifier. Validate the result before dispatching.
current="$(node tooling/release/next-version.mjs --current)"
core="${current%%-*}"
read -r -p "Prerelease identifier: " identifier
target_version="${core}-${identifier}"
node tooling/release/next-version.mjs "$target_version"
gh workflow run new-release.yml --ref main -f version="$target_version"
```

The same-core check refuses an equal or lower prerelease, a released core or target, and a shallow or unreadable clone.
It never treats a missing answer as untagged.
The explicit `--prerelease` flag applies the same rule and also refuses blank input, a stable target, or a different core.

The dispatch updates `[workspace.package]`, every member lock entry, every internal Cargo `version` pin, and internal workspace path dependencies in `fixtures/native-shell-consumer/nsh.{json,lock}` and `apps/mind-viewer/nsh.{json,lock}`.
It leaves external registry dependencies untouched.

Next, it renders the `## [<version>]` section in `CHANGELOG.md`.

- When cutting from a stable core (which requires `## [<core>]` to exist), or when `## [<core>]` already exists in `CHANGELOG.md`, it copies those prepared notes into `## [<version>]` and keeps `## [<core>]` in place.
- Otherwise, it omits `--core` so `git-cliff --unreleased` generates notes from commits after the previous tag.
- If a section for the target version is already committed, it preserves that reviewed text and adds only missing generated entries.

Review the changelog section on the pull request, because what merges is what gets tagged.
When you merge, `release.yml` tags the merge commit from Git and uploads nothing.

A stable version passed in `version` follows the forward-only rule and must be greater than the current workspace version.
Equality is accepted only before any `v*` tag exists, which lets the first release ship at the current version.
A blank dispatch takes the next patch of a stable version or the core of a prerelease.

**The stable cut belongs to the owner through the same dispatch.**
After a prerelease, a blank dispatch resolves the current version to its core.
An agent must not dispatch a stable cut or merge its release pull request without owner authorization.

## Generate the changelog automatically

`new-release.yml` renders `CHANGELOG.md` with `git-cliff` using `cliff.toml`, and `tooling/release/render-changelog.mjs` splices only the new section into the committed file.

- `cliff.toml` sets `filter_commits = true` and drops internal noise: `chore`, `ci`, `build`, `test`, `style`, `refactor`, merge commits, internal `fix` fixups scoped or prefixed with `test`, `ci`, `lint`, `clippy`, or `fmt`, Morning Star process ids, plan merges, and unmatched commits.
- Breaking changes are classified first, both from a `BREAKING CHANGE:` or `BREAKING-CHANGE:` footer and from a `!` type or scope marker, so a breaking internal commit still surfaces under `Breaking` instead of being filtered.
- User-facing groups are `Breaking`, `Added` (`feat`), `Fixed` (`fix`), `Changed` (`perf`, `revert`), and `Documentation` (`docs`).
- A curated `## [Unreleased]` body moves verbatim into the new version section, before generated groups; older sections are kept verbatim and the emptied `Unreleased` section is dropped.
- When the range has only internal noise (or no commits), the section carries `_No user-visible changes._` instead of empty headings.
- `tooling/release/extract-changelog-notes.mjs` reads that version section as the GitHub Release body; an absent or empty section fails `prepare` and `finalize`.

## Follow the publish order

`PUBLISHABLE` in `tooling/semver/check.mjs` is the authoritative publish order, mirrored by the jobs in `.github/workflows/release.yml`. crates.io resolves a dependency only after it is published, so each public crate pins the registry versions of the internal crates it depends on. `tooling/release/release.test.mjs` statically checks that every publishable crate's internal dependency has its `publish-*` job in `verify-<crate>`'s transitive `needs`.

- `mindcore-base` has no internal dependency.
- `mindcore-spi` depends on `mindcore-base`.
- `mindcore-embed` depends on `mindcore-spi`. Its `verify-embed` and `publish-embed` jobs wait on `publish-spi`.
- `mindcore-sqlite` depends on `mindcore-base` and `mindcore-spi`.
- `mindcore-runtime` depends on `mindcore-base`, `mindcore-spi`, and `mindcore-sqlite`. The knowledge, SPOKE, deliberation, and serving layers are Cargo features of `mindcore-runtime`, not separate crates.
- `mindcore-nshm` depends on `mindcore-base` and `mindcore-runtime`. Its `verify-nshm` and `publish-nshm` jobs wait on `publish-runtime`.
- `mindcore-embed-nshm` depends on `mindcore-embed`, `mindcore-nshm`, and `mindcore-spi`. Its `verify-embed-nshm` and `publish-embed-nshm` jobs wait on `publish-embed` and `publish-nshm`.
- `mindcore-cli` ships the `mindcore` binary and depends on `mindcore-base` and `mindcore-runtime` (with an optional `mindcore-embed` dependency for its `embed` feature). Its `verify-cli` and `publish-cli` jobs wait on `publish-embed` and `publish-runtime`, and `PUBLISHABLE` lists it last.

`finalize` requires `publish-embed`, `publish-nshm`, `publish-embed-nshm`, and `publish-cli` to succeed. The `needs` chain stops downstream jobs on the first failure, but the leaf pairs (`verify-nshm` with `publish-nshm`, `verify-embed-nshm` with `publish-embed-nshm`, and `verify-cli` with `publish-cli`) run independently once their prerequisites finish. A failure in one leaf withholds `finalize` without stopping other uploads.

Each pair is idempotent.

- `tooling/release/verify-crate.sh` runs `cargo publish --locked --dry-run`.
- `tooling/release/publish-crate.sh` reads the workspace version from `cargo metadata`.
- If `https://crates.io/api/v1/crates/<crate>/<version>` already returns `200`, the script skips the crate.
- Otherwise, it uploads with `cargo publish --locked --no-verify`, retries transient registry errors (`502`, `503`, `504`, and timeouts) with backoff, and treats "already exists on crates.io" as success.
- Rerunning a failed job resumes from the first missing crate and never uploads a version twice.

After uploading, the script polls the sparse index (`https://index.crates.io/<path>`) up to 30 times, 10 seconds apart, until the version appears.
Cargo resolves through the sparse index, whereas the crates.io API answers earlier.
Waiting prevents `mindcore-spi` from starting while `mindcore-base` is still unresolvable.
A version already listed passes on the first check.

The publish script does not run the SemVer check.
`semver-plan` and the parallel `semver-crate` matrix run `node tooling/semver/check.mjs --blocking` per changed crate on the merge commit before the `semver-gate` aggregate lets `bind` create the intent tag and before the first crate uploads.
`--blocking` is required because `HEAD` is not yet a tag commit there.
Checking before tagging ensures a rejected release leaves no tag behind, so the next release still diffs against the last shipped version.
A breaking-permitted major or pre-stable minor bump skips the API diff, so `semver-plan` selects no crate; `semver-static` still runs.

## Maintain the migration baseline

`mindcore-sqlite` embeds the migration set, so that set becomes published as soon as `publish-sqlite` succeeds.
`tag-sqlite` pushes `migrations-v<version>` at the merge commit right after that upload, and every later job waits for it.

`tooling/migrations/check.mjs` compares the working tree against the newest `migrations-v*` tag, falling back to the newest stable `v*` tag for earlier history.
`prepare` reconciles older intents before `semver-gate` runs the lock check, so the baseline is settled before the first upload.
The later `v<version>` tag records the full cohort, not the migration baseline.

A `404` for `mindcore-sqlite@<version>` confirms only that crate's absence.
Reconciliation records no "skipped" verdict from it, leaves the intent unresolved, and defers to a maintainer.

## Land breaking changes

Land breaking API changes in ordinary pull requests without bumping the workspace version.
Off a tag commit, `tooling/semver/check.mjs` reports the `cargo semver-checks` diff as non-blocking, so ordinary pull requests merge.
The release pull request's minor bump makes the change releasable: a breaking-permitted major or pre-stable minor bump skips the API diff and still runs the static manifest and migration-lock checks.
A patch or a post-stability minor/patch bump still owes a compatible API; `semver-crate` checks only the changed publishable crates against the previous release before any tag exists.

## Check release preconditions

Verify each precondition before releasing, because each one causes `cargo publish` to fail.

- Every crate listed by `PUBLISHABLE` in `tooling/semver/check.mjs` allows publishing (`publish` is unset or lists `crates-io`, not `publish = false`).
- Every internal dependency edge specifies `version` alongside `path`, because crates.io ignores `path`.
- `mindcore-sqlite` ships its `sqlx` offline cache.
  `crates/mindcore-sqlite/.sqlx` is a symlink to the workspace `.sqlx`, and the crate's `include` list contains `.sqlx/*.json`.
  Because the crate uses compile-time `sqlx::query!` macros, a missing symlink fails Cargo's verification build.
- The workspace version in `Cargo.toml` matches the version that `release.yml` tags.
- Every crate name is claimed on crates.io and registers this repository as a trusted publisher. The repository stores no registry secret.

## Crate names and Trusted Publishing

Every crate in `PUBLISHABLE` (defined in `tooling/semver/check.mjs`) is claimed on crates.io. Each one registers this repository and `.github/workflows/release.yml` as its trusted publisher through GitHub OIDC.

- The knowledge, SPOKE, and deliberation layers ship as additive Cargo features of `mindcore-runtime` rather than separate crates.
- The CLI crate is named `mindcore-cli` because an unrelated third-party package already occupies `mindcore` on crates.io, while its `[[bin]]` target keeps the name `mindcore`.

`tooling/release/bump-version.mjs` allows only forward moves for stable targets and higher-core prereleases.
For a same-core prerelease (inferred from `-` or forced with `--prerelease`), neither `v<core>` nor `v<target>` may be tagged.
Under that condition, it allows moving an untagged stable workspace from `X.Y.Z` to `X.Y.Z-<identifier>`.
It also allows moving a prerelease workspace from `X.Y.Z-<old>` to a strictly higher `X.Y.Z-<new>`.

Because this repository and `.github/workflows/release.yml` are registered as the trusted publisher on crates.io for every public crate, each `publish-*` job mints a short-lived OIDC token with `rust-lang/crates-io-auth-action`.
No registry secret is stored or rotated.
If a new public crate is added without trusted publisher registration, its `publish-*` job fails before uploading.

Verification and upload run in separate jobs so build scripts never share a process with publish credentials.
Unsetting `CARGO_REGISTRY_TOKEN` and `ACTIONS_ID_TOKEN_REQUEST_*` with `env -u` is insufficient because the parent shell still holds them.

- Each `verify-*` job runs `verify-crate.sh` with `contents: read`, no `id-token`, and `persist-credentials: false`, using mold, debug-info-free builds and a read-only restore of the main-saved Cargo registry/git cache.
- Each `publish-*` job has `contents: read` and `id-token: write`, checks out with `persist-credentials: false`, receives the minted token only for its upload step, and runs with `--no-verify` so no dependency build script executes with credentials.

## Verify published crates

Run these checks for each published crate in order.

```bash
cargo search mindcore-base
# the sparse index is what cargo resolves, and it shows a version as soon as it is usable:
curl -fsS -H 'User-Agent: mindcore-release-check' https://index.crates.io/mi/nd/mindcore-base
```

`cargo search`, the crates.io web page, and the API can lag or answer a few seconds before Cargo's local index refresh sees a new version.
Confirm that every published version matches the workspace version, and confirm that docs.rs built each crate.

## Roll back a broken release

Run `cargo yank --version <version> <crate>` or use the crates.io UI to mark a broken version unusable for new resolutions.
Yanking does not delete the crate.
The version stays downloadable for existing lock files, the name stays claimed, and the same version number cannot be published again.
Yank only versions that actually shipped, because versions never uploaded do not exist to yank.
Ship the fix as a new version.

## Review non-public crates

`mindcore-daemon`, `mindcore-reference`, and `mindcore-consumer-tests` under `crates/` (plus the app-owned `mind-viewer-folder-source` workspace member under `apps/mind-viewer/ext/folder-source`) set `publish = false`.
They are the peer host, the rendering reference, the external consumer test crate, and the viewer folder-source extension rather than supported public APIs.
The release workflow has no job for them.

## Check docs.rs builds

docs.rs builds every published crate automatically from each upload, and there is no documentation site to deploy.
A failed docs.rs build appears on that crate's docs.rs page and does not affect the published version.
