<h1 align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/hero-en-dark.svg" />
    <source media="(prefers-color-scheme: light)" srcset="docs/assets/hero-en-light.svg" />
    <img src="docs/assets/hero-en-light.svg" alt="mindcore: Embedded Living Mind for AI Agents" width="1280" />
  </picture>
</h1>

[![CI](https://github.com/42ch-dev/mindcore/actions/workflows/ci.yml/badge.svg)](https://github.com/42ch-dev/mindcore/actions/workflows/ci.yml)
[![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)
[![Rust: stable](https://img.shields.io/badge/rust-stable-orange.svg)](https://www.rust-lang.org/)
[![crates.io](https://img.shields.io/crates/v/mindcore-runtime.svg)](https://crates.io/crates/mindcore-runtime)

**Embedded Living Mind for AI Agents.** Mindcore keeps a Mind's memory, knowledge, and cognition in separate records inside one embedded store and checks external writes with deterministic Write Lint rules. Hosts reach those records through plain calls, with provenance on every revision and optional semantic embeddings in an outer crate.

The core is Rust and makes no network calls of its own. AI model calls belong to the host.

**English** | [简体中文](README.zh-CN.md)

## What a Mind is

A Mind is one memory space, and its id is the space id. `mindcore-runtime` provides the `Mind` handle and the `minds::{create, list, get}` entry points. Every operation re-reads live grants and caches no authority.

`mindcore-base` defines the record types with no I/O, and `mindcore-sqlite` is the only implementation that persists them.

| Record | Stored as | Question it answers |
| --- | --- | --- |
| Memory | candidate reviewed into a retained record | What did the agent hear or observe? |
| Knowledge | scoped `KnowledgeEntry` with revisions | What did the agent adopt for itself, and from where? |
| Cognition | append-only carrier records derived into `MindState` | What does the agent currently judge true, and on what basis? |

<p align="center">
  <img src="docs/assets/mind-concept.png" alt="Without Mindcore one mutable heap. With Mindcore, explicit writes with provenance keep Memory, Knowledge, and Cognition separate and feed a budgeted MindFrame." width="760" />
</p>

Reads never turn a memory into a belief. A shared source change never rewrites an adopted entry silently. Only an explicit carrier update changes the current judgment.

## Quickstart

```sh
# Rust host library
cargo add mindcore-runtime

# Standalone CLI and stdio MCP server
cargo install mindcore-cli

# Native Shell / TypeScript module
nsh add mindcore-nshm

# Optional semantic embeddings
cargo add mindcore-embed
nsh add mindcore-embed-nshm

# Optional HTTP System One Judge adapter
cargo add mindcore-judge

# Optional CLI build with HTTP embeddings and the reindex command
# cargo install mindcore-cli --features embed
```

All Mindcore crates in one build come from one source. Use matching crates.io releases for stable builds, or one Git revision for the whole family when building unreleased changes. Do not mix registry and Git crates, because a host can then load two copies of the same types.

The default `mindcore` binary links no HTTP client and accepts no credentials. Connection settings come from `--authority-root`, `--tenant`, `--principal-id`, and `--mind-id`, or the matching `MINDCORE_*` environment variables. Run `mindcore --skill` to print the embedded CLI and MCP specification.

Start with [Quick start with one Mind in process](docs/quickstart.md), then read [Concepts](docs/concepts.md) for the record model and provenance and [Use the CLI and stdio MCP server](docs/cli-mcp.md) for commands and tools.

## Four ways to reach one Mind

All four forms reach one kernel and apply the same live-grant admission rule. Before reading any target, Mindcore admits the `(principal, Mind)` pair against live grants. The cross-process contract is SPOKE Connect. There is no HTTP API.

| Form | Carried by | Use it for |
| --- | --- | --- |
| In-process Rust | `mindcore-runtime` (`Mind` handle and `minds::{create, list, get}`) | Rust hosts that link the library |
| SPOKE peer | `mindcore-daemon` over a Unix socket, or a host that assembles `MindcoreServe` | Any SPOKE Connect peer |
| In-process TSX | `mindcore-nshm` (the typed `"mindcore"` module and `MindHandle`) | Native Shell or TypeScript hosts that link the nshm |
| CLI and stdio MCP | `mindcore-cli` (the `mindcore` binary) | Coding agents, shells, and MCP clients on macOS, Linux, and Windows |

The Native Shell module calls the facade in process, and TSX imports only `"mindcore"`. A TypeScript host that connects to a daemon uses the SPOKE peer form. Every form reads and writes the same SQLite store through `mindcore-sqlite`. See [Serve a peer](docs/serving.md) and [CLI and stdio MCP](docs/cli-mcp.md).

Optional semantic embeddings live in the outer [mindcore-embed](crates/mindcore-embed/README.md) crate, with Native Shell support in [mindcore-embed-nshm](crates/mindcore-embed-nshm/README.md). Optional HTTP System One decision-model support lives in the outer [mindcore-judge](crates/mindcore-judge/README.md) crate. Core crates never depend on them and stay zero-network. Embeddings from different providers, models, model versions, or dimensions never share stored vector rows, because every row belongs to one `EmbeddingIdentity`.

## Highlights

### Semantic retrieval and vectors

- **Identity-partitioned storage.** Optional embeddings write to three SQLite partitions: `memory_embedding_vectors` for memory records, `vectors` for document sections, and `knowledge_vectors` for knowledge entries. Each row is keyed by `identity_hash`, the SHA-256 digest of canonical JSON over provider, model, model version, and dimension. A row is used only under that exact identity and current freshness of its record revision, entry revision, or section fingerprint. Post-write auto-fill on memory, knowledge, and document writes is best-effort and never rolls back a committed write. Different identities coexist until one is retired.
- **Query-ranked retrieval and honest readiness.** `Mind::search` ranks admitted document sections by reciprocal-rank fusion of lexical and vector channels when a bound embedder with a serving identity supplies a query vector and matching rows exist. It falls back to lexical ranking when no embedder is bound, when the embedder has no serving identity, or when the embedder answers `EmbeddingsUnavailable`. `Mind::search_with_vector` ranks with the caller-supplied `VectorQuery` identity without calling a host embedder, and falls back to lexical ranking when no matching vector rows exist. In `MindFrame`, `fact_knowledge` is query-ranked with BM25 plus vector reciprocal-rank fusion, BM25 alone without a query vector, or `entry_id` order for an empty query. `fact_knowledge` is packed after `m2` and cognition from the remaining budget, and over-budget items are named in `completeness_flags.truncated`. `completeness_flags.retrieval_readiness.vector` reports `served` only when a matching vector row actually ranked, and `unavailable` when a query vector matches no rows.
- **Backfill and retirement.** `Mind::reindex_vectors` backfills vectors for live document sections, knowledge entries, and memory records, including after batch document imports that do not auto-fill. It embeds in batches of 32 outside any transaction, then writes fresh rows in one transaction. Stale revisions are skipped and other identities are left untouched. Without a serving embedder it runs no SQL or provider work and returns an all-zero report. `MindcoreSurface::retire_embedding_identity` deletes one identity's rows across all three partitions in one transaction. In Native Shell, `MindHandle.reindexVectors()` runs the same backfill and `search(query, limit, vector?)` accepts an explicit vector.

Read [Search in Concepts](docs/concepts.md#search) and the [embedding vector store specification](.agents/specs/data/embedding-vector-store.md) for details.

### Write Lint

- **Deterministic rules.** Write Lint runs pure rules in `mindcore_base::write_lint` with no LLM, network, or file I/O. Rules check secret leaks, blank or placeholder content, text over 65,536 bytes, illegal control characters, invalid provenance, empty-shell knowledge, unauthorized fields, and missing or unreadable cited evidence. Documents have no text length ceiling.
- **Write refusals.** Capture, absorb, memory record create and update, `knowledge_put`, `review` of new override or fragment content, document writes and imports, and `cognition_append` run Write Lint. Violations refuse the write with `InvalidInput` and `WRITE_LINT_FAILED`. Standard refusals set `retry_class` to `terminal` and list each item's `rule`, `field`, `message`, and `hint` in `details.violations`. Secrets are never echoed in errors.
- **Read-only prechecks.** `Mind::lint_write` returns a `WriteLintReport` and never writes. CLI `lint-write`, `--dry-run` on `capture`, `knowledge put`, `cognition append`, `memory update`, and `source write`, and MCP `mind_lint_write` run the same checks without writing. On violations, CLI prechecks exit with code `2` and MCP prechecks return `isError: true`, both carrying `WRITE_LINT_FAILED`. A `--dry-run` of an admin write still requires `--allow-admin-writes`. `capture --dry-run` does not.
- **Idempotent cognition append.** `Mind::cognition_append` appends one validated record in a single transaction behind `expected_carrier_revision` and an `idempotency_key`, and checks that cited evidence exists and is readable. A replayed idempotency key returns its prior receipt before lint or validation runs. It does not auto-fill vectors.

### CLI and stdio MCP tool tiers

- **Default least-privilege tools.** The default binary exposes read, recall, frame, source, and capture subcommands plus the default MCP tools, including `mind_capture`, the read-only precheck `mind_lint_write`, and `escalations list` (`mind_escalations_list`, admitted under a live `recall` grant). Every call checks live SQLite grants for the caller's principal.
- **Opt-in admin writes.** Administrative subcommands — including `escalations dismiss --escalation-id <ID>`, `retention stats`, and `retention compact [--now <RFC3339>]` — and the admin MCP tools, including `mind_review`, `mind_knowledge_put`, `mind_cognition_append`, `mind_escalation_dismiss`, `mind_retention_stats`, and `mind_retention_compact`, require `--allow-admin-writes` on the command line. The flag is never read from an environment variable. Without it, admin MCP tools are absent from `tools/list` and fail with `ADMIN_WRITES_DISABLED` when called. With `--json`, failures print one JSON object `{code, message, details}` on stderr and leave stdout empty.
- **Capability-gated provider tools.** The default binary never advertises `mind_absorb`, `mind_absorb_pending`, `mind_consolidate`, `mind_deliberate`, or `mind_reindex_vectors`. A binary composed with `MindcoreCliBuilder` exposes `mind_absorb`, `mind_absorb_pending`, and `mind_consolidate` when a `Reasoner` or System One `Judge` is installed (`.judge(...)` unlocks non-generative judgment legs and holds generative or uncertain legs when no `Reasoner` is present), and `mind_deliberate` only when a `Reasoner` and the `deliberation` Cargo feature are present. `absorb-pending`/`mind_absorb_pending` accepts `--cursor`/`cursor` and `--skip-escalated`/`skip_escalated` and answers `next_cursor` when more pending candidates remain. `mind_consolidate` explicitly consolidates stable Memory records into Knowledge and Cognition for one subject (`subject`, optional `context`, `max_records` in `1..=256`, `target` `knowledge`/`cognition`/`both`, optional `cursor`, mandatory `idempotency_key`) and returns the `ConsolidateReport` shape including `next_cursor`; the matching CLI subcommand `consolidate` accepts `--cursor <CURSOR>`. `deliberate`/`mind_deliberate` accepts `--idempotency-key <KEY>`/`idempotency_key`, which replays the recorded outcome with zero additional provider work and refuses `IDEMPOTENCY_CONFLICT` when the request changes under the same key. `mind_reindex_vectors` is admin-only and appears only in builds with the `embed` feature when an embedder is configured. Unconfigured provider tools are absent from `tools/list` and unknown on call. When a `Reasoner` is installed, the served manifest advertises `tools.mindcore.absorb_pending` and `tools.mindcore.consolidate`; the default no-Reasoner surface omits both. A composed binary keeps the runtime's autonomous `BoundedAutoPolicy` settlement by default; `.human_review_policy()` holds settlements for review, and `.prompt_extension(...)` appends a Layer 3 prompt module. Without `--journal-dir`, `absorb` settles fresh candidate work purely in SQLite and `absorb-pending` settles per candidate — each candidate's decision settles in its own write-boundary transaction, not one transaction across the sweep; with `--journal-dir` both keep the two-phase journal publisher path. `mind_consolidate`/`consolidate` settle per item through the public write boundaries (`knowledge_put`, `knowledge_supersede`, and `cognition_append`) and record a top-level receipt, and under publisher-less `shared_sqlite` admit only the `cognition` target (`knowledge`/`both` require `read_write`).
- **Opt-in `embed` feature and embedded `--skill`.** The `mindcore-cli` `embed` Cargo feature is off by default, so default builds link no HTTP client. Building with `--features embed` adds the `reindex` command and the non-credential flags `--embed-endpoint` and `--embed-model`, or `MINDCORE_EMBED_ENDPOINT` and `MINDCORE_EMBED_MODEL`. It accepts no API key. Setting only one of the pair returns `INVALID_INPUT`. `mindcore --skill` prints the embedded `SKILL.md` and appends sections for an installed `Reasoner`, deliberation support, and a configured embedder from configuration alone, with no network I/O.

Read [Use the CLI and stdio MCP server](docs/cli-mcp.md) and the [Mindcore CLI specification](.agents/specs/applications/mindcore-cli.md) for flags, exit codes, and composition examples.

### Native Shell Reasoner bridge

- **Pull-based method pairs on `MindHandle`.** JavaScript and TypeScript hosts can answer `Reasoner` prompts in the host language without Rust provider injection. The default `mindcore-nshm` build includes `absorbStep`/`absorbAnswer`, `absorbPending`/`absorbPendingStep`/`absorbPendingAnswer`, `consolidate`/`consolidateStep`/`consolidateAnswer`, and `listEscalations`/`dismissEscalation`. `CognitiveTaskKind::Consolidate` uses the wire name `"consolidate"` and is accepted by `promptExtensions` `taskKinds` beside every other task kind. Enabling the `deliberation` Cargo feature adds `deliberate`, `deliberateStep`, and `deliberateAnswer` with their DTOs. `MindcoreClient::set_providers` is a Rust-only seam available on default builds too and never enters the TypeScript declarations; `fixtures/native-shell-consumer/nsh.json` stays on default features.
- **Settlement policy and prompt extensions.** `OpenClientOptions.settlementPolicy` defaults to `"bounded_auto"` and accepts `"human_review"` to hold candidates `Pending`; `promptExtensions` attaches Layer 3 `PromptExtensionInput` modules (`{ id, title, content, taskKinds? }`) to every handle the client opens. `absorbPendingStep` finishes with `{ items, hasMore, nextCursor? }`, where each item carries `candidateId`, `outcome`, and optional `escalation: { candidateId, rationale, citedRecordIds }`; `absorbPending` accepts optional `cursor` and `skipEscalated` and `consolidate` accepts optional `cursor` and answers `nextCursor` when `hasMore` is set. With `deliberation`, `deliberate` accepts optional `idempotencyKey` to replay a recorded outcome with zero additional provider calls. `listEscalations()` lists the Mind's durable escalation markers and `dismissEscalation(escalationId)` dismisses one.
- **Pull-based step and answer loop.** A `step` call resolves with `kind` set to `"needs"` and a `request` carrying `callId`, `taskKind`, `systemPrompt`, `userPayload`, and `outputSchema`, or with `kind` set to `"finished"`. The `taskKind` is `"absorb"` for both absorb workflows, `"consolidate"` for consolidation, and `"deliberate"` for deliberation. For a `"needs"` step, the host produces a verdict and calls `absorbAnswer`, `absorbPendingAnswer`, `consolidateAnswer`, or `deliberateAnswer` with that `callId`. A `"finished"` step carries `result` on success, or `error` on workflow failure, refusal, or cancellation. Those terminal errors resolve as values and do not reject the Promise.
- **Run limits and cancellation.** One bridged run can be active per handle, and `step` requires an exclusive `read_write` writer. Starting another run while one is active fails with `INVALID_INPUT` and `details.reason` `REASONER_RUN_IN_PROGRESS`. An answer with no pending call or a mismatched `callId` fails with `NO_PENDING_REASONER_CALL` or `REASONER_CALL_MISMATCH` without disturbing the active run; an `*Answer` call whose active run has another workflow kind fails with `details.reason` `REASONER_RUN_MISMATCH` without settling or dropping the pending call, which stays answerable by its matching method. Closing or dropping the handle cancels a pending run with `REASONER_CANCELLED`.

Read [the pull-based Reasoner bridge specification](.agents/specs/architecture/native-shell-module.md#the-pull-based-reasoner-bridge) for DTO shapes and error reasons.

## Storage and guarantees

- One `ReadWrite` owner per database, unlimited `ReadOnly` readers, and concurrent SQLite writes under `SharedSqlite`.
- Keyed writes are idempotent and return receipts. Knowledge updates use `expected_base_revision` compare-and-swap.
- Provenance anchors resolve through retirement chains, and an adopted copy names its live source entry and revision.
- Migrations are append-only and immutable. `open` refuses newer, divergent, unrecognized, or unfinished schemas without touching the database.
- The knowledge, SPOKE, and deliberation layers ship as additive Cargo features of `mindcore-runtime`. The default build links no transport.
- Embedding and Judge HTTP/TLS transports live only in the outer `mindcore-embed` and `mindcore-judge` adapters, never in a core crate closure.

Read [Storage compatibility](docs/storage-compatibility.md) for the full open matrix and [SemVer and storage compatibility policy](docs/semver.md) for versioning.

Mindcore exposes Mind-level operations only. It has no HTTP listener, moves no data between stores, and ships no upgrade tool.

## For AI Agents

- [llms.txt](llms.txt) routes consumer agents to guides for quickstart, concepts, semantic retrieval, Write Lint, CLI and MCP tools, storage compatibility, and crate READMEs, and routes repository agents to for-agents, specs, and ADRs.
- `mindcore --skill` prints the embedded CLI and MCP specification from the installed binary, with capability sections appended from configuration only and no network I/O.
- [docs/for-agents.md](docs/for-agents.md) covers repository layout, checks, and public API invariants. Normative contracts live in [.agents/specs/](.agents/specs/README.md), and decisions live in [.agents/adr/](.agents/adr/README.md).

## Contributing

Read [CONTRIBUTING.md](CONTRIBUTING.md) for local checks and conventions, [CHANGELOG.md](CHANGELOG.md) for release history, and [Release to crates.io](docs/releasing.md) for publishing steps.
