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
none. `capture`, `recall` and `review` compose the memory adapter, and the lifecycle operations —
`ensure_subject`, `get_subject`, `fence_subject`, the candidate discovery and `dismiss_candidate`,
the record create/get/list/update/promote/delete set, `issue_grant`, `list_grants`, `revoke_grant`,
`freeze` and `unfreeze` — hand that same adapter one request each. `knowledge_get`,
`knowledge_put` and `knowledge_list` compose the scoped store; `adopt` copies one shared source
through the host-bound route, `write_document` writes one source through the document gate,
`search` ranks only the documents the caller is admitted to, and `knowledge_list_page` walks a
collection past the list's 512-row bound with a keyset cursor; `cognition_read` and `deliberate`
reach the current judgment and the workflows behind it. No method takes a collection, an owner or
a viewpoint, and none chooses a subject for you.

## Three ways to reach one

All three reach one kernel, so one authorization rule holds for each: live admission of the
(principal, Mind) pair before any target is read. The cross-process contract is SPOKE Connect, and
an HTTP API is not one of the forms.

| Form | Who it is for | Carried by | Status at this head |
| --- | --- | --- | --- |
| In-process Rust | a Rust host that links the library into its own process | `mindcore-runtime`: `minds::{create, list, get}` and the `Mind` handle | public crate; `0.0.0` placeholder only, no supported implementation release; built in this repository |
| In-process TypeScript | a Node host that links the addon into its own process | `crates/mindcore-binding` (napi `cdylib`), loaded by the `bindings/node` package (`MindcoreClient`, `MindView`, `MindcoreError`) | built from this repository; the package is `private`, not on npm |
| SPOKE peer | any SPOKE Connect peer | `mindcore-daemon` serves one over a Unix socket; a host that assembles `MindcoreServe` itself serves peers without it | built in this repository, `publish = false` |

The binding calls the facade in-process rather than dialling another process, and a TypeScript host
that connects to a daemon is using the SPOKE-peer form, not the TypeScript one. Every form reads
and writes the same SQLite store through `mindcore-sqlite`.

## Crates

Ten crates, one repository. Six are public: they are the supported API, published to crates.io in
dependency order under the SemVer policy below. Four are private: `publish = false`, so `cargo
publish` refuses them and they are built from a checkout — this repository's delivery surfaces and
its own test crate, not a supported public API. A `crates.io` row takes a plain `"0.1"` requirement; a `git` row means
`{ git = "https://github.com/42ch-dev/mindcore" }` — the family at one revision, so no host holds
two copies of the same types.

| Crate | Visibility | Stability promise | Consumed as |
| --- | --- | --- | --- |
| `mindcore-base` | public | SemVer 2.0; before 1.0 the minor bump is the breaking release ([policy](docs/semver.md)) | crates.io `0.1.0`: `mindcore-base = "0.1"` |
| `mindcore-spi` | public | SemVer 2.0, same pre-1.0 rule | crates.io `0.1.0`: `mindcore-spi = "0.1"` |
| `mindcore-sqlite` | public | SemVer 2.0, same pre-1.0 rule; the shipped migration set is immutable | crates.io `0.1.0`: `mindcore-sqlite = "0.1"` |
| `mindcore-knowledge` | public | SemVer 2.0 from its first supported upload (`0.2.0`) | `0.0.0` placeholder only; git until `0.2.0` |
| `mindcore-spoke` | public | SemVer 2.0 from its first supported upload (`0.2.0`) | `0.0.0` placeholder only; git until `0.2.0` |
| `mindcore-runtime` | public | SemVer 2.0 from its first supported upload (`0.2.0`) | `0.0.0` placeholder only; git until `0.2.0` |
| `mindcore-daemon` | private | none outside this workspace | git, `publish = false`; the `mindcore-daemon` binary |
| `mindcore-binding` | private | none outside this workspace | git, `publish = false`; the addon `bindings/node` loads |
| `mindcore-reference` | private | none outside this workspace | git, `publish = false`; optional host-side rendering and probe |
| `mindcore-consumer-tests` | private | none outside this workspace | git, `publish = false`; the external consumer journeys over `mindcore-runtime` |

