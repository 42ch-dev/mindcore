# Contributing

## Toolchain

Stable Rust, edition 2021, resolver `2`. No toolchain file and no declared MSRV in this iteration;
the workspace builds on the current stable release.

## Before you push

Run the same three checks CI runs, from the repository root:

```sh
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
```

Use `--locked` on every Cargo command that resolves dependencies. A dependency change carries its
updated `Cargo.lock` in the same commit; never let a build rewrite the lockfile silently.

## CI

`.github/workflows/ci.yml` runs three independent lanes on every pull request, merge-queue entry
and push to `main` — `lint` (fmt, SQLx offline-cache freshness, the SemVer and migration checkers,
clippy), `tooling` (the Node/tooling, docs-only classifier and test-supervisor tests) and `tests`
(the `cargo test --locked --workspace` suite under the supervisor) — together with the `corpus` job
(specs/ADR lint and the release tooling) and the `rust` aggregate, which fails unless every lane
succeeded or every lane was skipped behind a proven documentation-only verdict.
`.github/workflows/codeql.yml` runs the advanced CodeQL analyses on a push to `main`, on a
merge-queue entry and on a weekly schedule; a pull request runs no CodeQL. A push to any other
branch runs neither: its pull request runs CI against the merge of its head into its base, not the
pushed head commit alone.

A pull request or merge-queue entry is documentation-only when every file between its merge base and
its head is one of:
`README*.md` at the repository root, Markdown under `docs/` or `.agents/`, the root `LICENSE`,
`docs/assets/architecture.archify.json`, `docs/assets/architecture.svg`, or a `.gitkeep` under
`docs/` or `.agents/`. Markdown anywhere else — `crates/**` test fixtures, `tooling/**`,
`.github/**`, other root files — is source or test input, and so is any executable, workflow,
script or config file below the documentation trees.
`tooling/ci/docs-only-gate.sh` makes that call with the classifier the *base* commit carries, never
the head's own copy, and `node --test tooling/ci/docs-only.test.mjs` tests both. `ci.yml` checks
out the base with full history — `github.event.pull_request.base.sha` on a pull request,
`github.event.merge_group.base_sha` on a merge-queue entry — and that classifier then computes the
merge base against the head. `codeql.yml` has no pull-request trigger; its merge-queue analysis uses
`github.event.merge_group.base_sha`. A base commit older than this gate has no gate to run, so the workflow
definition applies the same allowlist itself; no file from the head's tree is ever executed. The gate
fails closed — an empty change, an unreadable base, an unobtainable head commit, a missing or invalid
SHA, or a detector failure runs every job. Only a documentation-only pull request or merge-queue
entry skips the `lint`, `tooling` and `tests` lanes — the `rust` aggregate then passes without them —
and skips the CodeQL analysis of that merge-queue entry; `corpus` runs on every pull request, merge
group and main push, pure documentation included, so a malformed spec or ADR fails before merge. A
main push always runs all of them: it has no base to compare against.

Workspace tests run under `tooling/ci/test-supervisor.sh`. It preserves the command's output and
exit status, applies the documented credential masking, and on its deadline retains process/thread
diagnostics before terminating the supervised tree. A hang must be fixed at its owning test or
synchronization boundary; a longer timeout or a manual waiver is not a root-cause fix.

## Decisions

One decision, one ADR. When a change picks one option among real alternatives — a type boundary, a
persistence choice, a dependency — record it under `.agents/adr/` with the templates and lifecycle
described there. Routine work needs no ADR.

## Dependencies

Dependencies resolve from the published registry. No path dependencies on sibling repositories:
`spoke-schemas` and `spoke-operations` are version pins, never a local or `git` source, so a fresh
clone builds on its own.
