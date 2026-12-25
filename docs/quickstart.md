# Quick start: one Mind in process

This tutorial takes you from an empty directory to a Mind that has heard something, settled it
into a record, recalled it, written one judgment and read the `MindState` derived from it. You
operate the Mind through `mindcore_runtime::Mind`, the facade in `mindcore-runtime` — one of the
four ways to reach a Mind: the In-process Rust form, the one a Rust host links into its own
process. The [README](../README.md#four-ways-to-reach-one) names the other three — the SPOKE peer,
the In-process TSX via `mindcore-nshm`, and the single-binary CLI / stdio MCP server via
`mindcore-cli`; [Serving a peer](serving.md) covers the SPOKE-peer form and its
[Native Shell form](serving.md#the-native-shell-form) section covers the in-process TypeScript-host
form, while [CLI and stdio MCP](cli-mcp.md) covers `mindcore`.

It is a guided path, not a complete API reference. The record model is in
[Concepts](concepts.md), and the facade's full contract is
[`facade.md`](../.agents/specs/architecture/facade.md).

## What you will do

1. Create a Mind and open its handle.
2. Capture a memory, review it and recall the settled record.
3. Write the carrier with one cognition record and read the derived `MindState`.
4. Import source documents, produce a Mind from them and resume an interrupted run.
5. Drive the rest of the Memory lifecycle: subjects, candidates, records, grants and freeze.
6. Adopt shared knowledge, write a document, search it and page a collection past 512 rows.

## Prerequisites

- A stable Rust toolchain that satisfies the edition declared in `Cargo.toml`. That manifest
  owns any `rust-version` floor if one is introduced; this guide does not declare a separate one.
- A C toolchain (`cc`) the build can run. The workspace's `sqlx` configuration enables bundled
  SQLite, so SQLite is compiled from the source `libsqlite3-sys` vendors; no system SQLite library
  is linked or needs to be installed.
- Node.js with `node:fs` support, used by the configuration-reading helper below.
- `sqlite3` CLI and `sqlx-cli` only if you also run the repository checks.

## Run the example first

The shortest path is the documented example, run from a checkout of this repository:

```sh
cargo run --locked -p mindcore-runtime --example mind_facade
```

It prints the recalled record and the derived `MindState`, and its source
([`crates/mindcore-runtime/examples/mind_facade.rs`](../crates/mindcore-runtime/examples/mind_facade.rs))
is a complete, runnable version of the same record story. It opens the bare store with `Mind::open`,
which is enough for the story it tells; the page's steps 1–2 build the tenant authority store and
the authenticated, repositories-bound handle that every later step — the source import and
production runs in step 8 included — reuses. Step 7 needs a provider the example does not
construct; the rest of this page walks through every step.

## Add the dependency

Let Cargo write the host manifest so dependency requirements stay machine-owned. Run this from
the host crate, then use the same checkout's `crates/mindcore-runtime/Cargo.toml` and `Cargo.lock`
to review what resolved:

```sh
set -e
: "${MIND_CORE_CHECKOUT:?Set this to the Mindcore checkout root}"
command -v node >/dev/null

workspace_dependency() {
  node -e '
    const fs = require("node:fs");
    const text = fs.readFileSync(process.argv[1], "utf8");
    const section = text.match(/\[workspace\.dependencies\]([\s\S]*?)(?=\n\[|$)/)?.[1];
    const entry = section?.match(new RegExp(`^${process.argv[2]}\\s*=\\s*"([^"]+)"`, "m"))?.[1];
    if (!entry) throw new Error(`No workspace requirement for ${process.argv[2]}`);
    process.stdout.write(entry);
  ' "$1" "$2"
}

cargo add mindcore-base mindcore-sqlite mindcore-runtime \
  --git https://github.com/42ch-dev/mindcore
cargo add spoke-operations@"$(workspace_dependency "$MIND_CORE_CHECKOUT/Cargo.toml" spoke-operations)" \
  spoke-schemas@"$(workspace_dependency "$MIND_CORE_CHECKOUT/Cargo.toml" spoke-schemas)"
cargo add tokio --features macros,rt-multi-thread
cargo add serde_json
```

The first command keeps the Mindcore family on one Git revision. The helper reads the SPOKE
requirements from the supplied checkout's `Cargo.toml`, so `cargo add` cannot choose a different
cohort and this page carries no version pin. Tokio's features are stated because they are runtime
behavior the example needs, not a version: `macros` supplies the entry-point macro and
`rt-multi-thread` supplies the executor. Cargo selects versions; it does not infer the checkout's
feature requirements.

`mindcore-runtime`'s default features are `spoke` and `deliberation`: the `Mind` facade, the SPOKE
protocol adapter and the reasoner-driven settlement leg, with no transport. A host that needs a
subset selects it with `default-features = false`:

```sh
# Document grammar, compiler and bare-Git store only; no SQLite and no SPOKE protocol adapter.
cargo add mindcore-runtime --git https://github.com/42ch-dev/mindcore \
  --no-default-features --features knowledge
# Facade and SPOKE protocol adapter; no transport and no reasoner-driven settlement leg.
cargo add mindcore-runtime --git https://github.com/42ch-dev/mindcore \
  --no-default-features --features spoke
# Connect serving surface; implies deliberation and spoke, enables mindcore-sqlite/serving,
# and adds spoke-connect with its remote adapter plus tokio-completion.
cargo add mindcore-runtime --git https://github.com/42ch-dev/mindcore \
  --no-default-features --features serving
