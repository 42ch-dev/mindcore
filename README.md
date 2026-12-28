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

An authenticated `assemble_mind_frame` returns the unified three-layer `MindFrame`: hard rules in `m1`/`m1_proc`, `cognition` carrying the registered carrier's derived `MindState` (absent when no current-view judgment exists), admitted non-carrier, non-spec Knowledge entries in `fact_knowledge` under the remaining request budget after `m2`, and `completeness_flags.retrieval_readiness` reporting lexical-only versus hybrid retrieval channels. Soft items that do not fit are named in `completeness_flags.truncated` rather than cut, and empty optional fields are omitted on the wire so older serialized frames stay byte-identical. These layers are read under live `knowledge_read` admission. Separately, `recall_context` excludes the registered cognition carrier (`minds.carrier_entry_id`) from its Knowledge slot on every path, so carrier bytes never enter `KnowledgeSlot.entries` or `tokens_used`. The snapshot digest still folds every admitted live non-document row (including the carrier) so cursors and `REVISION_CONFLICT` checks stay exact, and the carrier stays readable through `knowledge_get(carrier_entry_id)` and `cognition_read` ([facade specification](.agents/specs/architecture/facade.md)).

The kernel-native history APIs `knowledge_list_retired` and `knowledge_history_chain` read under live `knowledge_read` in one rolled-back read transaction, so they work in `ReadOnly` and `SharedSqlite` modes. `knowledge_list_retired(limit, cursor)` pages retired (superseded or revoked) non-document rows in `entry_id` order (`1..=512` rows per page, opaque `kr1.` cursor), and `knowledge_history_chain(entry_id)` walks predecessor and successor lineage with retained revision checkpoints and `cycle`/`truncated` flags. These in-process reads do not extend the SPOKE wire `HistoryPort`, which still refuses superseded or revoked rows and lists no retired rows. Capture provenance is typed through `extensions.mindcore.provenance_kind`: `document_span` (default) anchors a file byte range, while `conversation_ref` (`conversation_id`/`turn_id`/`message_id`) and `manual_note` (`author_id`/`note`) record attribution without a byte span. Only `document_span` is verified as a file anchor by frame verification; non-document anchors are attribution proof ([mind model specification](.agents/specs/architecture/mind-model.md)).

`Mind::search(query, limit)` runs admitted document search with hybrid lexical-plus-vector ranking when `MindProviders.embedder` is installed and reports a serving `identity()`; it embeds the query outside any transaction and validates vector shape and dimension. Without an embedder, without an identity, or when the embedder returns `EmbeddingsUnavailable`, it falls back to lexical ranking unchanged. `Mind::search_with_vector(query, vector, limit)` ranks a caller-supplied `mindcore_spi::VectorQuery` alongside lexical without calling the host embedder. Both paths admit candidates first and re-authorize every hit under live grants.

## Four ways to reach one

All four forms reach one kernel, so one authorization rule applies to each. Before reading any target, Mindcore admits the `(principal, Mind)` pair against live grants. The cross-process contract is SPOKE Connect, and there is no HTTP API.

