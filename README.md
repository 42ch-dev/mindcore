# mindcore

[![CI](https://github.com/42ch-dev/mindcore/actions/workflows/ci.yml/badge.svg)](https://github.com/42ch-dev/mindcore/actions/workflows/ci.yml)
[![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)
[![Rust: stable](https://img.shields.io/badge/rust-stable-orange.svg)](https://www.rust-lang.org/)
[![crates.io](https://img.shields.io/crates/v/mindcore-base.svg)](https://crates.io/crates/mindcore-base)

**Mindcore keeps a Mind's memory, knowledge, and cognition in one embedded store and exposes them through plain calls.**

Mindcore is a Rust library for applications that need a Mind. It stores what an agent *heard*, what it *adopted* as its own knowledge, and what it currently *judges* true in separate records. The provenance that links those records survives every revision.

**English** | [简体中文](README.zh-CN.md)

## What a Mind is

A Mind is one memory space, and its id is the space id. `mindcore-sqlite` keeps one registry with no second identity for a Mind. As a result, the registry row, the space, and the cognition carrier cannot disagree. `mindcore_runtime::minds` provides the in-process entry points. `create` writes the space, the cognition carrier, the registry row, and the owner's default grant in one transaction, and it leaves no row on a refusal. `list` and `get` read the registry back under the caller's live grants.

| Record | Stored as | Question it answers |
| --- | --- | --- |
| Memory | candidate reviewed into a retained record | What did the agent hear or observe? |
| Knowledge | scoped `KnowledgeEntry` with revisions | What did the agent adopt for itself, and from where? |
| Cognition | append-only carrier records derived into `MindState` | What does the agent currently judge true, and on what basis? |

`mindcore-base` defines those record types and their invariants with no I/O. `mindcore-sqlite` is the sole implementation that persists them. Reading a memory never turns it into a personal belief. A change in a shared source never changes an adopted entry silently. Only an explicit carrier update changes the current judgment.

`mindcore_runtime::Mind` is the handle for one Mind. `open` performs one registry read, and every operation re-reads live state in its own transaction. The handle caches no grant and confers no grant. `capture`, `recall`, and `review` call the memory adapter, and the lifecycle operations send one request each to that adapter. `knowledge_get`, `knowledge_put`, and `knowledge_list` call the scoped store. `cognition_read` and `deliberate` reach the current judgment and its workflows. Read [Concepts](docs/concepts.md) for the record model and [Quick start with one Mind in process](docs/quickstart.md) for the guided calls.

## Four ways to reach one

All four forms reach one kernel, so one authorization rule applies to each. Before reading any target, Mindcore admits the `(principal, Mind)` pair against live grants. The cross-process contract is SPOKE Connect, and there is no HTTP API.

| Form | Who it is for | Carried by | Status at this head |
| --- | --- | --- | --- |
| In-process Rust | Rust hosts that link the library into their own process | `mindcore-runtime` (`minds::{create, list, get}` and the `Mind` handle) | Published public crate on crates.io ([SemVer policy](docs/semver.md)). Declared in [`Cargo.toml`](Cargo.toml), resolved in [`Cargo.lock`](Cargo.lock), and tracked by [release tags](https://github.com/42ch-dev/mindcore/tags). |
| SPOKE peer | Any SPOKE Connect peer | `mindcore-daemon` over a Unix socket, or a host that assembles `MindcoreServe` directly | Built in this repository with `publish = false`. |
| In-process TSX | Native Shell or TypeScript hosts whose engine links the nshm. This is the only in-process TypeScript host form. | `crates/mindcore-nshm`, the single typed `"mindcore"` module (`MindcoreClient`, `MindHandle`, `MindcoreRefusal`) | Public crate ([SemVer policy](docs/semver.md)). Provides typed lifecycle calls (create, list, get, open, and `openMindAs` for cell principals), typed reads (single and paged Knowledge, cognition, Memory recall and records, and the context pack), keyed writes that return a receipt with provenance and structured refusals, and `deliberate` behind the opt-in `deliberation` feature. |
| CLI and stdio MCP | Coding agents, shells, and MCP clients on macOS, Linux, or Windows | `crates/mindcore-cli` (the `mindcore` binary), with no daemon, Unix socket, TCP port, or Node runtime | Public crate ([SemVer policy](docs/semver.md)). Provides CLI subcommands, the `mindcore mcp` stdio JSON-RPC 2.0 server, and the embedded `mindcore --skill` text ([Use the CLI and stdio MCP server](docs/cli-mcp.md)). |

The Native Shell nshm calls the facade in process rather than dialing another process. TSX imports only `"mindcore"`. A TypeScript host that connects to a daemon uses the SPOKE peer form, not the Native Shell form. Every form reads and writes the same SQLite store through `mindcore-sqlite`.

## Crates

One repository contains one kernel. The 6 public crates publish to crates.io in dependency order under the [SemVer policy](docs/semver.md). **3 are user-facing entry-point crates** (`mindcore-runtime`, `mindcore-nshm`, and `mindcore-cli`). **3 are internal foundation crates** (`mindcore-base`, `mindcore-spi`, and `mindcore-sqlite`). Those 3 publish because crates.io requires transitive dependencies in the public dependency graph to publish alongside entry-point crates, and most hosts do not depend on them directly. The 3 private crates set `publish = false`, so `cargo publish` refuses them. They build only from a checkout as this repository's delivery tools and internal test crate, not as a supported public API. Machine configuration owns version authority. [`Cargo.toml`](Cargo.toml) declares dependency ranges, [`Cargo.lock`](Cargo.lock) records resolved versions, [release tags](https://github.com/42ch-dev/mindcore/tags) carry published identities, and [`tooling/semver/check.mjs`](tooling/semver/check.mjs) checks the policy. This page restates none of them.

A host must take the whole mindcore family from one source: either matching published releases from crates.io or one Git revision, `{ git = "https://github.com/42ch-dev/mindcore" }`, when building against unreleased changes. Do not select registry and Git separately per crate, or a host can load two copies of the same types.

| Crate | Visibility | Role | Stability promise | Source authority |
| --- | --- | --- | --- | --- |
| [`mindcore-runtime`](crates/mindcore-runtime/README.md) | public | entry-point (Rust) | [SemVer policy](docs/semver.md) | Declared in [`Cargo.toml`](Cargo.toml), resolved in [`Cargo.lock`](Cargo.lock) |
| [`mindcore-nshm`](crates/mindcore-nshm/README.md) | public | entry-point (Native Shell or TypeScript) | [SemVer policy](docs/semver.md) | Declared in [`Cargo.toml`](Cargo.toml), resolved in [`Cargo.lock`](Cargo.lock) |
| [`mindcore-cli`](crates/mindcore-cli/README.md) | public | entry-point (CLI and stdio MCP) | [SemVer policy](docs/semver.md) | Declared in [`Cargo.toml`](Cargo.toml), resolved in [`Cargo.lock`](Cargo.lock). Builds the `mindcore` binary. |
| [`mindcore-base`](crates/mindcore-base/README.md) | public | internal foundation (transitive dep) | [SemVer policy](docs/semver.md) | Declared in [`Cargo.toml`](Cargo.toml), resolved in [`Cargo.lock`](Cargo.lock) |
| [`mindcore-spi`](crates/mindcore-spi/README.md) | public | internal foundation (transitive dep) | [SemVer policy](docs/semver.md) | Declared in [`Cargo.toml`](Cargo.toml), resolved in [`Cargo.lock`](Cargo.lock) |
| [`mindcore-sqlite`](crates/mindcore-sqlite/README.md) | public | internal foundation (transitive dep) | [SemVer policy](docs/semver.md). The shipped migration set is immutable. | Declared in [`Cargo.toml`](Cargo.toml), resolved in [`Cargo.lock`](Cargo.lock) |
| `mindcore-daemon` | private | workspace binary | None outside this workspace | Git, `publish = false`. Builds the `mindcore-daemon` binary. |
| `mindcore-reference` | private | workspace utility | None outside this workspace | Git, `publish = false`. Optional host-side rendering and probe. |
| `mindcore-consumer-tests` | private | workspace tests | None outside this workspace | Git, `publish = false`. External consumer journeys over `mindcore-runtime`. |

All 6 public crates are published in dependency order to crates.io with Trusted Publishing via GitHub OIDC. Hosts should select the whole family from one source (either matching registry releases from crates.io or one Git revision) and never mix registry and Git crates per crate, or a host can load two copies of the same types.

### Additive features

The knowledge, SPOKE, and deliberation layers ship as Cargo features of `mindcore-runtime`, not as separate crates. The default feature set is `default = ["spoke", "deliberation"]`. That includes the `Mind` facade, the SPOKE protocol adapter, and the reasoner-driven settlement path, with no transport. Select only what you need with `default-features = false`.

| Selection | What it compiles |
| --- | --- |
| `features = ["knowledge"]` | Document grammar, compiler, and bare-Git store only. No SQLite and no SPOKE protocol adapter. |
| `features = ["spoke"]` | `knowledge` plus the `Mind` facade, the SPOKE protocol adapter, and the in-process entry points. Transport-free. |
| `features = ["deliberation"]` | The reasoner-driven settlement path (`Mind::deliberate`). Implies `spoke` and forwards `mindcore-spi/deliberation`. |
| `features = ["serving"]` | The Connect serving API. Implies `deliberation` and `spoke`, enables `mindcore-sqlite/serving`, and adds `spoke-connect` with its remote adapter plus `tokio-completion`. |

`tokio-completion` is the host-selected async executor adapter and stays off by default. `test-gates` is a dev-dependency-only test helper that never reaches a host. `mindcore-sqlite` also defines `serving` (which adds `spoke-connect`) and `test-gates`. `mindcore-spi` enables `deliberation` by default and turns it off with `default-features = false`.

```toml
[dependencies]
mindcore-runtime = { git = "https://github.com/42ch-dev/mindcore", default-features = false, features = ["serving"] }
```

`mindcore-nshm` has no default features. It depends on `mindcore-runtime` with `default-features = false, features = ["spoke"]`, so its default closure handles persistence only and links no transport. Its `deliberation` feature forwards `mindcore-runtime/deliberation` and exports `handle.deliberate`.

## Quickstart

```toml
[dependencies]
# Depend on the single entry-point crate `mindcore-runtime`; it re-exports the types Rust hosts
# need. Keep the whole mindcore family from one source (matching crates.io releases or one Git
# revision): mixing a registry crate beside a Git crate of the same family loads a second copy of
# the same types, and the facade will not accept them.
mindcore-runtime = { git = "https://github.com/42ch-dev/mindcore" }
```

This snippet enables `mindcore-runtime`'s default features and re-exports the storage, boundary, and SPI types that Rust hosts need (matching [`crates/mindcore-consumer-tests/Cargo.toml`](crates/mindcore-consumer-tests/Cargo.toml)). A host that needs a narrower or serving build sets `default-features = false` as described in [Additive features](#additive-features). Direct raw carrier editing through `append_cognition_record` (step 6 in [Quick start with one Mind in process](docs/quickstart.md#6-write-the-carrier-and-read-the-judgment)) also uses `mindcore-base` from the same revision.

The checkout's [`Cargo.toml`](Cargo.toml) and [`Cargo.lock`](Cargo.lock) own the full runnable example and its resolved dependency set. The SPOKE crates, the async runtime that drives the sample futures, and `serde_json` come from those files. [Quick start with one Mind in process](docs/quickstart.md) follows the same path. A host can depend on the published crates.io family (using matching releases declared in [`Cargo.toml`](Cargo.toml) and resolved in [`Cargo.lock`](Cargo.lock)), or use one Git revision when developing against unreleased changes. `MindStore::open` uses single-threaded host services, and the facade never looks up an async runtime. A host with its own executor supplies `HostServices` through `open_with_services`. `crates/mindcore-consumer-tests/tests/host_runtime.rs` drives a default-feature store on a bare poll loop.

[Quick start with one Mind in process](docs/quickstart.md) walks through creating a Mind, capturing, reviewing, recalling, writing the carrier, reading the derived judgment, and deliberating with a host reasoner. Its runnable program is `mind_facade`. The `iteration_01` example asserts the full record lifecycle: adoption, doubt, evidence, a shared change, a reopen, and the refusals.

```sh
cargo run --locked -p mindcore-runtime --example mind_facade
cargo run --locked -p mindcore-sqlite --example iteration_01
```

Read [Concepts](docs/concepts.md) for the record model, revision rules, and provenance.

## Source import and production runs

The same handle admits a batch of source documents and journals a production run over them. `import_documents` sends each source through the document gate and returns the pinned `(entry_id, version, commit, digest)` it committed under. `read_document` reads that version's exact bytes back. An import is **create-only**. `correction_round` changes the request identity, not the version fence. Replaying a source requires resending the original `batch_id`, `correction_round`, and bytes. Changing any of those values requires an unused id.

An import returns one of four states: **committed**, **terminal incomplete**, **in-flight or uncertain**, or **committed but unreadable**. Only the last state requires a repair by replaying the exact original identity and bytes. That repair is best-effort. The replay returns the unchanged committed receipt whether or not the missing row write succeeds, so confirm the pinned versions read back before you continue. `start_ingest` seeds a run from one wholly committed receipt and its complete ordered outcome list. The built-in `mindcore-source-memory-v1` methodology extracts and reviews every chunk outside any storage transaction. `resume_ingest` continues the same run after a reopen without duplicating a Memory. A terminal-partial import cannot seed a run.

Read [Quick start with one Mind in process](docs/quickstart.md) for each state, the run journal, the persisted report, and the consumer journeys.

## Serving a peer

`mindcore-daemon` is the reference host for the SPOKE peer form. It runs one process, one store file, and one Unix socket, configured by a TOML file whose every table denies unknown keys. It takes a single-instance lock before opening the store, so one process serves one database file. On `SIGTERM` or `SIGINT`, it drains active responders instead of dropping them. A second instance on the same store exits with code 2.

```sh
cargo run --locked -p mindcore-daemon -- --config daemon.toml
```

What `mindcore-daemon` serves comes from `mindcore-runtime`. `MindcoreServe` composes the workflow engine, the routed knowledge API, the host's memory service, and optional history and adoption APIs into a `MindcoreSurface`. Advertised `capabilities` and `tools` derive from what the server actually provides, never from a host-supplied string. Connect is opt-in. `mindcore-runtime`'s `serving` feature implies `deliberation` and `spoke`, enables `mindcore-sqlite/serving`, and adds `spoke-connect` with its remote adapter plus `tokio-completion`. The default build links no transport. An embedding host that supplies transport, identity, admission, and a journal publisher assembles the same `MindcoreSurface` itself and needs no daemon.

Read [Serve a peer](docs/serving.md) for the host obligations, the `ServeFaces` fields, and the served-operation list.

## CLI, stdio MCP, and agent skill

`mindcore-cli` builds the standalone `mindcore` binary for macOS, Linux, and Windows. It needs no sidecar daemon, Unix socket, TCP port, or Node runtime. Connection settings come from flags or `MINDCORE_*` environment variables with no credentials. By default, `mindcore mcp` serves least-privilege tools and provenance-backed `mind_capture`. Admin writes require `--allow-admin-writes` and live SQLite grants. `mindcore --skill` prints the embedded specification verbatim.

```sh
cargo build --locked --release -p mindcore-cli
mindcore --skill
mindcore status --json
mindcore mcp
```

Read [Use the CLI and stdio MCP server](docs/cli-mcp.md) for flags, exit codes, subcommands, and MCP configuration. The embedded source is [`crates/mindcore-cli/SKILL.md`](crates/mindcore-cli/SKILL.md), and the thin repository skill entry point is [`.agents/skills/mindcore/SKILL.md`](.agents/skills/mindcore/SKILL.md).

## Storage and guarantees

- **Multi-process exclusive writer, unlimited readers, and concurrent SQLite writes (Route B + Route A-lite).** `mindcore-sqlite` opens the SQLite file through `MindStore::open` and `OpenMode::{ReadWrite, ReadOnly, Auto}` over one connection and one append-only embedded migration set, enabling WAL, foreign keys, and a busy timeout. In one process, a unified `OwnerRegistry` covers both `MindStore` and `TenantDb`, and `MindStore::from_tenant` reuses an existing tenant connection. A conflicting independent `ReadWrite` open returns `StoreError::AlreadyOpen` without touching the file. Worker-owned teardown releases the OS lock and owner claim only after the SQLite connection closes. Across processes, Route B keeps one exclusive `ReadWrite` writer guarded by a non-blocking companion OS lock at `<store-dir>/.<db-file-name>.writer.lock` (never calling `flock` on the `.sqlite3` file), alongside unlimited `ReadOnly` readers opened with `PRAGMA query_only = ON` and `ReadOnlyStore::open_read_only` for bare-Git knowledge with zero writes. Route A-lite extends `OpenMode::Auto` (Native Shell `mode: "auto"`) to fall back to `AccessMode::SharedSqlite` when another process holds the writer lock: pure single-transaction SQLite atomic writes (`capture`, `ensure_subject`, `fence_subject`, `issue_grant`, and `revoke_grant`) serialize safely across processes via `BEGIN IMMEDIATE`, WAL, and `busy_timeout`, while non-SQLite, bare-Git, multi-step, and 2-phase `journal_dir` projection writes remain `ReadWrite`-exclusive and fail fast with retryable `READ_ONLY_SECONDARY`. Secondary handles (`ReadOnly` or `SharedSqlite`) can promote in place with `try_promote_writer()` and `tryPromoteWriter()` once the writer exits. `.mindcore-open.lock` still serializes initialization and migration. Symbolic links and hard-linked files (`nlink() > 1`) are refused instead of followed or opened under two names. Read [Storage compatibility](docs/storage-compatibility.md), the [multiprocess single-writer ADR](.agents/adr/implemented/architecture/2026-12-25-multiprocess-single-writer-readers.md), and the [concurrent SQLite Route A-lite ADR](.agents/adr/implemented/architecture/2026-12-25-concurrent-sqlite-route-a-lite.md).
- **Idempotent writes with receipts.** The keyed writes (`capture`, `review`, `absorb`, `adopt`, `knowledge_put`, `knowledge_put_carrier`, and `write_document`) require a caller key of `1..=128` control-free bytes and return their settled receipt. Sending the same key with the same request replays the recorded outcome and receipt (`replayed: true`) instead of repeating the effect. Sending a different request under that key returns `IDEMPOTENCY_CONFLICT`. Receipt resolution happens only under the handle's own principal and Mind, after re-reading the live grant. An uncertain settlement stays `OUTCOME_UNCERTAIN` and resolves under the same key. `ensure_subject`, `freeze`, and `unfreeze` are outside the keyed set. They are naturally idempotent or unkeyed state transitions and return no receipt.
- **Conditional revisions.** `expected_base_revision` makes every knowledge update a compare-and-swap operation. A refusal leaves the row untouched.
- **Provenance that resolves.** An adopted copy anchors to its source scope, entry, and revision. It resolves through the source's retirement chain, so it names the live target entry rather than a retired entry.
- **Immutable migrations.** A published migration file never changes, and the lock records its sha256. New schema arrives as appended files. A database whose applied set is a prefix of the embedded set reopens and applies the appended files. Mindcore refuses a newer, divergent, unrecognized, or unfinished schema by typed name. It keeps the main database and any pending `-wal` byte-identical, and it never recreates or converts the database. A downgrade is not a recovery.

Read [Storage compatibility](docs/storage-compatibility.md) for what `open` accepts and refuses, and [SemVer and storage compatibility policy](docs/semver.md) for the versioning policy.

## Status and limits

- **Mind-level only.** The facade and `MindcoreSurface` expose Mind-level operations only. Space-level capabilities beneath them form an advanced API that Mindcore does not expose, and operations not yet served per Mind are not composed.
- **No HTTP API.** This repository contains no HTTP listener, route, or request type. The cross-process contract is SPOKE Connect.
- **No data migration.** Mindcore does not move existing stores or providers into its store, and there is no upgrade tool.
- **Exclusive writer, unlimited readers, and concurrent SQLite writes (Route B + Route A-lite).** Only one process holds exclusive `ReadWrite` ownership of a database file at a time, guarded by the companion writer lock `.<db-file-name>.writer.lock` (Route B). Additional processes can open `ReadOnly` directly, or fall back to `AccessMode::SharedSqlite` under `OpenMode::Auto` (`mode: "auto"`) (Route A-lite). In `SharedSqlite`, single-transaction pure SQLite atomic writes serialize across processes through `BEGIN IMMEDIATE`, WAL, and `busy_timeout`, while non-SQLite, bare-Git, multi-step, and 2-phase `journal_dir` projection writes remain `ReadWrite`-exclusive and fail fast with `READ_ONLY_SECONDARY`. Secondary handles can read live WAL state and bare-Git knowledge with zero Git writes, and can retry promotion with `try_promote_writer()` and `tryPromoteWriter()` after the writer exits. Read the [multiprocess single-writer ADR](.agents/adr/implemented/architecture/2026-12-25-multiprocess-single-writer-readers.md) and the [concurrent SQLite Route A-lite ADR](.agents/adr/implemented/architecture/2026-12-25-concurrent-sqlite-route-a-lite.md).
- **Bounded list, paged reads.** `knowledge_list` keeps its 512-live-row bound and returns `COLLECTION_OVER_CAPACITY` above it. `knowledge_list_page` and `recall_context`'s Knowledge slot read the same admitted rows in `1..=512`-row keyset pages under an opaque cursor, so callers can page or pack larger collections without truncation. Memory reads keep the adapter's page bound. `recall.maxItems` and a record list's `limit` are `1..=100`. A malformed, foreign, or moved cursor returns `CURSOR_INVALID`. The pack pins one snapshot digest and revalidates it on release. If a row or covering grant changes during provider work, Mindcore returns `REVISION_CONFLICT` instead of a partial pack.
- **Typed Native Shell module, persistence-only by default.** `crates/mindcore-nshm` registers one `"mindcore"` nshm. It exports `MindcoreClient` with a host-owned authority root, tenant, authenticated principal, and optional `mode: "read_write" | "read_only" | "auto"`, plus `accessMode()` and `tryPromoteWriter()`. It also exports the `MindHandle` instances that `MindcoreClient` opens, including a cell principal's granted handle from `openMindAs`. Keyed writes (`capture`, `review`, `absorb`, `adopt`, `knowledgePut`, `knowledgePutCarrier`, and `writeDocument`) require an `idempotencyKey` and return a receipt with provenance. `issueGrant` and `revokeGrant` take a key but return no `WriteReceipt`, and `ensureSubject` is unkeyed. `writeReceipt` resolves a key only under the handle's own principal and Mind, and `listGrants` is exported alongside them. `adopt` copies from the host's `adoptionRoute` (`{ scopeId, sourceCollection }`) bound at open and returns `NOT_AUTHORIZED` without one, so no request selects a source. `MindcoreClient.parseRefusal` preserves a refusal's `code` and `details`. The default closure links neither `deliberation` nor the serving transport. Building with the `deliberation` Cargo feature and injecting Rust providers through the Rust-only `MindcoreClient::set_providers` helper exports `handle.deliberate`. The headless fixture in `fixtures/native-shell-consumer/` compiles it against the declarations that Native Shell generates. That fixture drives keyed writes and their receipts, a cell-grant handle, a page walk past 512 rows, and the context pack.

## Contributing and changelog

Contributor conventions and local checks are in [CONTRIBUTING.md](CONTRIBUTING.md). Release history is in [CHANGELOG.md](CHANGELOG.md). Agents working in this repository rather than embedding the library should read [For agents](docs/for-agents.md). Publishing steps are in [Release to crates.io](docs/releasing.md).