```

The feature table and the `mindcore-sqlite`, `mindcore-spi` and `mindcore-nshm` switches are in
the [README](../README.md#additive-features).

`mindcore-base`, `mindcore-spi` and `mindcore-sqlite` have published registry implementations.
The facade and its remaining public dependencies do not yet have a supported stable cohort;
until `tooling/release/` publishes one, Git is the only source for the whole family. The
checkout's `Cargo.toml` owns its preparation version, `Cargo.lock` owns the resolved revision,
and [docs/releasing.md](releasing.md) describes the release authority. Mixing registry and Git
members of either the Mindcore family or the SPOKE cohort would load two copies of the same types.
A host does not need `mindcore-spi` directly unless its own code imports it; the knowledge, spoke
and deliberation layers are additive features of `mindcore-runtime`. The complete runnable example
remains `crates/mindcore-runtime/examples/mind_facade.rs`.

## 1. Create a Mind

```rust
use std::sync::Arc;

use mindcore_base::boundary::CallerId;
use mindcore_runtime::minds::{self, CreateMind};
use mindcore_runtime::{activation, authority_database, TenantAuthorities, TenantRepos};
use mindcore_sqlite::MindStore;
use spoke_operations::SpokeResult;

// Every facade call answers a `SpokeResult`: unwrap yours the way your host handles refusals.
fn ok<T>(result: SpokeResult<T>, step: &str) -> T {
    match result {
        SpokeResult::Ok(value) => value,
        SpokeResult::Reject(reject) => panic!("{step} refused: {}: {}", reject.code, reject.message),
    }
}

// The host owns one authority root. Its tenants directory, each tenant's authority database and
// the tenant's repositories are opened beneath it. Source import and production run need the
// activated tenant, so create the Mind in that tenant's authority database, not a bare file.
let authorities = Arc::new(ok(TenantAuthorities::open("root".into()).await, "authorities"));
let tenant = ok(authorities.for_tenant("acme").await, "tenant");
let repos = Arc::new(TenantRepos::new(Arc::clone(&authorities)));
ok(repos.for_tenant("acme").await, "repositories");
ok(activation::activate(&tenant.connection).await, "activation");
let store = MindStore::open(&authority_database(&tenant))
    .await
    .expect("open the tenant authority store");
let owner = CallerId::new("caller_wren");
let created = ok(
    minds::create(
        &store,
        &CreateMind {
            mind_id: None,
            display_name: Some("Wren".to_string()),
            owner: owner.clone(),
        },
    )
    .await,
    "create",
);
```

`create` writes the space, the cognition carrier, the registry row and the owner's default grant
in one transaction, and a refusal leaves no row. `mind_id: None` asks the registry for a fresh id;
a Mind's id is its space id, so the registry row, the space and the carrier cannot disagree.
`CallerId` is the authenticated caller and every later operation re-checks its live grants.

## 2. Open the handle and give it a journal publisher

```rust
use mindcore_runtime::{journal_dir, Mind, Principal};

// The host's authenticated identity in the tenant. Its id is the same caller that created the Mind.
let principal: Principal = serde_json::from_value(serde_json::json!({
    "principal_id": "caller_wren",
    "extensions": {"mindcore": {"tenant": "acme"}},
}))
    .expect("the host principal");

// The journal root is the host's: create it and make its creation entry durable before the
// first publish — the publisher refuses a missing root.
std::fs::create_dir_all("journal").expect("create the journal root");
std::fs::File::open(".")
    .and_then(|parent| parent.sync_all())
    .expect("sync the journal root's creation entry");

let mind = ok(
    Mind::open_authenticated(&store, principal, created.id.as_str(), &repos).await,
    "open",
)
.with_journal_publisher(journal_dir("journal"));
```

`open_authenticated` resolves the principal's tenant, requires `store` to be that tenant's
authority database, and binds the tenant's repositories to the handle; the registry read runs
under the principal's id, so a Mind the caller cannot see answers the registry's own `NotFound`.
This composition is what `import_documents`, `start_ingest` and `resume_ingest` require: an
ordinary `Mind::open` handle refuses them before interpreting the request. The handle caches no
grant and confers none: a frozen Mind opens, and every operation re-reads the live state on its
own transaction. The journal publisher is the host's input — the facade never invents one — and
`journal_dir` is the one publisher the crate offers. Creating the root writes an entry in its
parent, and only the host can make that entry durable, so sync the parent exactly as above.

## 3. Capture a memory

Before a memory write, the subject it is written under must exist. `ensure_subject` registers the
caller-named subject — the caller names it, never the facade:

```rust
use mindcore_runtime::MemorySubjectsEnsureRequest;

let subject: MemorySubjectsEnsureRequest = serde_json::from_value(serde_json::json!({
    "space_id": created.id.as_str(),
    "subject_id": "subj_wren",
}))
.expect("an ensure request");
ok(mind.ensure_subject(&subject).await, "ensure subject");
```

```rust
use mindcore_runtime::Capture;

let text = "the north gate is shut after dusk";
let content = serde_json::json!({ "text": text });
// The capture declares its source anchor: the production boundary refuses one without it.
let extensions = serde_json::json!({
    "mindcore": { "source_id": "docs/north-gate", "quote_span": { "start": 0, "end": text.len() } },
});
let capture = Capture {
    subject: "subj_wren",
    context: None,
    content: &content,
    occurred_at: None,
    kind_hint: None,
    idempotency_key: "cap-north-gate",
    extensions: Some(&extensions),
};
let captured = ok(mind.capture(&capture).await, "capture");
let candidate_id = serde_json::to_value(&captured).expect("the response serializes")
    ["result"]["candidate_ids"][0]
    .as_str()
    .expect("the capture stages one candidate")
    .to_string();
```

`capture` takes the caller-named subject — never a default — and stages a **pending candidate**.
The candidate is not recallable and is not a record.

## 4. Review the candidate

```rust
use spoke_schemas::memory_candidates_review_request::Decision;

let promote: Decision = serde_json::from_value(serde_json::json!({ "action": "promote" }))
    .expect("a promote decision");