| Form | Who it is for | Carried by | Status at this head |
| --- | --- | --- | --- |
| In-process Rust | Rust hosts that link the library into their own process | `mindcore-runtime` (`minds::{create, list, get}` and the `Mind` handle) | Published public crate on crates.io ([SemVer policy](docs/semver.md)). Declared in [`Cargo.toml`](Cargo.toml), resolved in [`Cargo.lock`](Cargo.lock), and tracked by [release tags](https://github.com/42ch-dev/mindcore/tags). |
| SPOKE peer | Any SPOKE Connect peer | `mindcore-daemon` over a Unix socket, or a host that assembles `MindcoreServe` directly | Built in this repository with `publish = false`. |
| In-process TSX | Native Shell or TypeScript hosts whose engine links the nshm. This is the only in-process TypeScript host form. | `crates/mindcore-nshm`, the single typed `"mindcore"` module (`MindcoreClient`, `MindHandle`, `MindcoreRefusal`) | Public crate ([SemVer policy](docs/semver.md)). Provides typed lifecycle calls (`createMind`, `listMinds`, `getMind`, `openMind`, `openMindAs`), typed reads (single and paged Knowledge, retired knowledge via `listRetiredKnowledge` and supersession chains via `knowledgeHistory`, cognition, Memory recall and records, candidates, `assembleMindFrame` with `cognition`, `facts` and `completenessFlags.retrievalReadiness`, and the context pack), keyed writes with receipts and structured refusals (including `updateRecord` and `deleteRecord`), and `deliberate` behind the opt-in `deliberation` feature. Rust hosts can also install an `Embedder` through `MindcoreClient::set_embedder`. |
| CLI and stdio MCP | Coding agents, shells, and MCP clients on macOS, Linux, or Windows | `crates/mindcore-cli` (the `mindcore` binary), with no daemon, Unix socket, TCP port, or Node runtime | Public crate ([SemVer policy](docs/semver.md)). A library-first crate (`MindcoreCliBuilder` / `MindcoreApp`) plus the `mindcore` binary: provides CLI subcommands, the `mindcore mcp` stdio JSON-RPC 2.0 server, and the embedded `mindcore --skill` text with truthful capability advertisement ([Use the CLI and stdio MCP server](docs/cli-mcp.md)). |

The Native Shell nshm calls the facade in process rather than dialing another process. TSX imports only `"mindcore"`. A TypeScript host that connects to a daemon uses the SPOKE peer form, not the Native Shell form. Every form reads and writes the same SQLite store through `mindcore-sqlite`.

## Crates

One repository contains one kernel. Public crates publish to crates.io in dependency order with Trusted Publishing via GitHub OIDC under the [SemVer policy](docs/semver.md). Entry-point crates are the supported surface for hosts, while their internal foundation dependencies publish alongside them because crates.io requires transitive dependencies in the public dependency graph to publish with entry-point crates. Crates marked `publish = false` under `crates/` and the app-owned Native Shell module crates under `apps/mind-viewer/ext/` refuse `cargo publish`. They build only from a checkout as this repository's delivery tools, viewer extensions, and internal test crate, not as a supported public API. Machine configuration owns version authority. [`Cargo.toml`](Cargo.toml) declares dependency ranges, [`Cargo.lock`](Cargo.lock) records resolved versions, [release tags](https://github.com/42ch-dev/mindcore/tags) carry published identities, and [`tooling/semver/check.mjs`](tooling/semver/check.mjs) checks the policy. This page restates none of them.

A host must take the whole mindcore crate family from one source: either matching published releases from crates.io, or one Git revision (`{ git = "https://github.com/42ch-dev/mindcore" }`) when building against unreleased or prerelease changes. Do not mix registry and Git crates per crate, or a host can load two copies of the same types.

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

The workspace also ships `apps/mind-viewer`, a reference living workbench built on Native Shell and `mindcore-nshm`: reading, searching, and previewing three-layer context, reviewing pending Memory candidates, correcting, superseding, or withdrawing Knowledge with kernel-backed prior versions and retired lists, and editing, withdrawing, or manually adding Memory records with tombstone disclosure. Its optional semantic retrieval is default-off and served by the private `viewer-embedder` module (`apps/mind-viewer/ext/viewer-embedder`, crate `mind-viewer-embedder`, `publish = false`). `viewer-embedder` is the only application crate permitted to declare MindCore dependencies (in-repository path dependencies on `mindcore-spi` and `mindcore-nshm` only) and exports only `attach`, `embed`, and `probe` to TypeScript, imported solely by `src/state/embedder.ts`. Attach is non-blocking and installs an embedder on the client only after a serving identity is learned; unreachable or unconfigured endpoints fall back honestly to keyword/lexical ranking. Default and provider-only builds add no HTTP client or serving transport; the opt-in `serving` feature enables the SPOKE Connect transport, and the private `viewer-embedder` module owns the optional HTTP embedder. The app requests only `{picker: true, clipboard: true}` capabilities, with write-only clipboard access on an explicit press and no network capability in the Native Shell manifest. See the [Mind Viewer specification](.agents/specs/applications/mind-viewer.md) for its architecture, consent tiers, UI contracts, and boundaries.

### Additive features

The knowledge, SPOKE, and deliberation layers ship as Cargo features of `mindcore-runtime`, not as separate crates. The default feature set is `default = ["spoke", "deliberation"]`. That includes the `Mind` facade, the SPOKE protocol adapter, and the reasoner-driven settlement path, with no transport. Select only what you need with `default-features = false`.

| Selection | What it compiles |
| --- | --- |
| `features = ["knowledge"]` | Document grammar, compiler, and bare-Git store only. No SQLite and no SPOKE protocol adapter. |
| `features = ["spoke"]` | `knowledge` plus the `Mind` facade, the SPOKE protocol adapter, and the in-process entry points. Transport-free. |
| `features = ["deliberation"]` | The reasoner-driven settlement path (`Mind::deliberate`). Enables `spoke` and forwards `mindcore-spi/deliberation`. |
| `features = ["serving"]` | The Connect serving API. Enables `deliberation`, `spoke`, and `mindcore-sqlite/serving`, and adds `spoke-connect` with its remote adapter plus `tokio-completion`. |

`tokio-completion` is the host-selected async executor adapter and stays off by default. `test-gates` is a dev-dependency-only test helper that never reaches a host. `mindcore-sqlite` also defines `serving` (which adds `spoke-connect`) and `test-gates`. `mindcore-spi` enables `deliberation` by default and turns it off with `default-features = false`.

```toml
[dependencies]
mindcore-runtime = { git = "https://github.com/42ch-dev/mindcore", default-features = false, features = ["serving"] }
```

`mindcore-nshm` has no default features. It depends on `mindcore-runtime` with `default-features = false, features = ["spoke"]`, so its default closure handles persistence only and links no transport. Its `deliberation` feature forwards `mindcore-runtime/deliberation` and exports `handle.deliberate`.

## Quickstart

```toml
[dependencies]
# Depend on `mindcore-runtime` only; keep the whole mindcore crate family on one source.
mindcore-runtime = { git = "https://github.com/42ch-dev/mindcore" }
```

This snippet enables `mindcore-runtime`'s default features and re-exports the storage, boundary, and SPI types that Rust hosts need (matching [`crates/mindcore-consumer-tests/Cargo.toml`](crates/mindcore-consumer-tests/Cargo.toml)). A host that needs a narrower or serving build sets `default-features = false` as described in [Additive features](#additive-features). Direct raw carrier editing through `append_cognition_record` (step 6 in [Quick start with one Mind in process](docs/quickstart.md#6-write-the-carrier-and-read-the-judgment)) also uses `mindcore-base` from the same source.

The checkout's [`Cargo.toml`](Cargo.toml) and [`Cargo.lock`](Cargo.lock) own the full runnable example and its resolved dependency set. `MindStore::open` uses single-threaded host services, and the facade never looks up an async runtime. A host with its own executor supplies `HostServices` through `open_with_services`. `crates/mindcore-consumer-tests/tests/host_runtime.rs` drives a default-feature store on a bare poll loop.

[Quick start with one Mind in process](docs/quickstart.md) walks through creating a Mind, capturing, reviewing, recalling, writing the carrier, reading the derived judgment, and deliberating with a host reasoner. Its runnable program is `mind_facade`. The `iteration_01` example asserts the full record lifecycle: adoption, doubt, evidence, a shared change, a reopen, and the refusals.

```sh
cargo run --locked -p mindcore-runtime --example mind_facade
cargo run --locked -p mindcore-sqlite --example iteration_01
```

Read [Concepts](docs/concepts.md) for the record model, revision rules, and provenance.

## Source import and production runs

The same handle admits a batch of source documents and journals a production run over them. `import_documents` sends each source through the document gate and returns the pinned `(entry_id, version, commit, digest)` it committed under. `read_document` reads that version's exact bytes back. An import is **create-only**. `correction_round` changes the request identity, not the version fence. Replaying a source requires resending the original `batch_id`, `correction_round`, and bytes. Changing any of those values requires an unused id.

An import returns one of four states: **committed**, **terminal incomplete**, **in-flight or uncertain**, or **committed but unreadable**. Only the last state requires a repair by replaying the exact original identity and bytes. That repair is best-effort. The replay returns the unchanged committed receipt whether or not the missing row write succeeds, so confirm the pinned versions read back before you continue. `start_ingest` starts a run from one wholly committed receipt and its complete ordered outcome list. The built-in `mindcore-source-memory-v1` methodology extracts and reviews every chunk outside any storage transaction. `resume_ingest` continues the same run after a reopen without duplicating a Memory. A terminal-partial import cannot start a run.

Read [Quick start with one Mind in process](docs/quickstart.md) for each state, the run journal, the persisted report, and the consumer journeys.

## Serving a peer

`mindcore-daemon` is the reference host for the SPOKE peer form. It runs one process, one store file, and one Unix socket, configured by a TOML file whose every table denies unknown keys. It takes a single-instance lock before opening the store, so one process serves one database file. On `SIGTERM` or `SIGINT`, it drains active responders instead of dropping them. A second instance on the same store exits with code 2.

```sh
cargo run --locked -p mindcore-daemon -- --config daemon.toml
```

What `mindcore-daemon` serves comes from `mindcore-runtime`. `MindcoreServe` composes the workflow engine, the routed knowledge API, the host's memory service, and optional history and adoption APIs into a `MindcoreSurface`. Advertised `capabilities` and `tools` derive from what the server actually provides, never from a host-supplied string. Connect is opt-in through the `serving` feature described in [Additive features](#additive-features). The default build links no transport. An embedding host that supplies transport, identity, admission, and a journal publisher assembles the same `MindcoreSurface` itself and needs no daemon.

Read [Serve a peer](docs/serving.md) for the host obligations, the `ServeFaces` fields, and the served-operation list.

## CLI, stdio MCP, and agent skill

`mindcore-cli` is both a composable Rust library and the crate that builds the standalone `mindcore` binary for macOS, Linux, and Windows. It needs no sidecar daemon, Unix socket, TCP port, or Node runtime. Connection settings come from flags or `MINDCORE_*` environment variables with no credentials. By default, `mindcore mcp` serves least-privilege tools and provenance-backed `mind_capture`. Admin writes require `--allow-admin-writes` and live SQLite grants. `mindcore --skill` prints the embedded specification verbatim.

Downstream hosts compose their own binary with `MindcoreCliBuilder` and `MindcoreApp`, injecting `MindProviders` (`embedder`, `reasoner`, `policy_hook`, `lens`), optional `IngestProviders`, `AdoptionRoute` and `HostServices`, custom server identity, a skill addendum, and `CustomTool` handlers. Capability advertisement follows `advertise-only-what-is-installed`: the default binary injects no providers and never advertises `absorb` or `deliberate` in `--help`, `--skill`, or MCP `tools/list`. Injecting a `Reasoner` unlocks `absorb`/`mind_absorb`; injecting a `Reasoner` in a build with the opt-in `deliberation` Cargo feature (`default = []`) also unlocks `deliberate`/`mind_deliberate` and appends only the matching capability sections to `--skill`. Without an installed `Reasoner`, `absorb` fails with `CAPABILITY_UNAVAILABLE` and `deliberate` returns `CAPABILITY_UNAVAILABLE` when compiled in (and is an unrecognized subcommand without the feature). Every `mindcore-cli` build stays network-free — no HTTP client and no Tokio, even with `deliberation` enabled. Reasoner-backed settlements publish through `--journal-dir` / `MINDCORE_JOURNAL_DIR`. An injected `Embedder` hybrid-ranks `recall-context` memory, embeds `frame` retrieval text into the query vector channel, and switches `search` to hybrid ranking (lexical without it).

The CLI and MCP server also expose retired/history reads (`knowledge retired` / `knowledge history`, `mind_knowledge_retired` / `mind_knowledge_history`), administrative record mutations (`memory update` / `memory delete` and `mind_memory_update` / `mind_memory_delete`, which run pure-SQLite under `shared_sqlite` when `--journal-dir` is omitted), typed capture provenance (`--source-kind document_span|conversation_ref|manual_note`), and administrative source-document writes (`source write` / `mind_source_write`).

```sh
cargo build --locked --release -p mindcore-cli
mindcore --skill
mindcore status --json
mindcore mcp
```

Read [Use the CLI and stdio MCP server](docs/cli-mcp.md) and the [Mindcore CLI specification](.agents/specs/applications/mindcore-cli.md) for flags, exit codes, subcommands, library composition, and MCP configuration. The embedded source is [`crates/mindcore-cli/SKILL.md`](crates/mindcore-cli/SKILL.md), and the lightweight repository skill entry point is [`.agents/skills/mindcore/SKILL.md`](.agents/skills/mindcore/SKILL.md).

## Storage and guarantees

- **Multi-process exclusive writer, unlimited readers, and concurrent SQLite writes (Route B + Route A-lite).** `mindcore-sqlite` opens the SQLite file through `MindStore::open` and `OpenMode::{ReadWrite, ReadOnly, Auto}` over one connection and one append-only embedded migration set, enabling WAL, foreign keys, and a busy timeout. In one process, a unified `OwnerRegistry` covers both `MindStore` and `TenantDb`, and `MindStore::from_tenant` reuses an existing tenant connection. `ReadWrite` conflicts only with another live `ReadWrite` claim: a second independent `ReadWrite` open returns `StoreError::AlreadyOpen` without touching the file, whereas `ReadOnly` shares safely with a live `ReadWrite` owner (and with other readers). Worker-owned teardown releases the OS lock and owner claim only after the SQLite connection closes. Across processes, Route B keeps one exclusive `ReadWrite` writer guarded by a non-blocking companion OS lock at `<store-dir>/.<db-file-name>.writer.lock` (never calling `flock` on the `.sqlite3` file), alongside unlimited `ReadOnly` readers opened with `PRAGMA query_only = ON` and `ReadOnlyStore::open_read_only` for bare-Git knowledge with zero Git writes. A `ReadOnly` open takes no writer lock, sets `create_if_missing(false)`, creates no database file, runs zero migrations, and never changes journal mode; however, to cooperate with live WAL readers on macOS it deliberately avoids `SQLITE_OPEN_READONLY`, so on a live WAL database the rebuildable `-shm` coordination sidecar may be created or updated while the main database file is not written by the reader. Route A-lite extends `OpenMode::Auto` (Native Shell `mode: "auto"`) to try `ReadWrite` first and fall back to `AccessMode::SharedSqlite` on either an in-process conflicting `ReadWrite` owner (`StoreError::AlreadyOpen`) or a cross-process writer holding the companion writer lock (`StoreError::WriterLocked`). Single-transaction pure SQLite writes (`capture`, `ensure_subject`, `fence_subject`, `issue_grant`, and `revoke_grant`) and journal-less `review`, `review_with_receipt`, and `dismiss_candidate` (through `Mind::ensure_review_writable()`, gated by live `review` grants) serialize safely across processes via `BEGIN IMMEDIATE`, WAL, and `busy_timeout`. Publisher-attached two-phase `journal_dir` projection `review`, `knowledge_supersede`, `knowledge_revoke`, non-SQLite, bare-Git, and multi-step writes remain `ReadWrite`-exclusive and fail fast with retryable `READ_ONLY_SECONDARY`. Secondary handles (`ReadOnly` or `SharedSqlite`) can promote in place with `try_promote_writer()` and `tryPromoteWriter()` once the writer exits. `.mindcore-open.lock` still serializes initialization and migration. Symbolic links and hard-linked files (`nlink() > 1`) are refused instead of followed or opened under two names. Read [Storage compatibility](docs/storage-compatibility.md), the [multiprocess single-writer ADR](.agents/adr/implemented/architecture/2026-12-25-multiprocess-single-writer-readers.md), the [concurrent SQLite Route A-lite ADR](.agents/adr/implemented/architecture/2026-12-25-concurrent-sqlite-route-a-lite.md), and the [pure-SQLite review ADR](.agents/adr/implemented/architecture/2026-12-26-shared-sqlite-pure-review.md).
- **Pure-SQLite `update_record` and `delete_record` without a publisher (Option 2a).** On a `Mind` handle with no journal publisher bound (`journal_dir` omitted), `update_record` and `delete_record` guard with `ensure_sqlite_writable()` and settle fresh mutations atomically inside the same `BEGIN IMMEDIATE` transaction (`PublishMode::PureSqliteFresh`), permitted under both `ReadWrite` and `SharedSqlite` and refused with retryable `READ_ONLY_SECONDARY` under `ReadOnly`. They enforce live `records_write` grants, `expected_revision` compare-and-swap, and idempotency-key receipt replay; `delete_record` keeps tombstone semantics (content emptied, tombstone retained, vector deletion in the same transaction), and there is no second settlement transaction or `OUTCOME_UNCERTAIN` window. With a publisher attached, both keep the publisher-bound `ReadWrite`-exclusive fold. `create_record`, `promote_record`, and multi-step `ingest` still require a publisher and `ReadWrite`. Do not mix publisher-less and `journal_dir`-bound mutations on the same records: pure-SQLite mutations write no `records/<id>.md` projection file. See the [Option 2a record mutation ADR](.agents/adr/implemented/feature/2026-12-27-option2a-record-mutation.md).
- **Idempotent writes with receipts.** The keyed writes (`capture`, `review`, `absorb`, `adopt`, `knowledge_put`, `knowledge_put_carrier`, `knowledge_supersede`, `knowledge_revoke`, and `write_document`) require a caller key of `1..=128` control-free bytes and return their settled receipt. Sending the same key with the same request replays the recorded outcome and receipt (`replayed: true`) instead of repeating the effect. Sending a different request under that key returns `IDEMPOTENCY_CONFLICT`. Receipt resolution happens only under the handle's own principal and Mind, after re-reading the live grant. An uncertain settlement stays `OUTCOME_UNCERTAIN` and resolves under the same key. `ensure_subject` is unkeyed and naturally idempotent. `freeze` and `unfreeze` are SPOKE space-status DTOs that require `idempotency_key` outside the facade's `WriteReceipt` wrapper set.
- **Conditional revisions.** `expected_base_revision` makes every knowledge update a compare-and-swap operation. A refusal leaves the row untouched.
- **Provenance that resolves.** An adopted copy anchors to its source scope, entry, and revision. It resolves through the source's retirement chain, so it names the live target entry rather than a retired entry.
- **Immutable migrations.** A published migration file never changes, and the lock records its sha256. New schema arrives as appended files. A database whose applied set is a prefix of the embedded set reopens and applies the appended files. Mindcore refuses a newer, divergent, unrecognized, or unfinished schema by typed name. It keeps the main database and any pending `-wal` byte-identical, and it never recreates or converts the database. A downgrade is not a recovery.

Read [Storage compatibility](docs/storage-compatibility.md) for what `open` accepts and refuses, and [SemVer and storage compatibility policy](docs/semver.md) for the versioning policy.

## Status and limits

- **Mind-level only.** The facade and `MindcoreSurface` expose Mind-level operations only. Space-level capabilities beneath them form an advanced API that Mindcore does not expose, and operations not yet served per Mind are not composed.
- **No HTTP API.** This repository contains no HTTP listener, route, or request type. The cross-process contract is SPOKE Connect.
- **No data migration.** Mindcore does not move existing stores or providers into its store, and there is no upgrade tool.
- **Multi-process concurrency boundary.** See [Storage compatibility](docs/storage-compatibility.md) for the complete `ReadWrite`, `SharedSqlite`, and `ReadOnly` operation matrix and promotion rules.
- **Bounded list, paged reads.** `knowledge_list` keeps its 512-live-row bound and returns `COLLECTION_OVER_CAPACITY` above it. `knowledge_list_page` and `recall_context`'s Knowledge slot read the same admitted set in `1..=512`-row keyset pages under an opaque cursor (with `recall_context` omitting the carrier from packed entries, as above), so callers can page or pack larger collections without truncation. Memory reads keep the adapter's page bound. `recall.maxItems` and a record list's `limit` are `1..=100`. A malformed, foreign, or moved cursor returns `CURSOR_INVALID`. The pack pins one snapshot digest and revalidates it on release. If a row or covering grant changes during provider work, Mindcore returns `REVISION_CONFLICT` instead of a partial pack.
- **Typed Native Shell module, persistence-only by default.** `crates/mindcore-nshm` registers one `"mindcore"` module with no transport and no `deliberation` feature by default. Its `deliberation` feature forwards `mindcore-runtime/deliberation` and exports `handle.deliberate`. Provider injection is Rust-only and never exported to TypeScript: `MindcoreClient::set_embedder` installs an `Embedder` (or clears it with `None`) for handles opened afterwards — already-open handles keep their original provider snapshot — enabling hybrid Memory ranking and vector-aware frame retrieval on those handles. When `journalDir` is omitted, `updateRecord` and `deleteRecord` also run in pure-SQLite mode under `read_write` and `shared_sqlite` (with `journalDir` set they are `read_write`-only). Read [The Native Shell form](docs/quickstart.md#the-native-shell-form) for the full client and handle API, receipt rules, and consumer fixture.

## Contributing and changelog

Contributor conventions and local checks are in [CONTRIBUTING.md](CONTRIBUTING.md). Release history is in [CHANGELOG.md](CHANGELOG.md). Agents working in this repository rather than embedding the library should read [For agents](docs/for-agents.md). Publishing steps are in [Release to crates.io](docs/releasing.md).
