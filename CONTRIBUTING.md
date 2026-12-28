# Contributing

## Toolchain

Use the toolchain selected by the repository configuration. The workspace's edition and any
`rust-version` floor are declared in `Cargo.toml`; CI selects its toolchain in
`.github/workflows/ci.yml`.

## Before you push

Run the same three checks CI runs, from the repository root:

```sh
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
```

Use `--locked` on every Cargo command that resolves dependencies. A dependency change carries its
updated `Cargo.lock` in the same commit; never let a build rewrite the lockfile silently.

### Version authority

A version pin belongs in its machine-owned configuration: `Cargo.toml` declares dependency ranges,
`Cargo.lock` records resolved versions, workflow files own CI tool versions, and the host crate's
manifest owns its dependency and toolchain requirements. The canonical rule is
[`.agents/AGENTS.md`](.agents/AGENTS.md): documentation explains the contract and
links to those files; it must not copy their version pins, line-number evidence or membership lists.
When a fact is not yet represented in configuration, leave it symbolic rather than creating a prose
authority. ADRs record the decision and its rationale, not a second dependency declaration.

## CI

[`.github/workflows/ci.yml`](.github/workflows/ci.yml) runs five independent lanes on every pull request, merge-queue entry,
and push to `main`: `lint` (fmt, SQLx offline-cache freshness, the SemVer and migration checkers,
and clippy), `tooling` (the Node/tooling, docs-only classifier, affected-package selector,
test-supervisor, and Viewer import-boundary tests), `tests` (workspace tests), `nshm` (the Native
Shell consumer fixture), and `windows` (Windows checks). Alongside those five lanes, the `corpus`
job lints specs, ADRs, and release tooling, and the `rust` aggregate fails unless every lane
succeeded or all five lanes were skipped behind a proven documentation-only verdict. `.github/workflows/codeql.yml` runs the
advanced CodeQL analyses on a push to `main`, on a merge-queue entry, on a weekly schedule and by
manual dispatch; a pull request runs no CodeQL. A push to any other branch runs neither: its pull
request runs CI against the merge of its head into its base, not the pushed head commit alone.

A pull request or merge-queue entry is documentation-only when every file between its merge base and
its head is one of:
`README*.md` at the repository root, the root `llms.txt`, Markdown under `docs/` or `.agents/`,
the root `LICENSE`, the reviewed visual assets `docs/assets/architecture.archify.json`,
`docs/assets/architecture.svg`, `docs/assets/hero-en-light.svg`, `docs/assets/hero-en-dark.svg`,
`docs/assets/hero-zh-light.svg`, `docs/assets/hero-zh-dark.svg` and
`docs/assets/mind-concept.png`, or a `.gitkeep` under `docs/` or `.agents/`. Markdown anywhere
else — `crates/**` test fixtures, `tooling/**`, `.github/**`, other root files — is source or test
input, and so is any executable, workflow, script, config or other file below the documentation
trees, including any other file under `docs/assets/`.
`tooling/ci/docs-only-gate.sh` makes that call with the classifier the *base* commit carries, never
the head's own copy, and `node --test tooling/ci/docs-only.test.mjs` tests both. `ci.yml` checks
out the base with full history — `github.event.pull_request.base.sha` on a pull request,
`github.event.merge_group.base_sha` on a merge-queue entry — and that classifier then computes the
merge base against the head. A base commit older than this gate has no gate to run, so the workflow
definition applies the same allowlist itself; no file from the head's tree is ever executed. The gate
fails closed — an empty change, an unreadable base, an unobtainable head commit, a missing or invalid
SHA, or a detector failure runs every job. Only a documentation-only pull request or merge-queue
entry skips the `lint`, `tooling`, `tests`, `nshm`, and `windows` lanes (the `rust` aggregate then
passes without them) and skips the CodeQL analysis of that merge-queue entry. `corpus` always runs,
so a malformed spec or ADR fails before merge. A main push always runs the full suite: it has no base to compare against.

Workspace tests run under `tooling/ci/test-supervisor.sh`. It preserves the command's output and
exit status, applies the documented credential masking, and on its deadline retains process/thread
diagnostics before terminating the supervised tree. CI builds test binaries with `--no-run` under a
compile budget, then executes them in two disjoint nextest partitions. Every event uses nextest's
process-per-test isolation and a 360-second per-test bound; doctests run separately under the same
supervisor. A hang must be fixed at its owning test or synchronization boundary; a longer timeout,
retry or manual waiver is not a root-cause fix.

Every event runs `cargo nextest run` under the supervisor with the `ci` profile in
`.config/nextest.toml`: one process per test, no retries, no fail-fast, a 360-second per-test bound
and a JUnit report of per-test timings. Pull requests and merge-queue entries select affected
packages; main, the nightly schedule and every other event always use the full workspace. Nextest
cannot run doctests, so the first partition runs `cargo test --locked --doc` once for the same
packages. Main remains the full correctness and cache anchor; only its second partition saves the
shared test cache, avoiding concurrent writes to one immutable cache key.

A pull request or merge-queue entry builds and runs only the packages its change can affect when
the selector's dependency and feature checks permit narrowing. `tooling/ci/affected.mjs` computes
the reverse dependency closure (normal, dev and build edges, including inactive optional path
dependencies), adds the members whose feature declarations a subset would otherwise lose, and
checks every `required-features` target of the selected packages.
It runs from the copy the *base* commit carries, never the head's own, and fails closed to
`--workspace`: CI first creates a local two-parent synthetic merge commit with `git merge-tree`
and `git commit-tree`, then checks out and classifies that same commit. An empty change, a path
outside the member roots, a global path (`Cargo.toml`, `Cargo.lock`, `.cargo/`, `.sqlx/`,
`.config/`, `tooling/`, `.github/`, `docs/`, `.agents/`, toolchain and linter
configs), unavailable metadata, or a feature mismatch no workspace member can explain also
selects the full workspace. Main, the nightly schedule and every other event always run the full
workspace. `lint` still type-checks every target of every package, so a compile error cannot hide
behind a narrow selection.

## Crates and delivery forms

The public crates and their publish order are owned by `tooling/semver/check.mjs`, and
`.github/workflows/release.yml` publishes in that order; crates not in that cohort declare
`publish = false`. The knowledge, SPOKE and deliberation layers are additive Cargo features of
`mindcore-runtime`, not separate crates; each publishable crate's `Cargo.toml` declares its
feature set and default features. Feature names, implication chains and default sets are part of
the published contract ([`docs/semver.md`](docs/semver.md)), and `.github/workflows/ci.yml`
checks the feature matrix.

The sole in-process TypeScript-host delivery form is the typed `"mindcore"` Native Shell module in
`crates/mindcore-nshm`. See `README.md`, `docs/semver.md` and `docs/releasing.md` for the delivery
forms and release contract.

## Decisions

One decision, one ADR. When a change picks one option among real alternatives — a type boundary, a
persistence choice, a dependency — record it under `.agents/adr/` with the templates and lifecycle
described there. Routine work needs no ADR.

## Dependencies

Dependencies resolve from the published registry. No path dependencies on sibling repositories:
`spoke-schemas` and `spoke-operations` are version pins, never a local or `git` source, so a fresh
clone builds on its own.