let reviewed = ok(
    mind.review(&candidate_id, &promote, "rev-north-gate").await,
    "review",
);
let record_id = serde_json::to_value(&reviewed).expect("the response serializes")
    ["result"]["record_ids"][0]
    .as_str()
    .expect("promote retains one record")
    .to_string();
```

`review` answers the settled receipt instead of a stage: the fold — staging, publication,
settlement — is the handle's. `promote` retains one record, `fragment` several and `drop` none. A
failed publication leaves no record and the same idempotency key can be repeated; a failure after
durable staging answers `OUTCOME_UNCERTAIN`, and the caller repeats the same review to settle it.

## 5. Recall the settled record

```rust
use mindcore_runtime::Recall;

let selection = serde_json::json!({ "mode": "subject_all" });
let recall = Recall {
    subject: "subj_wren",
    selection: &selection,
    max_items: 10,
    max_bytes: None,
    query: None,
    cursor: None,
};
let page = ok(mind.recall(&recall).await, "recall");
```

Recall reads live records only. `max_items` is required because every recall the facade sends is a
valid wire request; `selection` is the read-selection member exactly as the wire carries it.

## 6. Write the carrier and read the judgment

The cognition carrier is an ordinary knowledge entry, and `knowledge_put_carrier` is its one
validated boundary — the same gate `knowledge_put` uses, with the carrier's own rules. The entry id
comes from the handle; a host never composes it.

```rust
use mindcore_base::cognition::append_cognition_record;

let carrier = ok(
    mind.knowledge_get(mind.carrier_entry_id(), None).await,
    "read the carrier",
);
let carrier_revision = carrier.revision.expect("a stored carrier has a revision");
let record = serde_json::json!({
    "kind": "belief",
    "order": 1,
    "record_id": "cog_north_gate",
    "holder": {
        "kind": "knowledge_entry",
        "namespace": "mindcore",
        "id": mind.carrier_entry_id(),
    },
    "target": {
        "carrier": {
            "kind": "knowledge_entry",
            "namespace": "mindcore",
            "id": mind.carrier_entry_id(),
        },
        "target_id": "prop_north_gate_shut",
        "kind": "proposition",
    },
    "assessor": {
        "kind": "principal",
        "namespace": "mindcore",
        "id": "caller_wren",
    },
    "assessor_role": "holder_self_report",
    "basis": {
        "kind": "evidence",
        "evidence": [{ "kind": "memory_record", "namespace": "mindcore", "id": record_id }],
    },
    "assessment_context": { "context_id": created.id.as_str() },
    "assessed_at": "2026-01-01T00:30:00Z",
    "effective_at": "2026-01-01T00:30:00Z",
    "view": "current",
    "q": {
        "value": 0.8,
        "assertion": "belief_attribution",
        "method": "two_witness_reports",
        "calibration": "uncalibrated",
    },
    "extensions": {},
});
let updated = append_cognition_record(&carrier, record)
    .expect("one valid record appends to the carrier");
let written = ok(
    mind.knowledge_put_carrier(updated, Some(carrier_revision), "carrier-update")
        .await,
    "write the carrier",
);
```

The expected revision makes the write a compare-and-swap: a row that has moved answers
`StoredRevisionStale`, and the refusal leaves it untouched. The third argument is the caller's
idempotency key, which these keyed writes require, and the answer carries the write's receipt:
the same key carrying the same request replays the settled revision and that receipt instead of
writing again, while the same key carrying other bytes answers `IDEMPOTENCY_CONFLICT`. The carrier,
its validation boundary and the derived state are in [Concepts](concepts.md#cognition).

```rust
let cognition = ok(mind.cognition_read().await, "cognition read")
    .expect("one record on the carrier is a judgment");
println!("{}", serde_json::to_string_pretty(&cognition.mind_state).expect("the state prints"));
```

`cognition_read` answers the carrier's current-view records and the `MindState` derived from them.
A fresh carrier answers `None` — a Mind without a judgment is a state, not an error. `MindState` is
derived on every read, never stored a second time. `knowledge_list` sits on the same handle; it is
bounded, and a collection over 512 live entries answers the store's own
`COLLECTION_OVER_CAPACITY`. Step 10 covers the separate page path for a collection past that bound.

## 7. Deliberate, when the host supplies a reasoner

`deliberate` is not in `mind_facade`: the example assembles no providers, and the call needs the
host's `Reasoner` before it can complete. It takes a target and the evidence the verdict may rest
on — no subject — and stamps the Mind's id as the assessment context:

```rust
use std::time::Duration;
use mindcore_runtime::{Deliberation, MindProviders};