`mindcore-knowledge`, `mindcore-spoke` and `mindcore-runtime` have their crates.io names claimed by
minimal `0.0.0` placeholder packages. A placeholder reserves a name; it is not a supported
implementation, so nothing should depend on it. The first supported cohort is `0.2.0`, which the
release workflow publishes in dependency order. Until `0.2.0` is on the registry, Git is the
recommended source for the whole family — mixing a registry `mindcore-spi` (whose `0.1.0` predates
the knowledge module) with a git `mindcore-knowledge` loads two copies of the same types.

## Quickstart

```toml
[dependencies]
# The facade has no supported implementation release yet (`0.0.0` placeholder only), so the whole
# mindcore family comes from this repository at one revision: a registry `mindcore-base` beside a
# git `mindcore-runtime` would be a second copy of the same crate, and the facade would not accept
# its types.
mindcore-base = { git = "https://github.com/42ch-dev/mindcore" }
mindcore-sqlite = { git = "https://github.com/42ch-dev/mindcore" }
mindcore-runtime = { git = "https://github.com/42ch-dev/mindcore" }
spoke-operations = "0.20.0"
spoke-schemas = "0.20.0"
# This sample drives its futures on Tokio; the library itself requires no runtime.
tokio = { version = "1", features = ["rt-multi-thread", "macros"] }
serde_json = "1"
```

`mindcore-base`, `mindcore-spi` and `mindcore-sqlite` are on crates.io at `0.1.0`; this workspace
declares `0.2.0`, which is not released yet, so a `"0.1"` requirement matches the published version,
and a host that needs only the record model and the store takes them from the registry.
`mindcore-knowledge`, `mindcore-spoke` and `mindcore-runtime` are public, but their names are
claimed only by `0.0.0` placeholder packages — name reservations, not supported implementations —
and the first supported cohort is `0.2.0`. Until then Git is the recommended source, so this example
takes the whole family from this repository at one revision — a registry `mindcore-base` beside a
git `mindcore-runtime` would be two copies of the same types.

```rust
use mindcore_base::boundary::CallerId;
use mindcore_runtime::minds::{self, CreateMind};
use mindcore_runtime::{Capture, MemorySubjectsEnsureRequest, Mind};
use mindcore_sqlite::MindStore;
use serde_json::json;
use spoke_operations::SpokeResult;

/// The facade answers a refusal instead of panicking; a host maps it and keeps the code.
fn ok<T>(result: SpokeResult<T>) -> Result<T, Box<dyn std::error::Error>> {
    match result {
        SpokeResult::Ok(value) => Ok(value),
        SpokeResult::Reject(reject) => Err(format!("{}: {}", reject.code, reject.message).into()),
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let store = MindStore::open(std::path::Path::new("mind.db")).await?;
    let caller = CallerId::new("caller_wren");

    let row = ok(minds::create(&store, &CreateMind {
        mind_id: None,
        display_name: Some("Wren".to_string()),
        owner: caller.clone(),
    }).await)?;
    let mind = ok(Mind::open(&store, &caller, &row.id).await)?;

    // The subject a memory write needs is the caller's to name: `ensure_subject` registers it
    // (and answers `created: false` once it exists). `capture` answers NOT_FOUND for a subject
    // nobody registered.
    let subject: MemorySubjectsEnsureRequest = serde_json::from_value(json!({
        "space_id": row.id.as_str(),
        "subject_id": "wren",
    }))?;
    ok(mind.ensure_subject(&subject).await)?;

    // A capture declares its source anchor: the production boundary refuses one without it.
    let text = "the north gate was closed at dusk";
    let content = json!({ "text": text });
    let extensions = json!({
        "mindcore": { "source_id": "docs/north-gate", "quote_span": { "start": 0, "end": text.len() } },
    });
    ok(mind.capture(&Capture {
        subject: "wren",
        context: None,
        content: &content,
        occurred_at: None,
        kind_hint: None,
        idempotency_key: "capture-north-gate",
        extensions: Some(&extensions),
    }).await)?;

    Ok(())
}
```

