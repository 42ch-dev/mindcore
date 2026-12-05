# Releasing to crates.io

A release is one flow, driven by two workflows:

1. Dispatch `new-release.yml` (`workflow_dispatch`): it bumps the workspace
   version, renders the changelog section and opens the `release`-labelled
   bump pull request. Skip this dispatch when the version is already prepared —
   see [An already-prepared version](#an-already-prepared-version).
2. Review and merge that pull request with the `release` label.
3. `release.yml` runs on the merge. `prepare` resolves the version, validates the
   `CHANGELOG.md` section and reconciles earlier release intents. `semver-gate`
   then checks the merged commit's API diff and the migration lock, and `bind`
   creates the `release-v<version>` intent tag on that merge commit only after
   the gate passed — so a rejected gate leaves no current-version intent and no
   stable tag (an older migration marker may already have been backfilled by the
   reconciliation). A twelve-job verify/publish chain then uploads the six public
   crates to crates.io in dependency order (`tag-sqlite` marks the published
   migration set right after the SQLite upload), and only after the whole cohort
   published does `finalize` verify the binding, create the annotated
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
prerelease — a version with a `-` suffix, such as `v0.2.0-beta.1` or
`v0.2.0-alpha.1` — skips the API diff and the whole verify/publish chain, so a
prerelease never reaches the registry and never claims a version there. It
skips the API diff because it is not uploaded: there is no registry version to
keep compatible. The migration-lock step still runs for it, because a tagged
prerelease ships the same migration set a stable release would. A stable
version is always gated.

The stable tag comes last: `finalize` creates `v<version>` only after the whole cohort published,
so a failure mid-chain leaves some of the six on the registry and **no stable tag**. What a failed
release may have left behind is bookkeeping, not a release:

| Tag | Meaning |
| --- | --- |
| `release-v<version>` | intent — this version is bound to this merge commit (`bind`, after the gate) |
| `migrations-v<version>` | the migration set that reached the registry (`tag-sqlite`, after the SQLite upload) |
| `v<version>` | the release — created by `finalize`, only after the full cohort |

An intent whose `mindcore-sqlite@<version>` is not on crates.io stays exactly that: an intent. The
reconciliation in `prepare` logs it as unresolved and writes no tag, because a 404 answers only
whether that one crate is missing — it is not proof that the rest of the cohort never shipped.

Recovery depends on the cause:

- **Bound, but nothing reached crates.io** (the chain failed before its first upload): confirm that
  none of the six crates carries `<version>` on crates.io, delete only that version's
  `release-v<version>` intent tag, and retry the same version from the corrected commit — the retry
  binds the corrected commit, and nothing was published under the old one. If any crate of the
  cohort did upload, keep the intent tag and fix forward instead: the version already owns a source.
- **Transient registry failure** (a 5xx, a timeout, a lost connection): re-run the failed
  `verify-*`/`publish-*` pair on the same commit. Each pair is idempotent — every version already on
  crates.io is skipped — so the rerun uploads only what is missing, and `finalize` then tags the
  merge commit the chain started from.
- **A defect in what was already published**: a merged release pull request is history — the merge,
  the intent tag and every uploaded version stay as they are, and the pull request is neither
  reopened nor rebased. A rerun cannot complete the cohort and a registry version is immutable, so
  the next action is a new fix-forward release PR with a new version. Because this release never
  created `v<version>`, the automated diff still compares against the last complete cohort: keeping
  the partially uploaded versions compatible is a maintainer review, and a replacement must not
  break them unless they are yanked or the change is explicitly treated as breaking.
- **Yank only versions that exist.** `cargo yank` is per version: yank the versions the chain
  uploaded, and never a crate/version it never reached.

Re-running the failed run (`gh run rerun`) replays the same merge commit end to end: uploads skip
what exists, and `finalize` accepts a tag that already points at that commit and leaves an existing
GitHub Release alone.

## An already-prepared version

`new-release.yml` always moves the version forward: a blank input takes the next patch of a stable
version, and an explicit version must be greater than the current one once a `v*` tag exists. When
the intended version is already in `[workspace.package]` with its `## [<version>]` section
committed in `CHANGELOG.md`, that dispatch cannot express it — skip it and open the release pull
request yourself:

1. Create a release branch off `main` and give it at least one real commit: a pull request needs a
   diff, and a branch identical to `main` opens none. When the version and its changelog section
   already sit on `main` and no release-surface change is left, that commit is an explicit marker —
   `git commit --allow-empty -m "chore(release): mark v<version>"` — so the version and the changelog
   stay exactly as committed.
2. Push the branch and open a pull request against `main`, labelled `release`. It carries the version
   as committed: no bump, no changelog render.
3. Merge it. `release.yml` resolves the version from `[workspace.package]` (`next-version.mjs
   --current`), reads that version's `CHANGELOG.md` section from the merge commit, and tags that
   commit.

**An agent cut is a prerelease, and it starts from the stable workspace version.** Work in a full
clone with current tags — run `git fetch --tags --force origin` first, because a shallow clone or
stale local tags can hide `v<current>` — then run:

```bash
node tooling/release/bump-version.mjs 0.2.0-alpha.1 --prerelease
```

`--prerelease` is the one backward step the bump tool allows: it takes a target only when the
workspace is stable, the target keeps the same major.minor.patch (`0.2.0` -> `0.2.0-alpha.1`) and no
`v<current>` tag exists, and it refuses a stable target, a different core, an already-prerelease
workspace, a released core, and a shallow or unreadable clone — it never reads a missing answer as
"untagged". It rewrites `[workspace.package]`, every member lock entry and every internal `version`
pin, exactly as the plain bump does.

The rest of the cut is manual: add a `## [0.2.0-alpha.1]` changelog section carrying the same curated
notes as the stable `## [0.2.0]` one — copy it, do not rename it, so the stable section stays for the
owner's later cut — update `bindings/node/package.json` to `0.2.0-alpha.1`, run the scoped checks,
commit, and open or merge the `release`-labelled pull request.

`new-release.yml` and a bare `node tooling/release/bump-version.mjs <X.Y.Z>` stay forward-only: an
explicit version must be greater, and a blank dispatch takes the next patch of a stable version.

After the alpha merge the two meet: a blank dispatch resolves `0.2.0-alpha.1` to the stable `0.2.0` —
not to a patch — because a prerelease's default bump is its core. That promotion is the owner's cut.
An agent must not dispatch `new-release.yml` for it, and must not merge the release pull request that
dispatch opens, without the owner's authorization.

## Publish order

```
mindcore-base → mindcore-spi → mindcore-sqlite → mindcore-knowledge → mindcore-spoke → mindcore-runtime
```

crates.io resolves a dependency only after it is already published, and each public crate pins the
registry version of the crates it actually depends on. The order below is the topological order of
those edges — not a claim that every crate depends on every earlier one:

- `mindcore-base` has no internal dependency.
- `mindcore-spi` depends on `mindcore-base`.
- `mindcore-sqlite` depends on `mindcore-base` and `mindcore-spi`.
- `mindcore-knowledge` depends on `mindcore-spi`.
- `mindcore-spoke` depends on `mindcore-base`, `mindcore-spi`, `mindcore-sqlite` and
  `mindcore-knowledge`.
- `mindcore-runtime` depends on all five above.

The `verify-*`/`publish-*` chain publishes in that order, and stops on the first
failure: a crate that cannot be published leaves the later crates unpublished rather than half
released.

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

A `404` for `mindcore-sqlite@<version>` answers only that one crate's absence. It says nothing about
the other five, so the reconciliation records no "skipped" verdict from it: the intent stays
unresolved and a maintainer decides what happened.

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

- Each of the six public crates is publishable: `publish` is unset or lists `crates-io` (not
  `publish = false`).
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

Every name is already claimed, so no crate is published by hand:

- `mindcore-base`, `mindcore-spi` and `mindcore-sqlite` were claimed at `0.1.0` by a local publish
  from the maintainer's machine and are on crates.io at that version.
- `mindcore-knowledge`, `mindcore-spoke` and `mindcore-runtime` are claimed by minimal `0.0.0`
  placeholder packages published separately; that claim is not part of this repository and is not
  repeated here.

The first real version of all six is `0.2.0`. `Cargo.toml` already declares it and the changelog
already carries its section, so the bump dispatch would resolve `0.2.1`; the version ships in
dependency order through the release-labelled pull request over the committed tree. Who cuts it is
the owner's call: an agent-prepared release is `0.2.0-alpha.1` — a prerelease, tagged from Git and
never uploaded — and the stable `0.2.0` is the owner's manual action, not an automatic outcome.
`tooling/release/bump-version.mjs` only moves forward, so a `0.1.0`-era local recipe that lowers the
version is refused.

Trusted Publishing comes after the claim: for each of the six crates on crates.io, add this
repository and `.github/workflows/release.yml` as a trusted publisher. From that point each
`publish-*` job mints a short-lived OIDC token (`rust-lang/crates-io-auth-action`); the repository
stores no registry secret and no secret has to be rotated. A crate whose trusted publisher is not
registered yet makes its `publish-*` job fail before uploading, so register all six before the
first release.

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
index refresh sees a new version; confirm all six versions match the workspace version, then
confirm docs.rs built each one.

## Rollback

`cargo yank --version <version> <crate>` (or the crates.io UI) marks a version unusable for new
resolutions. It does not delete anything: the version stays downloadable for existing lock files,
the name stays claimed, and the same version number cannot be published again. Yanking the versions
that shipped is the rollback for a broken release — and only those, since a version a failed chain
never uploaded does not exist to yank. To ship a fix, publish a new version.

## Not published

`mindcore-daemon`, `mindcore-binding` and `mindcore-reference` are `publish = false`: they are the
delivery surfaces of this repository — the peer host, the Node addon and the rendering reference —
not a supported public API, and the workflow has no job for them.

## Documentation

docs.rs builds every published crate automatically from the upload; there is no documentation site
to deploy. A failed docs.rs build shows on the crate's docs.rs page and does not affect the
published version.