// `reasoner` is a host-supplied `Arc<dyn Reasoner>`; `target` and `evidence` come from your host.
let mind = mind.with_providers(MindProviders {
    reasoner: Some(reasoner),
    ..Default::default()
});
let deliberation = Deliberation {
    target: &target,
    evidence: &evidence,
    timeout: Duration::from_secs(10),
};
let outcome = ok(mind.deliberate(&deliberation).await, "deliberate");
```

The providers are the host's, as on the served surface: without a reasoner, `deliberate` answers
`InternalError` with `details.kind = "reasoner_unavailable"`. It settles only under a space-wide
live `recall` grant, and an unsettled intent anywhere in the Mind withholds the commit.

`recall_context` and `absorb` are the other two workflow operations on the same handle and the same
`MindProviders`. `recall_context` packs the recall page and the Mind's knowledge into a
`ContextPack` under a token budget. Ranking follows the providers bound: without an embedder it
keeps the existing lexical ranking; an embedder alone still vector-ranks the page and only skips
the reasoner's rerank permutation; with both, the reasoner reranks. Its knowledge side does not go
through the bounded `knowledge_list`: the snapshot pins the caller's admitted Knowledge set as one
digest over the collection, the disclosure predicate, every admitted `(entry_id, revision)` pair
and the covering `knowledge_read` grant revisions — the first 16 bytes of a BLAKE3 digest, written
as 32 lowercase hex characters — and retains no entry, so a caller without knowledge admission
still receives the pack with an empty knowledge slot and a larger collection no longer refuses the
pack. The release then re-reads the Memory page, streams the admitted Knowledge sequence in
`1..=512`-row keyset pages into the bytes the records left, verifies the digest and answers the
pack; it retains one page of decoded entries plus the budget's entries, so what it holds is bounded
by the page and the budget rather than by the collection. `recall_context` itself runs the default
plan (page 512 from the first row); `recall_context_with_plan` takes a `KnowledgeReadPlan` whose
`page_size` is `1..=512` — anything else is `InvalidInput` — and whose `cursor` is the opaque
cursor a `knowledge_list_page` answered, so a page and a pack continue each other. An invalid,
foreign or moved cursor answers `CursorInvalid`, and a bare handle, which has no admitted
viewpoint, answers `NotAuthorized` for a cursor. `absorb` runs one capture through the injected
reasoner and optional lens and answers `Settled`, `Pending` or `Dropped` for each candidate;
without a reasoner every fresh candidate stays `Pending` and that decision is durable, so a later
replay reports it. `absorb` commits its capture before any provider or policy work, so it promises
a capture receipt, pending and replay rather than an engine deadline: a stalled provider leaves
the durable capture to replay. Revalidation differs by workflow: `recall_context` refuses
`RevisionConflict` when the page or knowledge set it planned over moved, while `absorb` rechecks
the revisions its decision cites and its settlement's own admission/CAS — a change to an uncited
record does not refuse it, and a cited record that lost admission refuses it with that admission's
code. For `recall_context` that revalidation covers both slots: a Memory page that moved, or an
admitted Knowledge row or covering `knowledge_read` grant that moved while providers ran, answers
`RevisionConflict` rather than a partial or stale pack.

## 8. Import sources, produce a Mind and resume an interrupted run

Source import and the run journal need the **authenticated composition** steps 1–2 opened, not a
bare `Mind::open` handle: a bare handle answers `NOT_AUTHORIZED` before it interprets the request.
That handle already points at the tenant's authority database and binds the tenant's document
store, so this step reuses it. Bind its journal publisher before any run, then add the host's role
collaborators below. The consumer tests
([`crates/mindcore-consumer-tests/tests/source_ingest.rs`](../crates/mindcore-consumer-tests/tests/source_ingest.rs)
and [`crates/mindcore-consumer-tests/tests/material_to_mind.rs`](../crates/mindcore-consumer-tests/tests/material_to_mind.rs))
run the same composition end to end.

```rust
std::fs::create_dir_all("journal").expect("create the journal root");
std::fs::File::open(".")
    .and_then(|parent| parent.sync_all())
    .expect("sync the journal root's creation entry");
let mind = mind.with_journal_publisher(journal_dir("journal"));
```

A run settles accepted and revised claims through the memory and review boundaries, so this handle
publishes too: bind the journal root before any run, exactly as step 2 did. A handle that binds
providers but no publisher journals the run and then refuses it before the first model call, leaving
the journaled run as it was.
The import is create-only: a batch writes new ids, and `correction_round` changes the request
identity rather than overwriting an occupied id.

```rust
use mindcore_runtime::ingest::{
    methodology, DocumentImport, PolicyDescriptor, RoleBindingDescriptor, SourceDocument,
    StartIngest,
};

