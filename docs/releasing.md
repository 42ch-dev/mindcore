# Releasing to crates.io

A release is one flow, driven by two workflows:

1. Dispatch `new-release.yml` (`workflow_dispatch`): it bumps the workspace
   version, updates internal dependency pins, renders the changelog section and
   opens the `release`-labelled bump pull request. It is the only release path,
   including the same-core prerelease an agent prepares — see
   [Anticipated versions and agent prereleases](#anticipated-versions-and-agent-prereleases).
2. Review and merge that pull request with the `release` label.
3. `release.yml` runs on the merge. `prepare` resolves the version, validates the
   `CHANGELOG.md` section and reconciles earlier release intents. `semver-gate`
   then checks the merged commit's API diff and the migration lock, and `bind`
   creates the `release-v<version>` intent tag on that merge commit only after
   the gate passed — so a rejected gate leaves no current-version intent and no
   stable tag (an older migration marker may already have been backfilled by the
   reconciliation). The verify/publish chain defined by `.github/workflows/release.yml` uploads
   the publishable cohort in dependency order (`tag-sqlite` marks the published migration set
   right after the SQLite upload), and only after the whole cohort published does `finalize`
   verify the source binding, create the annotated
   `v<version>` tag on the merge commit and the GitHub Release from that version's
   changelog section.

`semver-gate` is read-only (`contents: read`) and checks out the merge commit
without persisted Git credentials: `cargo semver-checks` builds dependencies,
and their build scripts must not run with a token that can write repository
refs.

Its baseline is the newest stable `v*` tag — the last release that completed.
Prerelease tags never qualify: a prerelease is Git-only, so comparing against
one would diff against a version the registry never had. With no stable tag yet
(the first release, or a history of prereleases only) the API diff is skipped,
and so is every crate the baseline tag itself kept private: that release never
shipped it, so it owes no compatible API until its first upload.

The automated diff therefore covers only the last complete stable cohort.
Crates uploaded under a version that never got its `v<version>` tag are outside
the baseline entirely: keeping a partial upload compatible is a maintainer
review, not something the pipeline protects.

There is no manual publish step: publishing is the last automated stage before
the tag and starts by itself once the release pull request merged. Any SemVer
prerelease — a version with a `-` suffix (`<core>-<identifier>`) — skips the API
diff and the whole verify/publish chain, so a prerelease never reaches the
registry and never claims a version there. It skips the API diff because it is
not uploaded: there is no registry version to keep compatible. The
migration-lock step still runs for it, because a tagged prerelease ships the
same migration set a stable release would. A stable version is always gated.

The stable tag comes last: `finalize` creates `v<version>` only after the whole cohort published,
so a failure mid-chain leaves some of the cohort on the registry and **no stable tag**. What a
failed release may have left behind is bookkeeping, not a release:

| Tag | Meaning |
| --- | --- |
| `release-v<version>` | intent — this version is bound to this merge commit (`bind`, after the gate) |
| `migrations-v<version>` | the migration set that reached the registry (`tag-sqlite`, after the SQLite upload) |
| `v<version>` | the release — created by `finalize`, only after the full cohort |

An intent whose `mindcore-sqlite@<version>` is not on crates.io stays exactly that: an intent. The
reconciliation in `prepare` logs it as unresolved and writes no tag, because a 404 answers only
whether that one crate is missing — it is not proof that the rest of the cohort never shipped.

Recovery is action-only. Stop when it is unclear whether anything reached the registry — a 404 for
one crate's `<version>` is not proof that the rest of the cohort never shipped — and never hand-edit,
delete or retag a release tag (`release-v<version>`, `migrations-v<version>`, `v<version>`). Continue
through an action instead:

- **Zero-upload or partial-upload uncertainty**: stop and escalate to the owner. Do not delete the
  intent tag or retry the same version from a corrected commit; the recovery is a new prerelease
  dispatch (a new version) or the owner-authorized recovery action.
- **Transient registry failure** (a 5xx, a timeout, a lost connection): re-run the failed
  `verify-*`/`publish-*` pair on the same commit. Each pair is idempotent — every version already on
  crates.io is skipped — so the rerun uploads only what is missing, and `finalize` then tags the
  merge commit the chain started from.
- **A defect in what was already published**: a merged release pull request is history — the merge,
  the intent tag and every uploaded version stay as they are, and the pull request is neither
  reopened nor rebased. A rerun cannot complete the cohort and a registry version is immutable, so
  the next action is a new fix-forward release dispatch (a new prerelease) or the owner-authorized
  recovery action. Because this release never created `v<version>`, the automated diff still
  compares against the last complete cohort: keeping the partially uploaded versions compatible is a
  maintainer review, and a replacement must not break them unless they are yanked or the change is
  explicitly treated as breaking.
- **Yank only versions that exist.** `cargo yank` is per version: yank the versions the chain
  uploaded, and never a crate/version it never reached.

Re-running the failed run (`gh run rerun`) replays the same merge commit end to end: uploads skip
what exists, and `finalize` accepts a tag that already points at that commit and leaves an existing
GitHub Release alone.

## Anticipated versions and agent prereleases

The released-version authority is crates.io and the `v*` tags, never the workspace number.
`Cargo.toml` carries the current `[workspace.package] version`; `CHANGELOG.md` carries the sections
prepared for it and for the version after — a section may sit in the tree ahead of the release it
describes, ready to ship, which is not a claim that it shipped. What the registry holds and what is
tagged is read from crates.io and the repository's
[tags](https://github.com/42ch-dev/mindcore/tags); this page states neither. The workspace number
grants no release authority, and a version already prepared on `main` is not re-cut as itself.

Every release is cut by dispatching `new-release.yml` — its sole `version` input and the
validation it runs are defined there; there is no `prerelease` checkbox, and no manual release
branch, release pull request, tag or GitHub Release path.

An agent-prepared release is a prerelease (`X.Y.Z-<identifier>`), dispatched against `main`.
`next-version.mjs` and `bump-version.mjs` infer prerelease handling directly from the SemVer `-`
suffix (while keeping the `--prerelease` CLI flag for strict same-core validation). A higher-core
prerelease follows the forward-only rule; a same-core prerelease requires an untagged core
(`v<core>`) matching the workspace's `major.minor.patch` — from a stable workspace any same-core
prerelease is accepted, and from a prerelease workspace only a strictly higher same-core prerelease
is accepted — and also refuses an already-tagged target (`v<version>`) before a release pull
request can open. Take the target from the configuration, not from this page:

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

For any same-core prerelease target `X.Y.Z-<identifier>`, neither `vX.Y.Z` nor `v<target>` may be
tagged, and when the workspace is already a prerelease the target must be strictly greater than the
current workspace version — it refuses an equal or lower prerelease, a released core or target, and
a shallow or unreadable clone, and never reads a missing answer as "untagged". The explicit
`--prerelease` CLI flag applies that same rule while also refusing a blank input, a stable target,
or a different core. The dispatch then bumps `[workspace.package]`, every member lock entry, every
internal Cargo `version` pin, and internal workspace path dependencies in the Native Shell consumer
manifests and lockfiles (`fixtures/native-shell-consumer/nsh.{json,lock}` and
`apps/mind-viewer/nsh.{json,lock}`), leaving external registry dependencies untouched. It then
renders the `## [<version>]` changelog section — copying the prepared stable core's `## [<core>]`
notes into it (while that section stays in place) when cutting from that stable core (which strictly
requires `## [<core>]` to exist) or when `## [<core>]` exists in `CHANGELOG.md`, and omitting `--core` otherwise so `git-cliff --unreleased`
generates notes from commits after the previous tag — and opens the `release`-labelled pull
request. A section already committed for the target version is preserved as reviewed: only generated
entries it does not already carry are added. Review that section on the pull request — what merges
is what gets tagged — then merge it: `release.yml` tags the merge commit from Git and uploads
nothing.

A stable version dispatched through `version` follows the forward-only rule: it must be greater than
the current workspace version — equality is accepted only before any `v*` tag exists, where naming
the current version is how the first release ships — and a blank dispatch still takes the next patch
of a stable version (or the core of a prerelease).

**The stable cut is the owner's, through the same dispatch.** After the prerelease, a blank dispatch
resolves the current version to its core — a prerelease's default bump is its core. Cutting that
stable version, and merging the release pull request it opens, is the owner's action; an agent must
not dispatch it without the owner's authorization.

## Publish order

```
mindcore-base → mindcore-spi → mindcore-sqlite → mindcore-runtime → { mindcore-nshm, mindcore-cli }
```

crates.io resolves a dependency only after it is already published, and each public crate pins the
registry version of the crates it actually depends on. The order below is the topological order of
those edges — not a claim that every crate depends on every earlier one:

- `mindcore-base` has no internal dependency.
- `mindcore-spi` depends on `mindcore-base`.
- `mindcore-sqlite` depends on `mindcore-base` and `mindcore-spi`.
- `mindcore-runtime` depends on `mindcore-base`, `mindcore-spi` and `mindcore-sqlite`; the
  knowledge, SPOKE, deliberation and serving layers ship as its additive Cargo features, so no
  separate crate is published for them.
- `mindcore-nshm` is the fifth public crate and depends on `mindcore-base` and `mindcore-runtime`;
  its `verify-nshm`/`publish-nshm` pair waits on `publish-runtime`.
- `mindcore-cli` is the sixth public crate (shipping the `mindcore` binary) and depends on
  `mindcore-base` and `mindcore-runtime`; its `verify-cli`/`publish-cli` pair also waits on
  `publish-runtime`, and `PUBLISHABLE` in `tooling/semver/check.mjs` lists it last.

`finalize` waits for both `publish-nshm` and `publish-cli`. Up through `publish-runtime`, the
`verify-*`/`publish-*` chain stops on the first failure so no later crate uploads. The two leaf
pairs (`verify-nshm`/`publish-nshm` and `verify-cli`/`publish-cli`) both depend on
`publish-runtime` and publish independently in parallel, so a failure in one leaf withholds
`finalize` without stopping the other leaf from uploading.

Each pair is idempotent. `tooling/release/verify-crate.sh` runs `cargo publish --locked --dry-run`;
`tooling/release/publish-crate.sh` reads the workspace version from `cargo metadata`, skips the
crate when `https://crates.io/api/v1/crates/<crate>/<version>` already answers `200`, uploads with
`cargo publish --locked --no-verify`, retries transient registry responses (502/503/504, timeouts)
with backoff, and treats "already exists on crates.io" as success. Re-running the failed job
therefore resumes from the first crate that is still missing — a version can never be uploaded
twice.

After an upload the script waits until the version is listed in the sparse index
(`https://index.crates.io/<path>`) before its job finishes, up to 30 attempts ten seconds apart.
That is the view `cargo` resolves through: the crates.io API answers earlier, so the API check alone
would let `mindcore-spi` start while `mindcore-base` is still unresolvable. A version already listed
there passes on the first check, so a resumed job does not wait.

The script does not run the SemVer check: `semver-gate` runs
`node tooling/semver/check.mjs --blocking` on the merge commit before `bind`
creates the version's intent tag and the first crate uploads. `--blocking` is required because
HEAD is not yet a tag commit there, and checking before the tag means a rejected
release leaves no tag behind — the next release then still diffs against the
last version that actually shipped.

## Migration baseline

`mindcore-sqlite` embeds the migration set and a consumer's database comes from that crate, so the
set becomes the published one the moment `publish-sqlite` succeeds — not when the whole cohort
finishes. `tag-sqlite` therefore pushes `migrations-v<version>` at the merge commit right after
that upload, and every later job in the chain waits for it.

`tooling/migrations/check.mjs` compares the working tree against the newest `migrations-v*` tag,
falling back to the newest stable `v*` release for history before that tag existed. `prepare`
reconciles older intents first and `semver-gate` runs the lock check after that, before the first
upload — so the baseline the check reads is already settled. The later `v<version>` tag records the
full cohort; it is not the migration baseline, because the migrations reached consumers earlier.

A `404` for `mindcore-sqlite@<version>` answers only that one crate's absence. It says nothing
about the other publishable crates, so the reconciliation records no "skipped" verdict from it:
the intent stays unresolved and a maintainer decides what happened.

## Breaking changes

Land a breaking API change in ordinary pull requests — do not bump the
workspace version outside the release PR. Off a tag commit
`tooling/semver/check.mjs` reports the `cargo semver-checks` diff as
non-blocking, so the PR merges; the release PR's minor bump is what makes the
change releasable, and the `semver-gate` job then runs the same check with
`--blocking` on the merged commit, verifying the new version against the
previous release before the tag exists.

## Preconditions

Check these before the first release; each one makes `cargo publish` fail rather than publish
something wrong:

- Each publishable crate listed by `tooling/semver/check.mjs` is publishable: `publish` is unset
  or lists `crates-io` (not `publish = false`).
- Every internal dependency edge carries a `version` next to its `path`. The registry ignores
  `path`, so a bare `{ path = "../mindcore-base" }` publishes a manifest nobody can resolve.
- `mindcore-sqlite` ships its `sqlx` offline cache: `crates/mindcore-sqlite/.sqlx` is a symlink to
  the workspace `.sqlx`, and the crate's `include` list carries `.sqlx/*.json`. The crate uses
  compile-time `sqlx::query!` macros, so the packaged crate only builds when that cache is inside
  it. A symlink that is missing after clone means the publish fails during Cargo's verification
  build, not at the registry.
- The workspace version in `Cargo.toml` is the version `release.yml` tagged: the script reads that
  version, so the tag and the registry have to agree.
- Every crate name is claimed on crates.io and carries this repository's trusted publisher (see
  below); the repository stores no registry secret.

## Name claims and Trusted Publishing

Every name is claimed before its first release, so no crate is published by hand:

- `mindcore-base`, `mindcore-spi` and `mindcore-sqlite` were claimed by a local publish from the
  maintainer's machine before this workflow existed; what they carry is on crates.io.
- `mindcore-runtime` is claimed by a minimal placeholder package published separately; that claim
  is not part of this repository and is not repeated here. The two former sub-crates were removed
  from the workspace and are no longer published — their registry placeholders were cleaned up —
  and the layers they carried now ship as additive features of `mindcore-runtime`. `mindcore-nshm`
  and `mindcore-cli` (which ships the `mindcore` binary) still await the Owner's crates.io claim
  and Trusted Publishing registration. The crate is named `mindcore-cli` rather than `mindcore`
  because `mindcore` is already occupied on crates.io by an unrelated third-party package, while
  `mindcore-cli` is available; its `[[bin]]` target keeps the `mindcore` binary name.

Which versions the registry holds is read on crates.io and in the repository's
[releases](https://github.com/42ch-dev/mindcore/releases) and
[tags](https://github.com/42ch-dev/mindcore/tags) — this page pins none. `Cargo.toml` holds the
current workspace version and `CHANGELOG.md` the sections prepared for it, shipped or not, and no
workspace number grants release authority. A prerelease of a prepared core is that core's
agent-prepared cut — dispatched through New release, tagged from Git and never uploaded — and the
later stable cut of the same core stays the owner's action through the same dispatch.
`tooling/release/bump-version.mjs` only moves forward for stable targets and higher-core
prereleases, so a local recipe that lowers the version to another core or an older release is
refused. For a same-core prerelease (inferred from the `-` suffix, or forced with `--prerelease`),
with neither `v<core>` nor `v<target>` tagged, it allows moving an untagged stable workspace to a
same-core prerelease (`X.Y.Z` -> `X.Y.Z-<identifier>`) or advancing a prerelease workspace to a
strictly higher same-core prerelease (`X.Y.Z-<old>` -> `X.Y.Z-<new>`).

Trusted Publishing comes after the claim: for each publishable crate on crates.io, add this
repository and `.github/workflows/release.yml` as a trusted publisher. From that point each
`publish-*` job mints a short-lived OIDC token (`rust-lang/crates-io-auth-action`); the repository
stores no registry secret and no secret has to be rotated. A crate whose trusted publisher is not
registered yet makes its `publish-*` job fail before uploading, so register every publishable crate
before the first release.

Verification and upload are separate jobs because verification needs a build and the upload needs
a credential, and the two must never share a process. Unsetting `CARGO_REGISTRY_TOKEN` and the
`ACTIONS_ID_TOKEN_REQUEST_*` variables with `env -u` is not enough: the step's parent shell still
holds them, so a dependency's build script could read the token from the parent's environment or
mint one from the OIDC request variables. Each `verify-*` job therefore runs `verify-crate.sh` with
`contents: read` only, no `id-token` and `persist-credentials: false` — the job holds no publish
credential at all. Each `publish-*` job has `contents: read` plus `id-token: write` (the only
permissions it needs), receives the minted token only for its upload step, and publishes with
`--no-verify`, so no dependency build script runs in a credential-bearing job.

## Verify

For each crate, in order:

```bash
cargo search mindcore-base
# the sparse index is what cargo resolves, and it shows a version as soon as it is usable:
curl -fsS -H 'User-Agent: mindcore-release-check' https://index.crates.io/mi/nd/mindcore-base
```

`cargo search`, the crates.io web page and the API can answer a few seconds before `cargo`'s own
index refresh sees a new version; confirm all published versions match the workspace version, then
confirm docs.rs built each one.

## Rollback

`cargo yank --version <version> <crate>` (or the crates.io UI) marks a version unusable for new
resolutions. It does not delete anything: the version stays downloadable for existing lock files,
the name stays claimed, and the same version number cannot be published again. Yanking the versions
that shipped is the rollback for a broken release — and only those, since a version a failed chain
never uploaded does not exist to yank. To ship a fix, publish a new version.

## Not published

`mindcore-daemon`, `mindcore-reference` and `mindcore-consumer-tests` are
`publish = false`: they are the delivery surfaces of this repository — the peer host and the
rendering reference — plus the external consumer test crate, not a supported public API,
and the workflow has no job for them.

## Documentation

docs.rs builds every published crate automatically from the upload; there is no documentation site
to deploy. A failed docs.rs build shows on the crate's docs.rs page and does not affect the
published version.