`MindStore::open` defaults to the single-threaded host services, and the facade never looks a
runtime up: `tokio` above is only this sample's host-selected driver, used here because
`#[tokio::main]` conveniently polls the futures. A host with its own executor supplies `HostServices`
through `open_with_services`; a bare synchronous host can drive the same futures itself, which
`crates/mindcore-consumer-tests/tests/host_runtime.rs` proves — it opens, writes, reads, closes and
reopens a default-feature store on a bare poll loop, and runs a workflow deadline with no runtime at
all:

```sh
cargo test --locked -p mindcore-consumer-tests --test host_runtime
```

The facade path — create a Mind, capture, review, recall, write the carrier and read the derived
judgment, and deliberate with a host reasoner — is [docs/quickstart.md](docs/quickstart.md). The
whole record story — adoption, doubt, evidence, a shared change, a reopen and the refusals — is
asserted by the workspace example:

```sh
cargo run --locked -p mindcore-sqlite --example iteration_01
```

The record model, revision rules and provenance are in [docs/concepts.md](docs/concepts.md).

## Source import and production runs

The same handle admits a corpus of source documents and journals a production run over them.

`import_documents` sends each source through the existing document gate: the batch is validated
and declared before the gate's one decision point, so an invalid batch publishes no document, and
a replay of the same identity and bytes resolves from the same receipt. Each admitted document
answers the pinned `(entry_id, version, commit, digest)` it committed under, and `read_document`
returns that version's exact UTF-8 bytes — the stored form is a canonical source envelope, so
plain text, CRLF, fence text and non-ASCII come back unchanged.

An import is **create-only**. `correction_round` changes the request identity, not the version
fence: the facade always writes with `base: None`, so a new batch or round cannot replace an
occupied `entry_id` — the store refuses the create and leaves the existing version in place. To
replay a source, resend the *original* `batch_id`, `correction_round` and bytes; to change one,
choose an id nothing has occupied yet.

The four states below are the possible answers to an import call, and they need different host
action:

- **Committed** — every source is readable at its pinned version. Nothing to do.
- **Terminal incomplete** — the gate settled a receipt naming at least one unpublished target. The
  published documents stay published, the unpublished ones do not exist, and the receipt stays
  incomplete for every later read. Same-identity replay republishes nothing.
- **In-flight or uncertain** — a live attempt can still publish the request, or a decided batch has
  not settled. Retry later; do not resend under a new identity.
- **Committed but unreadable** — the gate's receipt and the Git head exist but its disclosure row
  did not land, so the receipt says committed while `read_document` answers `NotFound`. Replaying
  the exact original import identity and bytes is the repair: the gate's replay path re-runs its
  metadata step for the same committed answer, and `read_document` then reads the pinned version.
  It republishes nothing and creates no new version.
  This repair is **best-effort**. The replay answers the unchanged committed receipt whether or not
  the row write succeeds, so a repeated import can return `Committed` again while
  `read_document`/`start_ingest` keep answering `NotFound`. Confirm the same pinned versions read
  back before continuing; if they stay unreadable, stop and escalate — do not resend under a new
  identity, and do not treat `Committed` as proof the documents are readable.

`start_ingest` journals a run only after the gate receipt the import named is re-read and the
import's complete ordered committed outcome list matches the run's declared sources one for one —
a shortened, reordered, extended or retargeted projection of the same receipt refuses before any
row is written. Every source is then read back at its pinned version and digest-checked. The
manifest it fixes — intent, subject, methodology version, extractor and reviewer binding
descriptors, settlement policy, concurrency bound, chunk version and the per-source ids, versions
and digests — is never rewritten: the same run id and manifest answer the journaled run, and a
different manifest refuses with `IDEMPOTENCY_CONFLICT` without changing it. `ingest_status` and
`resume_ingest` read one caller's run back with its chunks in ordinal order; `resume_ingest`
re-reads the receipt instead of inferring success from the journal.