let import = DocumentImport {
    batch_id: "source-1".to_owned(),
    correction_round: 0,
    documents: vec![SourceDocument {
        entry_id: "spec.notes".to_owned(),
        bytes: "# Notes\n\n- one\n- two\n".to_owned(),
    }],
};
let imported = ok(mind.import_documents(&import).await, "import");
```

Four states need different host action:

- **Committed** — every source reads back at its pinned version. Continue.
- **Terminal incomplete** — the gate settled a receipt naming an unpublished target. The published
  documents stay; the rest do not exist. Replaying the same identity republishes nothing.
- **In-flight or uncertain** — a live attempt may still publish. Retry later under the same
  identity.
- **Committed but unreadable** — the receipt and the Git head exist, the disclosure row did not, so
  `read_document` answers `NotFound`. Replaying the exact original `batch_id`, `correction_round`
  and bytes is the repair; it republishes nothing. The repair is best-effort: the replay answers
  the same `Committed` receipt even if the row write fails again, so read the pinned versions back
  before continuing and stop if they stay unreadable.

Production runs the built-in `mindcore-source-memory-v1` methodology. Compose the handle with the
host's collaborators before starting — the extractor and reviewer `Reasoner`s and a `PolicyHook`
chosen by the `PolicyDescriptor` — and supply them with `with_ingest_providers`:

```rust
// `providers` is the host's `IngestProviders`; its trait types are re-exported by
// `mindcore-runtime`. A handle without them refuses a run that still has work before any model
// call: a fresh start leaves the run it just journaled `declared` and unadvanced, and a resume
// leaves the run exactly as it was. A fully terminal run that never wrote its report is finalized
// from its journal without them, and an unsupported methodology is refused before any run row is
// written.
let mind = mind.with_ingest_providers(providers);
```

`start_ingest` needs one wholly committed receipt and binds the run to that receipt's complete
ordered committed outcomes:

```rust
let started = ok(mind.start_ingest(&StartIngest {
    run_id: "run-1".to_owned(),
    import: imported.clone(),
    intent: "Summarize the corpus.".to_owned(),
    methodology_version: methodology::METHODOLOGY_VERSION.to_owned(),
    subject_id: "subject_wren".to_owned(),
    extractor: RoleBindingDescriptor {
        binding_id: "extractor".to_owned(),
        implementation: "reasoner.a".to_owned(),
    },
    reviewer: RoleBindingDescriptor {
        binding_id: "reviewer".to_owned(),
        implementation: "reasoner.b".to_owned(),
    },
    settlement_policy: PolicyDescriptor {
        policy_id: "policy.default".to_owned(),
        mode: "auto_settle".to_owned(),
    },
    concurrency: std::num::NonZeroUsize::new(2).expect("two workers"),
}).await, "start the run");
```

A shortened or reordered projection of the same receipt refuses before any row is written, and so
does a **terminal partial** import: a run cannot be seeded from a subset of a receipt, and two
imports cannot be merged into one run.

The call extracts and reviews every chunk outside any storage transaction, settles accepted and
revised claims through the same capture and review boundaries, and answers the journaled run with
its persisted report. The report accounts for every proposal: committed record ids, the reviewer's
decision and reason, or the rejected, pending or failed detail. A run is `completed` only when every
chunk and proposal is terminal; mixed or unresolved work is `partial` or `failed`.

Close and reopen the store, then call `resume_ingest(run_id)` to continue an interrupted run.
Completed extractor and reviewer checkpoints are revalidated, never called again, and an uncertain
settlement reuses its receipt identity, so no Memory is duplicated. Read the report with
`ingest_status(run_id)` and consume the produced records through `recall` and record read.
`cognition_read` is a separate Knowledge-carrier read: production does not project Memory into it.

## 9. Drive the rest of the memory lifecycle

Steps 3–5 compose one write path; the same handle also carries the rest of a subject's lifecycle.
This section continues on the step 2 `mind`, the step 1 `created` and the step 4 `record_id`.
Step 8 reused that authenticated handle and added its ingest publisher/providers, so the lifecycle
calls below keep using the same Mind and bindings.
Each call takes an existing SPOKE request DTO re-exported by `mindcore-runtime`, and the handle
forces its own id as `space_id`, so a request names only what it is about — a `space_id` naming
another Mind refuses `InvalidInput` before a transaction opens.

A capture the caller does not want settled leaves a pending candidate; dismiss it under its
revision:

```rust
use mindcore_runtime::MemoryCandidatesDismissRequest;

let other_text = "the lamp was lit at dusk";
let other = serde_json::json!({ "text": other_text });
let other_anchor = serde_json::json!({
    "mindcore": { "source_id": "docs/north-lamp", "quote_span": { "start": 0, "end": other_text.len() } },
});
let pending = ok(mind.capture(&Capture {
    subject: "subj_wren",
    context: None,
    content: &other,
    occurred_at: None,
    kind_hint: None,
    idempotency_key: "cap-north-lamp",
    extensions: Some(&other_anchor),
}).await, "capture");
let other_candidate = serde_json::to_value(&pending).expect("the response serializes")
    ["result"]["candidate_ids"][0]
    .as_str()
    .expect("the capture stages one candidate")
    .to_string();

let dismiss: MemoryCandidatesDismissRequest = serde_json::from_value(serde_json::json!({
    "space_id": created.id.as_str(),
    "candidate_id": other_candidate,
    "expected_revision": 1,
    "idempotency_key": "dismiss-north-lamp",
}))
.expect("a dismissal request");
ok(mind.dismiss_candidate(&dismiss).await, "dismiss");
```

`list_candidates` answers one page of the candidates the caller may review — both `pending` ones and
ones a decision already `consumed` — and `get_candidate` reads one by id; add `"status": "pending"`
to the list request when you want only the work still waiting on a decision. A page holds at most
the adapter's `max_page_size`; when the response carries a `next_cursor`, pass it back as `cursor`
with the same selection until it is absent, or you will leave pending work unreviewed. A dismissal
consumes the candidate at revision 2, and repeating the same key replays the recorded receipt
rather than consuming twice.

A subject can be fenced and unfenced, and a fence refuses the next write under it:

```rust
use mindcore_runtime::{MemorySubjectsFenceRequest, MemorySubjectsGetRequest};

let fence: MemorySubjectsFenceRequest = serde_json::from_value(serde_json::json!({
    "space_id": created.id.as_str(),
    "subject_id": "subj_wren",
    "action": "fence",
    "target": { "type": "subject" },
    "expected_revision": 1,
    "idempotency_key": "fence-subj-wren",
}))
.expect("a fence request");
let fenced = serde_json::to_value(&ok(mind.fence_subject(&fence).await, "fence"))
    .expect("the response serializes");
assert_eq!(fenced["result"]["status"], "fenced");
// The fence answers revision 2; an unfence stands on the revision the subject now holds.
assert_eq!(fenced["result"]["revision"], 2);

let unfence: MemorySubjectsFenceRequest = serde_json::from_value(serde_json::json!({
    "space_id": created.id.as_str(),
    "subject_id": "subj_wren",
    "action": "unfence",
    "target": { "type": "subject" },
    "expected_revision": 2,
    "idempotency_key": "unfence-subj-wren",
}))
.expect("an unfence request");
let unfenced = serde_json::to_value(&ok(mind.fence_subject(&unfence).await, "unfence"))
    .expect("the response serializes");
assert_eq!(unfenced["result"]["status"], "active");

let read: MemorySubjectsGetRequest = serde_json::from_value(serde_json::json!({
    "space_id": created.id.as_str(),
    "subject_id": "subj_wren",
}))
.expect("a subject read request");
ok(mind.get_subject(&read).await, "subject read");
```

The `unfence` action on the revision the fence left restores `active`, and until it does the subject's
write gate refuses every record mutation under it with `SubjectFenced` — so unfence before the record
steps below. A `get_subject` carries the subject's status, revision and fenced contexts. Records are
created, corrected, promoted and tombstoned through the same handle. A stale `expected_revision`
refuses `RevisionConflict`, and repeating an idempotency key replays the recorded receipt:

```rust
use mindcore_runtime::{MemoryRecordsDeleteRequest, MemoryRecordsUpdateRequest};

