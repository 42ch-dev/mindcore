# ADR: Single-binary `mindcore-cli`, least-privilege stdio MCP, and expanded public cohort

Status: implemented — `mindcore-cli` ships the standalone `mindcore` binary, stdio MCP server, and embedded agent skill, and joins the public publish cohort owned by `tooling/semver/check.mjs`
Date: 2026-12-27
Related: `2026-11-25-three-delivery-forms.md`, `2026-12-05-public-crate-release-boundary.md`, `2026-12-08-mind-access-as-an-nshm.md`, `2026-12-25-five-crate-consolidation-and-additive-features.md`, `2026-12-25-concurrent-sqlite-route-a-lite.md`, `2026-12-26-shared-sqlite-pure-review.md`
Supersedes: `2026-12-25-five-crate-consolidation-and-additive-features.md` (the five-crate cohort count and topological list only: `mindcore-cli` joins the public cohort owned by `tooling/semver/check.mjs`; the consolidation of `mindcore-knowledge` and `mindcore-spoke` into `mindcore-runtime` and its additive Cargo features still stand)

## Problem

Before `mindcore-cli`, operating a Mindcore authority required writing Rust against `mindcore-runtime`, running `mindcore-daemon` over a Unix socket, or embedding `mindcore-nshm` inside a Native Shell host. Agents, shell scripts, and local operators had no single binary to bootstrap a tenant and Mind, manage subjects and grants, inspect pending candidates, assemble frames, retire Knowledge entries, or connect an MCP client over stdio.

Separating the CLI from the public cohort would keep it Git-only and outside the repository's SemVer and release verification chain. An unrestricted MCP tool surface would also expose administrative writes, promotion, and Knowledge retirement to any agent session by default.

## Decision

The workspace ships `crates/mindcore-cli` with a single binary (`[[bin]] name = "mindcore"`) and adds `mindcore-cli` to the public publish cohort.

- **Zero-glue bootstrap and lifecycle commands.** The CLI exposes tenant and Mind administration alongside reads and writes (`mind create`, `mind list`, `mind get`, `subject ensure`, `grant issue`, `grant revoke`, `grant list`, `candidates list`, `frame`, `knowledge supersede`, `knowledge revoke`, plus status, recall, search, capture, review, adopt, receipt, and source commands). All commands call `mindcore-runtime` with `default-features = false, features = ["spoke"]`, so the binary links no serving transport or deliberation stack.
- **Least-privilege stdio MCP.** `mindcore mcp` serves JSON-RPC over stdio with a fixed default tool registry (`DEFAULT_MCP_TOOLS` in `crates/mindcore-cli/src/meta.rs`) covering status, reads, frame assembly, source reading, and candidate `capture`. Administrative tools (`ADMIN_MCP_TOOLS`: review, Knowledge put, supersede, revoke, adopt, and write receipt) are hidden from `tools/list` and refused unless `--allow-admin-writes` is passed. `capture --auto-promote` and MCP `auto_promote: true` require `--allow-admin-writes`, check live `review` and `records_write` grants (`ensure_live_auto_promote_grants`), and derive deterministic bounded idempotency keys (`derive_auto_promote_key`).
- **Close-before-reply writer lock handoff.** `OpenedTenant::close` and `OpenedMind::close` explicitly close the underlying store handle before a command finishes or replies, so sequential CLI or MCP invocations release the companion writer lock promptly instead of racing teardown.
- **Embedded agent skill with drift guard.** `mindcore --skill` prints `SKILL.md` embedded via `include_str!` (`SKILL_MD`). The automated test `skill_flag_and_drift_guard` verifies that every leaf CLI subcommand, MCP tool name, and environment variable matches the embedded skill document.
- **Public publish cohort expansion.** `mindcore-cli` sets `publish = true` and joins `PUBLISHABLE` in `tooling/semver/check.mjs`. This extends `2026-11-25-three-delivery-forms.md` with a standalone CLI and stdio MCP form without adding an HTTP API. Exact cohort membership, topological order, and per-crate `verify-*`/`publish-*` job ordering stay authoritative in `tooling/semver/check.mjs` and `.github/workflows/release.yml`, not copied here.

## Alternatives considered

- **Keep `mindcore-cli` private (`publish = false`).** Rejected. Operators and MCP users could not install a released binary from crates.io, and `tooling/semver/check.mjs` would skip the CLI package.
- **Expose all MCP tools by default.** Rejected. Default MCP sessions should read context and stage pending candidates only; exposing promotion, adoption, and Knowledge retirement without an explicit flag widens agent write authority unnecessarily.
- **Bundle a second HTTP server inside `mindcore-cli`.** Rejected. `2026-11-25-three-delivery-forms.md` excludes an HTTP API; stdio MCP satisfies local agent hosts without adding a listener, auth layer, or duplicate wire surface.
- **Maintain `SKILL.md` only in external documentation.** Rejected. External docs drift from CLI flags and MCP tool names. Embedding `SKILL.md` and testing it with `skill_flag_and_drift_guard` makes drift fail CI.

## Consequences

- Agents and operators can bootstrap and drive a local Mindcore authority from one binary over CLI or stdio MCP with no Rust glue code or background daemon.
- `DEFAULT_MCP_TOOLS` limits unprivileged MCP callers to reads and staged captures; opt-in `--allow-admin-writes` unlocks promotion and Knowledge retirement, gated by live grants and `AccessMode`.
- Explicit `close` calls before reply avoid transient `WriterLocked` races when chaining CLI commands.
- Adding a CLI subcommand, MCP tool, or `MINDCORE_*` environment variable requires updating `crates/mindcore-cli/SKILL.md` in the same change or `skill_flag_and_drift_guard` fails.
- The release workflow adds verification and publication steps for `mindcore-cli` after its dependencies in topological order, as declared in `.github/workflows/release.yml`.

## Implementation evidence

- `crates/mindcore-cli/Cargo.toml` (`publish = true`, `[[bin]] name = "mindcore"`, `mindcore-runtime` with `features = ["spoke"]`)
- `crates/mindcore-cli/src/meta.rs` (`SKILL_MD`, `ALL_ENV_VARS`, `DEFAULT_MCP_TOOLS`, `ADMIN_MCP_TOOLS`)
- `crates/mindcore-cli/src/cli.rs` (`Command`, `MindCommand`, `SubjectCommand`, `GrantCommand`, `CandidatesCommand`, `KnowledgeCommand`)
- `crates/mindcore-cli/src/mcp.rs` (`tool_registry`, `allow_admin_writes`, `auto_promote`)
- `crates/mindcore-cli/src/ops.rs` (`capture_auto_promote`, `derive_auto_promote_key`, `ensure_live_auto_promote_grants`)
- `crates/mindcore-cli/src/context.rs` (`OpenedTenant::close`, `OpenedMind::close`)
- `crates/mindcore-cli/tests/cli_and_mcp.rs` (`skill_flag_and_drift_guard`)
- `crates/mindcore-cli/tests/lifecycle_and_frame.rs`, `crates/mindcore-cli/tests/phase_b_retire_and_shared_sqlite.rs`
- `tooling/semver/check.mjs` (`PUBLISHABLE`) and `.github/workflows/release.yml`
