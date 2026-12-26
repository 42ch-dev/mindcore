# mindcore

[![CI](https://github.com/42ch-dev/mindcore/actions/workflows/ci.yml/badge.svg)](https://github.com/42ch-dev/mindcore/actions/workflows/ci.yml)
[![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)
[![Rust: stable](https://img.shields.io/badge/rust-stable-orange.svg)](https://www.rust-lang.org/)
[![crates.io](https://img.shields.io/crates/v/mindcore-base.svg)](https://crates.io/crates/mindcore-base)
[![Status: alpha](https://img.shields.io/badge/status-alpha-yellow.svg)](#status-and-limits)

**A Mind's memory, knowledge and cognition, kept in one embedded store and reached through plain calls.**

Mindcore is a Rust library for an application that needs a Mind: what an agent *heard*, what it
*adopted* as its own knowledge, and what it currently *judges* to be true stay apart, each in its
own record, and the provenance linking them survives every revision.

**English** | [简体中文](README.zh-CN.md)

## What a Mind is

A Mind is one memory space. Its id is the space's id — `mindcore-sqlite` keeps one registry and a
Mind has no second identity, so the registry row, the space and the cognition carrier cannot
disagree. `mindcore_runtime::minds` is the in-process entry: `create` writes the space, the
cognition carrier, the registry row and the owner's default grant in one transaction and leaves no
row on a refusal; `list` and `get` read the registry back under the caller's live grants.

| Record | Held as | Question it answers |
| --- | --- | --- |
| Memory | candidate → retained record | What did it hear or observe? |
| Knowledge | scoped `KnowledgeEntry` with revisions | What did it adopt for itself, and from where? |
| Cognition | append-only carrier records → `MindState` | What does it currently judge true, and on what basis? |

`mindcore-base` defines those record types and their invariants with no I/O; `mindcore-sqlite` is
the one implementation that persists them. A memory never becomes a personal belief by being read,
an adopted entry never silently changes because the shared source changed, and only an explicit
carrier update changes the current judgment. That separation is the product.

`mindcore_runtime::Mind` is the handle over one Mind: `open` is one registry read, and every
operation re-reads the live state on its own transaction — the handle caches no grant and confers
none. `capture`, `recall` and `review` compose the memory adapter, the lifecycle operations hand
that same adapter one request each, `knowledge_get`, `knowledge_put` and `knowledge_list` compose
the scoped store, and `cognition_read` and `deliberate` reach the current judgment and the
workflows behind it. The record model is in [docs/concepts.md](docs/concepts.md), and the guided
calls are in [docs/quickstart.md](docs/quickstart.md).

## Four ways to reach one

All four reach one kernel, so one authorization rule holds for each: live admission of the
(principal, Mind) pair before any target is read. The cross-process contract is SPOKE Connect, and
an HTTP API is not one of the forms.

| Form | Who it is for | Carried by | Status at this head |
| --- | --- | --- | --- |
| In-process Rust | a Rust host that links the library into its own process | `mindcore-runtime`: `minds::{create, list, get}` and the `Mind` handle | public crate; no supported registry release yet — built in this repository ([`Cargo.toml`](Cargo.toml), [`Cargo.lock`](Cargo.lock)) |
| SPOKE peer | any SPOKE Connect peer | `mindcore-daemon` serves one over a Unix socket; a host that assembles `MindcoreServe` itself serves peers without it | built in this repository, `publish = false` |
| In-process TSX | a Native Shell or TypeScript host whose engine links the nshm — the only in-process TypeScript-host form | `crates/mindcore-nshm`, the single typed `"mindcore"` module (`MindcoreClient`, `MindHandle`, `MindcoreRefusal`) | public crate ([SemVer policy](docs/semver.md)); typed lifecycle (create, list, get, open, and a cell principal's `openMindAs`), typed reads (single and paged Knowledge, cognition, Memory recall and records, and the context pack), keyed writes that answer one receipt with provenance and structured refusals, plus `deliberate` behind the opt-in `deliberation` feature |
| CLI / stdio MCP | coding agents, shells, and MCP clients on macOS, Linux, or Windows | `crates/mindcore-cli` (the `mindcore` binary): zero daemon, zero Unix socket, zero TCP port, zero Node runtime | public crate ([SemVer policy](docs/semver.md)); CLI subcommands, `mindcore mcp` stdio JSON-RPC 2.0 server, and embedded `mindcore --skill` ([docs/cli-mcp.md](docs/cli-mcp.md)) |

The Native Shell nshm calls the facade in-process rather than dialling another process: TSX imports
only `"mindcore"`. A TypeScript host that connects to a daemon is using the SPOKE-peer form, not the
Native Shell form. Every form reads and writes the same SQLite store through `mindcore-sqlite`.

## Crates

One repository, one kernel. The 6 public crates are published to crates.io in dependency order
under the [SemVer policy](docs/semver.md): **3 are user-facing entry-point crates**
(`mindcore-runtime`, `mindcore-nshm`, `mindcore-cli`), and **3 are internal foundation crates**
(`mindcore-base`, `mindcore-spi`, `mindcore-sqlite`) published because crates.io requires
transitive dependencies in the public dependency graph to be published alongside entry crates —
most hosts do not need to depend on them directly. The 3 private crates set `publish = false`, so
`cargo publish` refuses them and they are built from a checkout — this repository's delivery
surfaces and its own test crate, not a supported public API. Version authority is machine-owned:
[`Cargo.toml`](Cargo.toml) declares dependency ranges, [`Cargo.lock`](Cargo.lock) records resolved
versions, [release tags](https://github.com/42ch-dev/mindcore/tags) carry published identities, and
[`tooling/semver/check.mjs`](tooling/semver/check.mjs) checks the policy. This page restates none of
them.

A host takes the whole mindcore family from one source: use the registry only when a supported
release of the family exists, otherwise use one git revision,
`{ git = "https://github.com/42ch-dev/mindcore" }`. Do not select registry and Git separately per
crate, or a host can hold two copies of the same types.

| Crate | Visibility | Role | Stability promise | Source authority |
| --- | --- | --- | --- | --- |
| [`mindcore-runtime`](crates/mindcore-runtime/README.md) | public | entry-point (Rust) | [SemVer policy](docs/semver.md) | declared in [`Cargo.toml`](Cargo.toml), resolved in [`Cargo.lock`](Cargo.lock) |
| [`mindcore-nshm`](crates/mindcore-nshm/README.md) | public | entry-point (Native Shell / TypeScript) | [SemVer policy](docs/semver.md) | declared in [`Cargo.toml`](Cargo.toml), resolved in [`Cargo.lock`](Cargo.lock) |
| [`mindcore-cli`](crates/mindcore-cli/README.md) | public | entry-point (CLI / stdio MCP) | [SemVer policy](docs/semver.md) | declared in [`Cargo.toml`](Cargo.toml), resolved in [`Cargo.lock`](Cargo.lock); the `mindcore` binary |
| [`mindcore-base`](crates/mindcore-base/README.md) | public | internal foundation (transitive dep) | [SemVer policy](docs/semver.md) | declared in [`Cargo.toml`](Cargo.toml), resolved in [`Cargo.lock`](Cargo.lock) |
| [`mindcore-spi`](crates/mindcore-spi/README.md) | public | internal foundation (transitive dep) | [SemVer policy](docs/semver.md) | declared in [`Cargo.toml`](Cargo.toml), resolved in [`Cargo.lock`](Cargo.lock) |
| [`mindcore-sqlite`](crates/mindcore-sqlite/README.md) | public | internal foundation (transitive dep) | [SemVer policy](docs/semver.md); the shipped migration set is immutable | declared in [`Cargo.toml`](Cargo.toml), resolved in [`Cargo.lock`](Cargo.lock) |
| `mindcore-daemon` | private | workspace binary | none outside this workspace | git, `publish = false`; the `mindcore-daemon` binary |
| `mindcore-reference` | private | workspace utility | none outside this workspace | git, `publish = false`; optional host-side rendering and probe |
| `mindcore-consumer-tests` | private | workspace tests | none outside this workspace | git, `publish = false`; the external consumer journeys over `mindcore-runtime` |

Some public crates' names on crates.io are claimed by minimal placeholder packages. A placeholder
reserves a name; it is not a supported implementation, so nothing should depend on it, and the
release workflow publishes a supported release in dependency order. Until one is on the registry,
Git is the recommended source for the whole family — mixing a registry crate from an earlier
generation with a git crate that builds on the newer modules loads two copies of the same types.

### Additive features

The knowledge, SPOKE and deliberation layers ship as Cargo features of `mindcore-runtime`, not as
separate crates. Its default feature set is `default = ["spoke", "deliberation"]`: the `Mind`
facade, the SPOKE protocol adapter and the reasoner-driven settlement leg, with no transport. A
host selects only what it uses with `default-features = false`:

| Selection | What it compiles |
| --- | --- |
| `features = ["knowledge"]` | the document grammar, compiler and bare-Git store only — no SQLite and no SPOKE protocol adapter |
| `features = ["spoke"]` | the above plus the `Mind` facade, the SPOKE protocol adapter and the in-process entry points; transport-free |
| `features = ["deliberation"]` | the reasoner-driven settlement leg (`Mind::deliberate`); implies `spoke` and forwards `mindcore-spi/deliberation` |
| `features = ["serving"]` | the Connect serving surface; implies `deliberation` and `spoke`, enables `mindcore-sqlite/serving`, and adds `spoke-connect` with its remote adapter plus `tokio-completion` |

`tokio-completion` is the host-selected async executor adapter and stays off by default;
`test-gates` is a dev-dependency-only test seam that never reaches a host. `mindcore-sqlite`
likewise has `serving` (which adds `spoke-connect`) and `test-gates`; `mindcore-spi` defaults to
`deliberation` and turns it off with `default-features = false`.

```toml
[dependencies]
mindcore-runtime = { git = "https://github.com/42ch-dev/mindcore", default-features = false, features = ["serving"] }
```

`mindcore-nshm` has no default features: it depends on `mindcore-runtime` with
`default-features = false, features = ["spoke"]`, so its default closure is persistence-only and
links no transport. Its `deliberation` feature forwards `mindcore-runtime/deliberation` and exports
`handle.deliberate`.

## Quickstart

```toml
[dependencies]
# Depend on the single entry-point crate `mindcore-runtime`; it re-exports the types Rust hosts
# need. Keep the whole mindcore family from one source: mixing a registry crate beside a git crate
# of the same family loads a second copy of the same types, and the facade will not accept them.
mindcore-runtime = { git = "https://github.com/42ch-dev/mindcore" }
```

The snippet takes `mindcore-runtime`'s default features and re-exports the storage, boundary, and
SPI types Rust hosts need (consistent with
[`crates/mindcore-consumer-tests/Cargo.toml`](crates/mindcore-consumer-tests/Cargo.toml)); a host
that needs a narrower or serving selection sets `default-features = false` as
[Additive features](#additive-features) describes.

The complete runnable example and its resolved dependency set are owned by the checkout's
[`Cargo.toml`](Cargo.toml) and [`Cargo.lock`](Cargo.lock): the SPOKE crates, the async runtime the
sample drives its futures on and `serde_json` are whatever those files resolve, and
[docs/quickstart.md](docs/quickstart.md) walks the same path. Where a public crate has a supported
registry release, a host that needs only the record model and the store can take it from the
registry. `MindStore::open` uses the single-threaded host services, and the facade never looks up an
async runtime; a host with its own executor supplies `HostServices` through `open_with_services`,
and `crates/mindcore-consumer-tests/tests/host_runtime.rs` drives a default-feature store on a bare
poll loop.

The guided path — create a Mind, capture, review, recall, write the carrier, read the derived
judgment, and deliberate with a host reasoner — is [docs/quickstart.md](docs/quickstart.md). Its
complete, runnable program is `mind_facade`, and the workspace's whole record story — adoption,
doubt, evidence, a shared change, a reopen and the refusals — is asserted by `iteration_01`:

```sh
cargo run --locked -p mindcore-runtime --example mind_facade
cargo run --locked -p mindcore-sqlite --example iteration_01
```

The record model, revision rules and provenance are in [docs/concepts.md](docs/concepts.md).

## Source import and production runs

The same handle admits a batch of source documents and journals a production run over them.
`import_documents` sends each source through the document gate and answers the pinned
`(entry_id, version, commit, digest)` it committed under; `read_document` reads that version's
exact bytes back. An import is **create-only**: `correction_round` changes the request identity, not
the version fence, so replaying a source means resending the original `batch_id`,
`correction_round` and bytes, and changing one means choosing an id nothing has occupied yet.

An import answers one of four states — **committed**, **terminal incomplete**, **in-flight or
uncertain**, or **committed but unreadable** — and only the last one needs a repair: replaying the
exact original identity and bytes. That repair is best-effort; the replay answers the unchanged
committed receipt whether or not the missing row write succeeds, so confirm the pinned versions read
back before continuing. `start_ingest` seeds a run from one wholly committed receipt and its
complete ordered outcome list, the built-in `mindcore-source-memory-v1` methodology extracts and
reviews every chunk outside any storage transaction, and `resume_ingest` continues the same run
after a reopen without duplicating a Memory. A terminal-partial import cannot seed a run.

Each state, the run journal, the persisted report and the consumer journeys are in
[docs/quickstart.md](docs/quickstart.md).

## Serving a peer

`mindcore-daemon` is the reference host for the SPOKE-peer form: one process, one store file, one
Unix socket, configured by a TOML file whose every table denies unknown keys. It takes a
single-instance lock before it opens the store, so one database file is served by one process, and
on `SIGTERM` or `SIGINT` it drains instead of dropping a live responder; a second instance on the
same store exits with code 2.

```sh
cargo run --locked -p mindcore-daemon -- --config daemon.toml
```

What it serves is `mindcore-runtime`'s. `MindcoreServe` composes the workflow engine, the routed
knowledge face, the host's memory service and the optional history and adoption faces into a
`MindcoreSurface`, and the advertised
`capabilities` and `tools` are derived from what is actually served, never from a host-supplied
string. Connect is opt-in: `mindcore-runtime`'s `serving` feature implies `deliberation` and
`spoke`, enables `mindcore-sqlite/serving`, and adds `spoke-connect` with its remote adapter plus
`tokio-completion`; the default build links no transport, and an embedding host that
supplies transport, identity, admission and the journal publisher assembles the same surface itself
and needs no daemon.

The host's obligations, the `ServeFaces` fields and the served-operation list are in
[docs/serving.md](docs/serving.md).

## CLI, stdio MCP, and agent skill

`mindcore-cli` builds the standalone `mindcore` binary for macOS, Linux, and Windows — no sidecar
daemon, no Unix socket, no TCP port, and no Node runtime. Connection settings come from flags or
`MINDCORE_*` environment variables with zero credentials; `mindcore mcp` serves least-privilege
tools plus provenance-backed `mind_capture` by default (with admin writes gated behind
`--allow-admin-writes` and live SQLite grants), and `mindcore --skill` prints the embedded
specification verbatim.

```sh
cargo build --locked --release -p mindcore-cli
mindcore --skill
mindcore status --json
mindcore mcp
```

Full flags, exit codes, subcommands, and MCP configuration are in [docs/cli-mcp.md](docs/cli-mcp.md),
the embedded source is [`crates/mindcore-cli/SKILL.md`](crates/mindcore-cli/SKILL.md), and the thin
repository skill entry point is [`.agents/skills/mindcore/SKILL.md`](.agents/skills/mindcore/SKILL.md).

## Storage and guarantees

- **Multi-process single writer, unlimited readers.** `mindcore-sqlite` opens the SQLite file
  through `MindStore::open` (and `OpenMode::{ReadWrite, ReadOnly, Auto}`) over one connection and
  one append-only embedded migration set, with WAL, foreign keys and a busy timeout — requiring zero
  new SQLite migrations. In one process, a unified `OwnerRegistry` covers both `MindStore` and
  `TenantDb` (`MindStore::from_tenant` reuses an existing tenant connection): a second conflicting
  open answers `StoreError::AlreadyOpen` without touching the file, and worker-owned teardown
  releases the OS lock and owner claim only after the SQLite connection closes. Across processes,
  writers hold a non-blocking companion OS lock at `<store-dir>/.<db-file-name>.writer.lock` (never
  `flock` on the `.sqlite3` file itself), while readers open with `PRAGMA query_only = ON` and
  `ReadOnlyStore::open_read_only` for bare-Git knowledge with zero writes. Under `OpenMode::Auto`
  (Native Shell `mode: "auto"`), a secondary process opens read-only when another process holds the
  writer lock and can promote in place via `try_promote_writer()` / `tryPromoteWriter()` once the
  writer exits. `.mindcore-open.lock` still serializes initialization and migration. Symbolic links
  and hard-linked files (`nlink() > 1`) are refused rather than followed or opened under two names.
  See [storage compatibility](docs/storage-compatibility.md) and the
  [multiprocess single-writer ADR](.agents/adr/implemented/architecture/2026-12-25-multiprocess-single-writer-readers.md).
- **Idempotent writes with receipts.** The keyed writes — `capture`, `review`, `absorb`, `adopt`,
  `knowledge_put`, `knowledge_put_carrier` and `write_document` — require a caller key of `1..=128`
  control-free bytes and answer the receipt they settled: the same key carrying the same request
  re-answers the recorded outcome and receipt (`replayed: true`) instead of repeating the effect,
  another request under that key answers `IDEMPOTENCY_CONFLICT`, and a receipt is resolved only under
  the handle's own principal and Mind, after the live grant is re-read. An uncertain settlement stays
  `OUTCOME_UNCERTAIN` and is resolved under the same key. `ensure_subject`, `freeze` and `unfreeze`
  are outside that keyed set: they are naturally idempotent or unkeyed state transitions and answer
  no receipt.
- **Conditional revisions.** `expected_base_revision` makes every knowledge update a
  compare-and-swap, and a refusal leaves the row untouched.
- **Provenance that resolves.** An adopted copy anchors to its source scope, entry and revision and
  resolves through the source's retirement chain, so it names the live terminal rather than a
  retired hop.
- **Immutable migrations.** A published migration file never changes — the lock records its sha256
  — and new schema arrives as appended files. A database whose applied set is a prefix of the
  embedded set reopens and takes the appended files; a newer, divergent, unrecognized or unfinished
  schema is refused by typed name, keeping the main database and any pending `-wal` byte-identical,
  and is never recreated or converted. A downgrade is not a recovery.

What `open` accepts and refuses is [storage compatibility](docs/storage-compatibility.md); the
version policy behind it is [SemVer](docs/semver.md).

## Status and limits

- **Mind-level only.** The facade and the served surface expose Mind-level operations. The
  space-level capabilities beneath them are an advanced surface that is not exposed, and the
  operations not yet served per Mind are not composed.
- **No HTTP surface.** This repository contains no HTTP listener, route or request type; the
  cross-process contract is SPOKE Connect.
- **No data movement.** Moving an existing store or provider into Mindcore is not implemented, and
  there is no upgrade tool.
- **Single writer, unlimited readers across processes.** Only one process writes a database file at
  a time, guarded by the companion writer lock `.<db-file-name>.writer.lock`. Additional processes
  can open read-only directly or via `OpenMode::Auto` (`mode: "auto"`), browse live WAL state and
  bare-Git knowledge with zero writes, and retry promotion with `try_promote_writer()` /
  `tryPromoteWriter()` once the writer exits. Multi-writer across processes is not implemented; see
  the [multiprocess single-writer ADR](.agents/adr/implemented/architecture/2026-12-25-multiprocess-single-writer-readers.md).
- **Bounded list, paged reads.** `knowledge_list` keeps its 512-live-row bound and answers
  `COLLECTION_OVER_CAPACITY` over it; `knowledge_list_page` and `recall_context`'s Knowledge slot
  read the same admitted rows in `1..=512`-row keyset pages under an opaque cursor, so a larger
  collection is walked or packed without truncation. Memory reads keep the adapter's own page
  bound instead: `recall.maxItems` and a record list's `limit` are `1..=100`. A malformed, foreign
  or moved cursor is `CURSOR_INVALID`, and the pack pins one snapshot digest and revalidates it on
  release, so a row or a covering grant that moved during provider work is `REVISION_CONFLICT`
  rather than a partial pack.
- **The Native Shell form is typed and persistence-only by default.** `crates/mindcore-nshm` registers
  one `"mindcore"` nshm: `MindcoreClient` (a host-owned authority root, tenant, authenticated
  principal and optional `mode: "read_write" | "read_only" | "auto"`, exposing `accessMode()` and
  `tryPromoteWriter()`) and the `MindHandle`s it opens, a cell principal's own granted handle through
  `openMindAs` included. The keyed writes — `capture`, `review`, `absorb`, `adopt`, `knowledgePut`,
  `knowledgePutCarrier` and `writeDocument` — require an `idempotencyKey` and answer one receipt with
  its provenance, while `issueGrant` and `revokeGrant` take a key but answer no `WriteReceipt` and
  `ensureSubject` is unkeyed. `writeReceipt` resolves a key only under the handle's own principal and
  Mind, and `listGrants` is exported alongside them. `adopt` copies from the host's own
  `adoptionRoute` (`{ scopeId, sourceCollection }`) bound at open and refuses `NOT_AUTHORIZED` without
  one, so no request ever selects a source. `MindcoreClient.parseRefusal` preserves a
  refusal's `code` and `details`, and the default closure links neither `deliberation` nor the serving
  transport. Building with the `deliberation` Cargo feature and injecting Rust providers through the
  Rust-only `MindcoreClient::set_providers` seam exports `handle.deliberate`. The headless fixture in
  `fixtures/native-shell-consumer/` compiles it against the declarations Native Shell generates and
  drives the complete journey — the keyed writes and their receipts, a cell-grant handle, the
  >512-row page walk and the context pack.

## Contributing / Changelog

Contributor conventions and the local checks are in [CONTRIBUTING.md](CONTRIBUTING.md); release
history is in [CHANGELOG.md](CHANGELOG.md). Working in this repository rather than embedding the
library is [docs/for-agents.md](docs/for-agents.md), and the publishing steps are
[docs/releasing.md](docs/releasing.md).