let correct: MemoryRecordsUpdateRequest = serde_json::from_value(serde_json::json!({
    "space_id": created.id.as_str(),
    "record_id": record_id,
    "content": { "text": "the north gate was shut before dusk" },
    "expected_revision": 1,
    "idempotency_key": "correct-north-gate",
}))
.expect("a correction request");
ok(mind.update_record(&correct).await, "correct");

let tombstone: MemoryRecordsDeleteRequest = serde_json::from_value(serde_json::json!({
    "space_id": created.id.as_str(),
    "record_id": record_id,
    "expected_revision": 2,
    "idempotency_key": "delete-north-gate",
}))
.expect("a deletion request");
ok(mind.delete_record(&tombstone).await, "delete");
```

Deletion tombstones the row: the content empties, the record leaves a live list, and the row stays
as its tombstone. Each way of looking at it refuses differently without the subject's `admin` grant,
and the two read calls are not the same refusal:

- `get_record` answers `NotFound`, the same answer an unknown record id gets.
- A normal `list_records` omits the tombstone rather than refusing.
- `include_tombstoned: true` refuses the whole request with `NotAuthorized`, because the flag asks
  for rows the caller's admin grant does not cover.

With the subject's `admin` grant and the applicable `records_read` or `recall` coverage, `get_record`
answers the tombstone and `include_tombstoned: true` lists it. A normal `list_records` still omits it:
the flag, not the grant, asks for tombstoned rows, and only the explicit form widens the selection.
The other calls in the set are `create_record`, `get_record` and `promote_record`, which moves a
record to a context scope.

Sharing is a grant, and it is live: `issue_grant`, `list_grants` and `revoke_grant` take the same
DTOs; an admin caller sees every grant while any other caller sees only its own; and `list_grants`
answers one page, so pass `next_cursor` back as `cursor` until it is absent. Revocation removes the
named grant only: the next operation re-reads the caller's live grants and refuses only when no
remaining grant still covers it, so a caller holding a second covering grant keeps working on the
open handle. `freeze` and `unfreeze` are the space's own transitions: a freeze refuses the next
fresh freeze-gated mutation on every open handle, while the adapter's reads, its maintenance
allowlist — `unfreeze`, a grant revocation, a committed replay — and its already-authorized
maintenance work stay available. The whole journey, across a store reopen and without touching
anything beneath `mindcore-runtime`, is
[`crates/mindcore-consumer-tests/tests/memory_lifecycle.rs`](../crates/mindcore-consumer-tests/tests/memory_lifecycle.rs);
this step's own snippets, assembled in one scope and run in the order above, are
[`crates/mindcore-consumer-tests/tests/quickstart_sequence.rs`](../crates/mindcore-consumer-tests/tests/quickstart_sequence.rs).

## 10. Adopt shared knowledge, write a document, search and page

The scoped store also carries the shared-source path. The host binds the adoption route when it
builds the handle: the route names the host's shared collection and the wire id recorded in every
copy's anchor, never a destination. A handle without a route refuses every adoption with the fixed
`NotAuthorized` before any read.

```rust
use mindcore_runtime::{AdoptionRoute, KnowledgeScope};

let mind = mind.with_adoption_route(AdoptionRoute {
    scope_id: "spc_shared".to_owned(),
    source: KnowledgeScope::new("shared"),
});
```

The source collection is the host's: it writes the shared row `ke_shared` at revision 1 through the
store's own carrier write, and adoption then copies it into the opened Mind. That row belongs to the
shared scope, not to the Mind, so the host configures it on the store before any adoption:

```rust
use mindcore_runtime::KnowledgeEntry;

let shared: KnowledgeEntry = serde_json::from_value(serde_json::json!({
    "schema_version": 1,
    "entry_id": "ke_shared",
    "entry_type": "character",
    "canonical_name": "row ke_shared",
    "status": "confirmed",
    "body": {},
    "extensions": {},
    "revision": 1,
    "source_anchor": {
        "schema_version": 1,
        "source_id": "docs/ke_shared",
        "extensions": {"mindcore": {}},
    },
}))
.expect("a shared source row");
ok(
    store
        .knowledge(KnowledgeScope::new("shared"))
        .write_carrier_entry(shared, None)
        .await,
    "shared source",
);
```

```rust
use mindcore_runtime::KnowledgeAdoptRequest;