A run executes under the built-in `mindcore-source-memory-v1` methodology. The host binds an
extractor reasoner, a reviewer reasoner and a settlement policy with `with_ingest_providers`; the
trait types they implement are re-exported by `mindcore-runtime`, so a host compiles against that
crate alone. Every chunk is extracted and reviewed outside any storage transaction, and accepted or
revised claims settle through the existing capture and review boundaries. The persisted report
accounts for every proposal — committed record ids, the reviewer's decision and stated reason, or
the rejected, pending or failed detail. A run is `completed` only when every chunk and proposal is
terminal; mixed or unresolved work reports `partial` or `failed`. A handle with no bound providers,
a rebound descriptor or no journal publisher refuses a run that still has work before the first
model call: a fresh start leaves the run it just journaled `declared` and unadvanced, and a resume
leaves its run exactly as it was. A run whose every chunk is already terminal but which never wrote
its report persists that report from the journal without binding any of them. An unsupported
methodology is refused before any run row is written: a fresh start journals nothing, while a
resume refuses before any model call and leaves its run exactly as it was.

After reopen, `resume_ingest` continues the same run: completed extractor and reviewer checkpoints
are revalidated rather than called again, and an uncertain settlement reuses its stable receipt
identity, so no Memory is duplicated. The produced records are consumed through `recall` and record
read. `cognition_read` remains a separate Knowledge-carrier read; production never projects Memory
into it.

Because a run is seeded only from one wholly committed receipt, a **terminal partial** import
cannot seed a run over its published subset, and two separate imports cannot be merged into one
run: `start_ingest` takes exactly one receipt's complete ordered outcomes. Continuing a corpus that
the gate left partial needs a supported batch reconciliation step, which this slice does not
provide. `resume_ingest` writes no document version and produces no duplicate Memory; it updates
the run and chunk checkpoints, the settlement state and the persisted report. The receipt resolver
it calls may still repair its own receipt row when only the Git decision or head witness is durable.

Chunks are deterministic and lossless. `utf8-lines-v1` ends a chunk at the first newline inside the
4096-byte window (the newline stays in the chunk) and cuts a longer line at the last code-point
boundary at or before the bound, hashing each span with BLAKE3; the ordered chunk bytes rebuild the
exact stored source with no gap or overlap, and each `chunk_id` derives from the document, version,
ordinal, span and digest.

The source journey, the material-to-Mind production journey, the Memory lifecycle journey, the
knowledge journey and the whole-MVP journey are asserted from outside the library by a crate that
depends on `mindcore-runtime` and nothing beneath it:

```sh
cargo test --locked -p mindcore-consumer-tests --test source_ingest
cargo test --locked -p mindcore-consumer-tests --test material_to_mind
cargo test --locked -p mindcore-consumer-tests --test memory_lifecycle
cargo test --locked -p mindcore-consumer-tests --test knowledge_journey
cargo test --locked -p mindcore-consumer-tests --test consumer_mvp
```

`consumer_mvp` is the acceptance journey: after a cold reopen it exercises every owner-named
capability — registry, sources and the persisted report, candidate/subject/record/grant/freeze
lifecycle, adoption, document search, `recall_context`, `absorb` (settle, pending, replay and
revalidation), `deliberate`, and the existing
capture/review/recall/cognition_read/knowledge get/put/list surface — and then proves exact-once
pagination over 513+ live knowledge rows. `recall_context` reads knowledge through the bounded
512-row list, so the journey runs it before the 513-row phase: a caller admitted to read Knowledge
gets `InternalError` once the Mind holds more than 512 live knowledge rows, a recall-only caller
instead gets the pack with an empty knowledge slot, and pagination does not compose into the
workflow yet (tracked as `I-000314`).

## Serving a peer

`mindcore-daemon` is the reference host for the peer form: one process, one store file, one Unix
socket. Its TOML config names the store, the socket, the responder's seed file, the journal
directory, the admitted peers (each `public_key` mapped to a `principal`) and the one adoption
route; every table denies unknown keys, so a typo is a start failure rather than a silently
ignored setting. It takes a single-instance lock before it opens the store — so one database file
is served by one process — and on `SIGTERM` or `SIGINT` it drains instead of dropping a live
responder. A second instance on the same store exits with code 2.

```sh
cargo run --locked -p mindcore-daemon -- --config daemon.toml
```

