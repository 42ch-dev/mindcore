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

`.github/workflows/ci.yml` runs the `rust` job (the three checks above plus SQLx offline-cache
freshness, the tooling tests and the Node binding tests) and the `corpus` job (specs/ADR lint and
the release tooling) on every pull request, every merge-queue entry and every push to `main`;
`.github/workflows/codeql.yml` holds the advanced CodeQL analyses with the same coverage plus a
weekly schedule. A push to any other branch runs neither: its pull request runs both on the same
head commit.

A pull request is documentation-only when every file between its merge base and its head is one of:
`README*.md` at the repository root, Markdown under `docs/` or `.agents/`, the root `LICENSE`,
`docs/assets/architecture.archify.json`, `docs/assets/architecture.svg`, or a `.gitkeep` under
`docs/` or `.agents/`. Markdown anywhere else — `crates/**` test fixtures, `tooling/**`,
`.github/**`, other root files — is source or test input, and so is any executable, workflow,
script or config file below the documentation trees.
`tooling/ci/docs-only-gate.sh` makes that call with the classifier the *base* commit carries, never
the pull request's own copy, and `node --test tooling/ci/docs-only.test.mjs` tests both. Both
workflows check out `github.event.pull_request.base.sha` with full history, and that classifier then
computes the merge base against the pull request head. A base commit older than this gate has no gate
to run, so the workflow definition applies the same allowlist itself; no pull-request file is ever
executed. The gate fails closed — an empty change, an unreadable base, an unobtainable head commit or
a detector failure runs every job. Only a documentation-only pull request skips the heavy `rust` job
and CodeQL analyses; `corpus` runs on every pull request, merge group and main push, pure
documentation included, so a malformed spec or ADR fails before merge. A merge group and a main push
always run all of them: the gate classifies pull requests, and no other event has a pull-request
payload to compare.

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