let adoption: KnowledgeAdoptRequest = serde_json::from_value(serde_json::json!({
    "source_scope_id": "spc_shared",
    "source_entry_id": "ke_shared",
    "source_revision": 1,
    "destination_scope_id": created.id.as_str(),
    "idempotency_key": "ke_shared-1",
}))
.expect("an adoption request");
let adopted = ok(mind.adopt(&adoption).await, "adopt");
```

`adopt` requires the request's source and destination to equal the route's source and the opened
Mind: any other value answers the fixed `NotAuthorized` — the direct port's `NotFound` for a
mismatched source is collapsed here — before the port's one transaction admits the caller, resolves
the destination, walks the retirement chain and writes the anchored copy. The request's
`idempotency_key` is the write's key: the same key replays the recorded adoption, while a different
key aimed at a copy that already exists answers `already_present` from the stored anchor.
`write_document` is the same single-put gate an import reaches, for one source: the exact UTF-8 text
travels in the canonical envelope, `req-1` is that write's idempotency key, and the answer carries
`extensions.mindcore.write_receipt`.

`SourceDocument` is already in scope from step 8's import, so this step reuses that binding and
writes a document id of its own: create-only `write_document(None)` refuses an occupied id, and
`spec.notes` is step 8's.

```rust
let document = SourceDocument {
    entry_id: "spec.knowledge-note".to_owned(),
    bytes: "Silver birch bark under snow\n".to_owned(),
};
let written = ok(
    mind.write_document(&document, None, "req-1").await,
    "write document",
);
```

A written document is not a knowledge row: neither `knowledge_list` nor `knowledge_list_page` carries
it. `search` ranks the documents the caller is admitted to and re-authorizes every hit on live
authority. A withheld document is simply not ranked, so the query may answer no hits; losing the
caller's own grant refuses the search itself.

```rust
for hit in ok(mind.search("birch", 10).await, "search") {
    println!("{} {:.3}", hit.handle.document.entry_id, hit.score);
}
```

A collection past the bounded list's 512 live entries is walked with the keyset page: pass
`next_cursor` back as `cursor` until it is absent. The bound is on the collection's live rows before
disclosure, so a Mind over it answers `COLLECTION_OVER_CAPACITY` for every caller and the page is
the only path. The page carries exactly the rows `knowledge_list` carries: the caller's own
`owner-private` rows are disclosed under its own viewpoint, while another principal's
`owner-private` row — or any row carrying another disclosure value — is absent from both. The cursor names the Mind, its collection, the caller and the predicate it was issued under
together with the collection's snapshot and the live grants that covered the read — never the
handle that read the page. A second handle opened on the same Mind and scope continues it, while a
cursor presented under another Mind, collection or caller, or after a row, the predicate, a grant's
revision or a covering grant's expiry moved the bound set, answers `CursorInvalid` rather than
restarting or skipping. A page and a context pack continue each other: `next_cursor` is exactly
what `recall_context_with_plan` takes as its plan's `cursor`, and a pack answers no cursor of its
own because its Knowledge slot is budget-cut rather than paged.

```rust
use std::num::NonZeroU32;

let mut cursor = None;
loop {
    let page = ok(
        mind.knowledge_list_page(NonZeroU32::new(200).expect("page limit"), cursor.as_deref())
            .await,
        "page",
    );
    for entry in &page.entries {
        println!("{}", entry.entry_id);
    }
    match page.next_cursor {
        Some(next) => cursor = Some(next),
        None => break,
    }
}
```

The whole journey — the document, 513 ordinary rows written through `knowledge_put` (so 515 live
rows with the carrier and the adopted copy), the search, the exact-once walk, the cursor refusals and
a cold reopen — is
[`crates/mindcore-consumer-tests/tests/knowledge_journey.rs`](../crates/mindcore-consumer-tests/tests/knowledge_journey.rs).

The whole consumer MVP — registry, source corpus and persisted report, lifecycle, grants and
freeze, adoption, search, `recall_context`/`absorb` and the existing consumption calls — runs as
one journey after a cold reopen in
[`crates/mindcore-consumer-tests/tests/consumer_mvp.rs`](../crates/mindcore-consumer-tests/tests/consumer_mvp.rs).
`recall_context` runs after that journey's 513-row phase and packs the same admitted rows the page
walked, so the workflow shares the page's set without inheriting the bounded list's ceiling; the
Memory page and the Knowledge snapshot it planned over are revalidated together on release, and the
bounded `knowledge_list` keeps its own 512-row refusal.

## The Native Shell form

A Native Shell or TypeScript host reaches the same store in-process through `crates/mindcore-nshm`
— the only in-process TypeScript-host form — which registers one nshm specifier, `"mindcore"`. TSX imports only that specifier and compiles against
the declarations `nsh check` generates; the host chooses and owns both roots it names — the
authority database directory and, when staged writes need one, the durable journal directory.
`MindcoreClient.open` creates `<authorityRoot>/tenants/<tenant>/` (with any missing parents)
beneath the host's root; the nshm never creates `journalDir`, and it reads no ambient credential.
In Cargo terms `mindcore-nshm` has no default features and depends on `mindcore-runtime` with
`default-features = false, features = ["spoke"]`, so its default closure links no transport and no
reasoner leg; its optional `deliberation` feature forwards `mindcore-runtime/deliberation`.
Its current contract is
[`native-shell-module.md`](../.agents/specs/architecture/native-shell-module.md).

```tsx
import { MindcoreClient } from "mindcore";