What it serves is `mindcore-runtime`'s. `MindcoreServe` composes the workflow engine, the routed
knowledge face, the host's memory service and the optional history and adoption faces into a
`MindcoreSurface`: the ports, a manifest and the handlers a `ConnectResponder` needs. The
advertised `capabilities` and `tools` are derived from what is actually served, never from a
host-supplied string, and the runtime refuses to invent what only a host can decide — transport,
identity, admission and the journal publisher. An embedding host that supplies the same builds its
own responder and needs no daemon.

The Connect seam is opt-in, not part of the default build. `mindcore-runtime`, `mindcore-spoke` and
`mindcore-sqlite` compile it only with their `serving` feature, the default closure links neither
`spoke-connect` nor `libp2p`, and `mindcore-daemon` enables the feature on all three. A host that
only calls the facade keeps the default features and compiles no transport; a host that serves peers
selects `serving` and supplies the transport, identity, admission and publisher itself.

The obligations the host takes, the `ServeFaces` fields and the served-operation list are in
[docs/serving.md](docs/serving.md).

## Storage and guarantees

- **One embedded store, one owner.** `mindcore-sqlite` opens the SQLite file through
  `MindStore::open` over one connection and one append-only embedded migration set, with WAL,
  foreign keys and a busy timeout. In one process a canonical file has one owner: a second
  independent open answers `StoreError::AlreadyOpen` without touching the file, clones of the
  store's connection handle share that one connection and owner, and `close` releases it so the
  next `open` reopens the file. The open lock is advisory and covers only the initialization
  window: cooperating openers serialize classification and migration, the lock is not a lifetime
  lock, and `MindStore` provides no cross-process lifetime exclusion — its one-owner rule is
  process-local. A symbolic link at the store path is refused as `InvalidInput` rather than
  followed, so its target and the link cannot be claimed as two databases. The daemon has its own
  single-instance lock, and running two processes against one file is unsupported.
- **Idempotent writes.** A repeated idempotency key re-answers the recorded outcome instead of
  repeating the effect, and a replay reads the receipt rather than re-running the operation.
- **Conditional revisions.** `expected_base_revision` makes every knowledge update a
  compare-and-swap, and a refusal leaves the row untouched.
- **Provenance that resolves.** An adopted copy anchors to its source scope, entry and revision and
  resolves through the source's retirement chain, so it names the live terminal rather than a
  retired hop.
- **Immutable migrations.** A published migration file never changes — the lock records its
  sha256 — and new schema arrives as appended files. Opening takes the store root's lock and runs
  one connection's catalog snapshot, WAL setup and migration, so cooperating openers serialize. A
  database whose applied set is a prefix of the embedded set reopens and takes the appended files;
  a newer, divergent, unrecognized or unfinished schema is refused by typed name, keeping the main
  database and any pending `-wal` byte-identical, and is never recreated or converted. A downgrade
  is not a recovery: a newer store needs a build that embeds every applied version; a changed checksum
  needs a build whose embedded file has exactly the recorded checksum; a gap is refused by every build
  whose embedded set still names the missing version and opens under a build whose embedded set begins
  with the observed applied versions and matches their checksums — like a dirty state, a known-good
  copy also serves.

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
- **One process per database file.** The single-owner rule is process-local: nothing in the library
  detects a second process on the same canonical file, running one is unsupported, and the daemon's
  single-instance lock is how the peer form stays one process.
- **The addon is built, not shipped.** `bindings/node` loads `libmindcore_binding` from
  `target/{debug,release}` or from the path `MINDCORE_BINDING_PATH` names; build it with
  `cargo build -p mindcore-binding`.
- **nshm is future work.** `mindcore-nshm`, the proposed native-module form, is not implemented at
  this head and has no crate; the Node addon above is retained, and no proposed ADR is in force.

## Contributing / Changelog

Contributor conventions and the local checks are in [CONTRIBUTING.md](CONTRIBUTING.md); release
history is in [CHANGELOG.md](CHANGELOG.md). Working in this repository rather than embedding the
library is [docs/for-agents.md](docs/for-agents.md), and the publishing steps are
[docs/releasing.md](docs/releasing.md).