const client = await MindcoreClient.open({
  authorityRoot: "/var/lib/my-host/authority",
  tenant: "tenant_one",
  principalId: "caller_one",
  journalDir: "/var/lib/my-host/journal",
});
const mind = await client.createMind({ displayName: "First" });
const handle = await client.openMind(mind.id);
console.log(handle.carrierEntryId);
await client.close();
```

Every fallible call rejects with a structured refusal; `MindcoreClient.parseRefusal` returns its
`code`, `message` and lossless `details` (the property is absent when the authority carried none),
or `null` for a throw that is not one. Calls on a disposed object are the one exception: Native
Shell's destructor contract makes them throw a `TypeError` instead, so `await client.close()` is
what releases the database for a deterministic reopen. `handle.info()` answers the Mind row
captured when the handle opened; `await client.getMind(mindId)` reads the current row. The module's
default closure is persistence-only: it links neither the reasoner-driven `deliberation` feature
nor the serving transport.

The default build is persistence-only and does not export `deliberate`. An application enables
`deliberate` by building `mindcore-nshm` with its `deliberation` Cargo feature and injecting Rust
providers through the Rust-only `MindcoreClient::set_providers(reasoner, policy, lens)` seam. That
method is never exported to TypeScript and only affects handles opened afterwards (`openMind` and
`openMindAs` snapshot the providers at open). With the feature on, TypeScript gets
`handle.deliberate({ target, evidence, timeoutMs })` and its `DeliberateInput`,
`DeliberateEvidenceInput`, `DeliberateOutcomeKind` and `DeliberateOutcomeView` declarations.
Without an injected reasoner, `deliberate` rejects with `INTERNAL_ERROR` and
`details.kind = "reasoner_unavailable"`.

`timeoutMs` (a positive millisecond budget; `0` rejects `INVALID_INPUT`) bounds the whole call and
is passed through to the workflow deadline without a fixed budget ceiling; only the engine's
overflow-safety limit (100 years) applies. On expiry the in-flight provider work is dropped, no
partial cognition record is written, and the call rejects with `code = "INTERNAL_ERROR"`,
`details.kind = "deadline_exceeded"` and `details.retry_class = "retryable"`. A successful call
resolves to `outcome` `"settled"` (with `record` and `mindStateVersion`), `"needs_review"` (with an
uncommitted `draft` when policy holds it) or `"no_change"`; the last two write nothing.

A handle also answers typed reads: `knowledgeGet`, `knowledgeListPage`, `cognitionRead`, `recall`,
`recallContext` and `recordsList`. Their cursors are opaque `string | null` values whose grammar
and bindings stay the authority's, so a malformed, foreign or moved cursor rejects `CURSOR_INVALID`;
open bags cross as `unknown`, so no stored field is dropped or reinterpreted at the boundary. Page
bounds are the authority's own, one per family: Memory reads take `recall.maxItems` and
`recordsList.limit` in `1..=100` — the memory adapter's `max_page_size` — while Knowledge reads
take `knowledgeListPage.limit` and the context pack's `knowledge.pageSize` in `1..=512`. A value
outside its own bound rejects `INVALID_INPUT`, and `0` is always outside. `knowledgeListPage` is
the paged path past the bounded list, and
`recallContext({ recall, maxTokens, knowledge?: { pageSize?, cursor? } })` is the context pack: its
`knowledge.cursor` continues a `knowledgeListPage`, and its plan's `pageSize` is the release's
Knowledge page step. `recordsList` defaults to the handle's own authenticated principal as the
subject.

Writes are explicit and keyed. `capture`, `review`, `absorb`, `adopt`, `knowledgePut`,
`knowledgePutCarrier` and `writeDocument` each require `idempotencyKey` — `1` to `128` bytes, no
control characters — and each answers a receipt: its `state` (`committed`, `incomplete`, `in_flight`,
`unknown` or `failed`), `replayed`, `requestDigest`, the per-target `outcomes` a document write
reports, and one `provenance` naming the principal, Mind, operation and artifact ids with the
committed revision and timestamps. The same key carrying the same request replays that receipt and
writes nothing (`replayed: true`); another request under the same key rejects `IDEMPOTENCY_CONFLICT`
with `details.reason = "REQUEST_DIGEST_MISMATCH"`. `writeReceipt({ operation, idempotencyKey,
requestDigest? })` reads one back under the handle's own principal and Mind — a key this principal
never used, or another principal's, answers `unknown` without disclosing the record or its digest —
and every receipt lookup re-reads the live grants, so a revoked grant refuses it too.

`adopt` copies one shared entry only when the client was opened with the host's own
`adoptionRoute: { scopeId, sourceCollection } | null`: `openMind` and `openMindAs` both bind it, the
request names the source entry and revision, and the route supplies the source scope, so no call
selects or overrides a source. A client opened without one keeps the fixed `NOT_AUTHORIZED`, and an
invalid or empty route is `INVALID_INPUT` before the authority root is touched.

`ensureSubject` provisions a subject, and `createMind` and `openMind` open the owner's handles.
`openMindAs(mindId, principalId)` opens a cell principal's own handle over the same store, with a
principal fixed at open and no caller switching: without a live grant it rejects `NOT_FOUND`, and
`issueGrant`, `listGrants` and `revokeGrant` administer the grants it depends on. No handle caches a
grant, so a revocation rejects the next call on an already-open cell handle with `NOT_AUTHORIZED`.

The headless fixture in
[`fixtures/native-shell-consumer/`](../fixtures/native-shell-consumer) is the consumer proof:
`nsh check` type-checks it against the generated declarations and `nsh test` runs it headless, and
`"mindcore"` is its only Mindcore import. It drives the complete deterministic journey: create and
open a Mind, `ensureSubject`, `capture` with its replay, `review`, `recall`, `knowledgePut` with its
replay and its digest conflict, 520 seeded rows walked exactly once through `knowledgeListPage` and
packed by `recallContext`, an ungranted `openMindAs` refusal, an issued grant, the cell handle's own
write and receipt, cross-principal `writeReceipt` answering `unknown` both ways, `listGrants`, a
revocation that rejects the already-open cell handle, and a `cognitionRead` that is `null`. The
page and plan bound refusals and a cursor outside the authority's grammar are in the same suite.
Both fixture commands resolve the Native Shell CLI and the crate versions the repository's
machine-owned manifests and CI workflow configure.

## Run the full story

The facade above is the product path. The workspace also asserts the whole record story — adoption,
doubt, evidence, a shared change, a reopen and the refusals — as a runnable example:

```sh
cargo run --locked -p mindcore-sqlite --example iteration_01
```

It prints and asserts the S1–S8 scenario: a candidate is heard and recall stays empty; the catalog
read is unchanged; a personal copy is anchored to the shared source at its revision; a belief with
`Unknown` truth and testimony as its basis is recorded; perception replaces doubt; the source moves
to revision 2 and the adopted copy stays at 1; reopening derives the same state; wrong-scope and
stale writes leave both scopes unchanged.

## Next

- [Concepts](concepts.md) — the record model behind these calls.
- [Serving a peer](serving.md) — reach the same store over SPOKE Connect with `mindcore-daemon`.
- [For agents](for-agents.md) — checks and repository conventions.
