# Quick start with one Mind in process

In this tutorial, you start in an empty directory and build a Mind that captures a memory, settles it into a record, recalls it, writes one judgment, and reads the derived `MindState`. You operate the Mind through `mindcore_runtime::Mind`, the facade in `mindcore-runtime`. That facade is the in-process Rust form that a Rust host links into its own process.

[Four ways to reach one Mind](../README.md#four-ways-to-reach-one-mind) names the other three forms. They are the SPOKE peer, the in-process TSX form through `mindcore-nshm`, and the single-binary CLI and stdio MCP server through `mindcore-cli`. [Serve a peer](serving.md) covers the SPOKE peer form, and [The Native Shell form](#the-native-shell-form) covers the in-process TypeScript host form. [CLI and stdio MCP](cli-mcp.md) covers `mindcore`.

This tutorial is a guided path, not a complete API reference. Read [Concepts](concepts.md) for the record model. Read [`facade.md`](../.agents/specs/architecture/facade.md) for the full contract of the facade.

## What you will do

Complete these steps in order:

1. Create a Mind in a tenant authority database.
2. Open the authenticated handle and attach a journal publisher.
3. Capture a memory under a subject.
4. Review the pending candidate into a record.
5. Recall the settled record.
6. Write the cognition carrier and read the derived `MindState`.
7. Deliberate when your host supplies a reasoner.
8. Import source documents, run production ingest, and resume an interrupted run.
9. Drive the rest of the memory lifecycle for candidates, subjects, records, grants, and freeze.
10. Adopt shared knowledge, write a document, search documents, and page past 512 rows.
11. Precheck a write with Write Lint without persisting anything.
12. Append one cognition record under a revision fence and an idempotency key.
13. Backfill vectors and run semantic search with a serving embedder.

## Prerequisites

Install these tools before you start:

- A stable Rust toolchain that satisfies the edition declared in `Cargo.toml`. That manifest owns any future `rust-version` floor. This guide does not declare a separate floor.
- A C toolchain (`cc`) that the build can run. The workspace `sqlx` configuration enables bundled SQLite, so `libsqlite3-sys` compiles SQLite from vendored source. You do not need a system SQLite library.
- The `sqlite3` CLI and `sqlx-cli`, only if you also run the repository checks.

## Run the example first

Run the documented example from a checkout of this repository:

```sh
cargo run --locked -p mindcore-runtime --example mind_facade
```

You should see the recalled record and the derived `MindState` printed to stdout. Its source is [`crates/mindcore-runtime/examples/mind_facade.rs`](../crates/mindcore-runtime/examples/mind_facade.rs). That example opens a bare store with `Mind::open`, which is enough for the record story it runs. Steps 1 and 2 build the tenant authority store and the authenticated, repository-bound handle that every later step reuses, including the source import and production runs in step 8. Step 7 needs a provider that the example does not construct.

## Add the dependency

Run these commands from your host crate so Cargo writes the dependency requirements into its `Cargo.toml`:

```sh
cargo add mindcore-runtime mindcore-base spoke-operations spoke-schemas
cargo add tokio --features macros,rt-multi-thread
cargo add serde_json
```

Review the resolved requirements in your host crate's `Cargo.toml` and `Cargo.lock`.

- Hosts that use `Mind::deliberate` or other facade methods need only `mindcore-runtime` from the Mindcore family. Add `mindcore-base` only for Step 6's low-level `mindcore_base::cognition::append_cognition_record` helper.
- The tutorial snippets import `spoke_operations::SpokeResult` and `spoke_schemas::memory_candidates_review_request::Decision` directly, so the commands above also add `spoke-operations` and `spoke-schemas` from crates.io.
- The Tokio flags enable runtime behavior that the example needs, not versions. `macros` supplies the entry-point macro, and `rt-multi-thread` supplies the executor. Cargo selects versions, not feature requirements.

By default, `mindcore-runtime` enables `spoke` and `deliberation`. Those features supply the `Mind` facade, the SPOKE protocol adapter, and the reasoner-driven settlement leg, with no transport. If your host needs a subset, disable default features and select one explicitly:

```sh
# Document grammar, compiler and bare-Git store only; no SQLite and no SPOKE protocol adapter.
cargo add mindcore-runtime --no-default-features --features knowledge
# Facade and SPOKE protocol adapter; no transport and no reasoner-driven settlement leg.
cargo add mindcore-runtime --no-default-features --features spoke
# Connect serving surface; implies deliberation and spoke, enables mindcore-sqlite/serving,
# and adds spoke-connect with its remote adapter plus tokio-completion.
cargo add mindcore-runtime --no-default-features --features serving
```

See [Cargo features](semver.md#cargo-features) for the full feature table and the `mindcore-sqlite`, `mindcore-spi`, and `mindcore-nshm` switches.

`MindStore::open` composes `HostServices::single_threaded()` and never looks up an async runtime. A host with its own executor supplies `HostServices` through `MindStore::open_with_services` or `with_host_services`, and every `Mind` opened over that store inherits them. `crates/mindcore-consumer-tests/tests/host_runtime.rs` drives a default-feature store on a bare poll loop without an async runtime. See [`mind-model.md`](../.agents/specs/architecture/mind-model.md) for the store host-services contract.

Do not mix registry and Git members of either the Mindcore family or the SPOKE cohort. Mixing them loads two copies of the same types.

- Unreleased Git builds pin one Git revision for the whole Mindcore family and SPOKE cohort. Use matching published crates.io versions for stable builds.
- Your host crate's `Cargo.toml` owns the dependency requirements, and `Cargo.lock` owns the resolved versions. Read [Releasing](releasing.md) for the release authority.
- You do not need `mindcore-spi` directly unless your own code imports it. The `knowledge`, `spoke`, and `deliberation` layers are additive features of `mindcore-runtime`.
- Hosts that need OpenAI-compatible or local embeddings can add `mindcore-embed`. Its default features `http` and `local-discover` provide the HTTP client and opt-in loopback discovery, and the optional `local-embedded` feature adds the `LocalEmbedder` extension trait. No core crate depends on it. See [`crates/mindcore-embed/README.md`](../crates/mindcore-embed/README.md) for configuration and a Rust example.
- The complete runnable example remains [`crates/mindcore-runtime/examples/mind_facade.rs`](../crates/mindcore-runtime/examples/mind_facade.rs).

## 1. Create a Mind

Open the tenant authority root, activate the tenant, and call `minds::create`:

```rust
use std::sync::Arc;

use mindcore_runtime::minds::{self, CreateMind};
use mindcore_runtime::{
    activation, authority_database, CallerId, MindStore, TenantAuthorities, TenantRepos,
};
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

You should get `SpokeResult::Ok` with `created.id` set to the new Mind id. `minds::create` writes the space, the cognition carrier, the registry row, and the owner's default grant in one transaction. A refusal leaves no row. Passing `mind_id: None` asks the registry for a fresh id. A Mind's id equals its space id, so the registry row, the space, and the carrier cannot disagree. `CallerId` is the authenticated caller, and every later operation checks its live grants again.

## 2. Open the handle and give it a journal publisher

The host owns the journal root, and `journal_dir` refuses a missing directory. Create the journal root and sync its parent directory before you attach the publisher:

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

You should get an authenticated `Mind` handle with `journal_dir("journal")` attached. `Mind::open_authenticated` resolves the principal's tenant, requires `store` to be that tenant's authority database, and binds the tenant's repositories to the handle. The registry read runs under the principal's id, so a Mind that the caller cannot see returns `NotFound`.

`import_documents`, `start_ingest`, and `resume_ingest` require this authenticated composition. An ordinary `Mind::open` handle refuses them before it interprets the request. The handle does not cache or confer grants. A frozen Mind still opens, and every operation reads live state in its own transaction. The facade never invents a journal publisher, and `journal_dir` is the only publisher that `mindcore-runtime` provides.

## 3. Capture a memory

Before you write a memory, the subject that holds it must exist. Call `ensure_subject` with a caller-named subject id because the facade never invents one:

```rust
use mindcore_runtime::MemorySubjectsEnsureRequest;

let subject: MemorySubjectsEnsureRequest = serde_json::from_value(serde_json::json!({
    "space_id": created.id.as_str(),
    "subject_id": "subj_wren",
}))
.expect("an ensure request");
ok(mind.ensure_subject(&subject).await, "ensure subject");
```

Now capture one memory under that subject:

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

You should get a capture receipt with the new id in `result.candidate_ids[0]`. `capture` requires a caller-named subject and never uses a default. It stages a **pending candidate**. A pending candidate is not a record, and recall does not return it.

Every capture declares a provenance anchor under `extensions.mindcore`, typed by `provenance_kind` (the normative rules are in [`facade.md`](../.agents/specs/architecture/facade.md#typed-provenance-on-capture)):

- `document_span` (the default when `provenance_kind` is absent): a non-empty `source_id` plus an object `quote_span` with `{start, end}` or `{byte_start, byte_end}` coordinates and `start <= end`. The snippet above uses this form.
- `conversation_ref`: non-empty `conversation_id`, `turn_id`, and `message_id`; the stored anchor keeps `source_id` `conversation:<conversation_id>` with no file byte span.
- `manual_note`: non-empty `author_id` and `note`; the stored anchor keeps `source_id` `manual:<author_id>` with no file byte span.

`conversation_ref` and `manual_note` are attribution proof, not file anchors: naming `source_id`, `quote_span`, `start`, `end`, `byte_start`, or `byte_end` beside them is refused, so no byte span is fabricated.

## 4. Review the candidate

Review the pending candidate with a `promote` decision to settle it into a record:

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

You should get a settled receipt with the new record id in `result.record_ids[0]`. `review` returns a settled receipt instead of an intermediate stage because the handle runs staging, publication, and settlement together. `promote` retains one record, `fragment` retains several records, and `drop` retains none. When no `journal_dir` publisher is attached, `review`, `review_with_receipt`, `dismiss_candidate`, `update_record`, and `delete_record` settle fresh work in publisher-less pure-SQLite mode (`PublishMode::PureSqliteFresh`), permitted under both `ReadWrite` and `SharedSqlite` and still gated by the adapter's live grants (`review`/`records_write` for review, `records_write` for `update_record` and `delete_record`). `ReadOnly` still refuses `READ_ONLY_SECONDARY`, and unsettled receipts from a prior publisher-bound run still return `OUTCOME_UNCERTAIN`. With a publisher attached, two-phase projection stays `ReadWrite`-only (`READ_ONLY_SECONDARY` under `SharedSqlite`), and mixing publisher-less and publisher-bound settlement on one record projection hits the predecessor compare-and-swap check (see [Storage compatibility](storage-compatibility.md#read-only-mode-sharedsqlite-and-writer-promotion)). If publication fails, no record is stored and you can repeat the same idempotency key. If a failure happens after durable staging, `review` returns `OUTCOME_UNCERTAIN`. Repeat the same review call to settle it.

## 5. Recall the settled record

Recall the live record under `subj_wren`:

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

You should see a recall page containing the settled record from step 4. Recall reads live records only. `max_items` is required because every recall request that the facade sends is a valid wire request. `selection` uses the exact wire representation of the read-selection member.

## 6. Write the carrier and read the judgment

The cognition carrier is an ordinary knowledge entry. `knowledge_put_carrier` is its only validated write path, and it applies the carrier's rules on top of the `knowledge_put` gate. Always read the carrier entry id from `mind.carrier_entry_id()`. Never compose it yourself.

This step imports `mindcore_base::cognition::append_cognition_record`, which `mindcore-runtime` does not re-export. That helper is the only reason the `cargo add` command above includes `mindcore-base`.

Read the carrier, append one cognition record, and write it back with compare-and-swap:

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

You should get a write receipt for the updated carrier. Passing `Some(carrier_revision)` makes the write a compare-and-swap. If the stored row moved, the call returns `StoredRevisionStale` and leaves the row unchanged. The third argument is the required idempotency key. Repeating the same key with the same request replays the settled revision and receipt without writing again. Reusing the same key with different bytes returns `IDEMPOTENCY_CONFLICT`. Read [Cognition](concepts.md#cognition) for the carrier rules and derived state.

Now read the derived `MindState`:

```rust
let cognition = ok(mind.cognition_read().await, "cognition read")
    .expect("one record on the carrier is a judgment");
println!("{}", serde_json::to_string_pretty(&cognition.mind_state).expect("the state prints"));
```

You should see the JSON `MindState` printed from the carrier's current-view records. A fresh carrier returns `None` because a Mind without a judgment is a valid state, not an error. `MindState` is derived on every read and is never stored a second time.

`knowledge_list` sits on the same handle and is bounded. A collection with more than 512 live entries returns `COLLECTION_OVER_CAPACITY`. Step 10 shows `knowledge_list_page` for larger collections.

## 7. Deliberate when the host supplies a reasoner

`mind_facade` does not call `deliberate` because the example builds no providers. `deliberate` requires a host-supplied `Reasoner`. It takes a target and the evidence that may support the verdict, takes no subject, and stamps the Mind's id as the assessment context.

Attach your `Reasoner` and run `deliberate`:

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

You should get a deliberation outcome. Providers belong to the host, just as when serving a SPOKE peer. Without a reasoner, `deliberate` returns `InternalError` with `details.kind = "reasoner_unavailable"`. It settles only under a space-wide live `recall` grant, and an unsettled intent anywhere in the Mind withholds the commit.

Two other workflow operations share this handle and `MindProviders`:

- **`recall_context`.** Packs the Memory recall page and the Mind's knowledge into a `ContextPack` under a token budget.
  - Ranking depends only on read-pure capabilities: without an embedder, ranking uses deterministic CJK and ASCII lexical scoring (`mindcore_base::tokenize`) for both Memory and Knowledge; with an embedder whose serving identity matches stored vectors, ranking uses hybrid vector reciprocal-rank fusion. Under `P3` read purity, `recall_context` makes zero `Reasoner` calls and writes zero SQLite vector rows on every read path.
  - Its knowledge slot does not use the bounded `knowledge_list`. A planning snapshot pins the caller's admitted Knowledge set as one digest covering the collection, the disclosure predicate, every admitted `(entry_id, revision)` pair in strict `entry_id ASC` order, and the covering `knowledge_read` grant revisions. The digest is the first 16 bytes of a BLAKE3 digest written as 32 lowercase hex characters.
  - Because the snapshot retains no entries, a caller without knowledge admission still receives a pack with an empty knowledge slot. Collections with more than 512 rows are packed through bounded keyset pages instead of hitting the `knowledge_list` ceiling.
  - Budgeting uses 50/50 bidirectional water-filling between Memory and Knowledge by default. Set `KnowledgeReadPlan.knowledge_reserve` to override the Knowledge byte reserve (clamped to `max_tokens`); unused bytes from either slot flow back to the other.
  - On release, `recall_context` re-reads the Memory page under a rolled-back read transaction, streams the admitted Knowledge sequence in `1..=512`-row keyset pages, verifies the digest in strict `entry_id ASC` order, packs Knowledge entries ordered by `(score DESC, entry_id ASC)` when `query` is supplied (collection order otherwise), and returns the pack. It holds one page of decoded entries plus the budget's entries, so memory stays bounded by the page and the budget rather than the collection size.
  - `recall_context` runs the default plan, which starts at the first row with page size 512. `recall_context_with_plan` accepts a `KnowledgeReadPlan`. Its `page_size` must be in `1..=512`, or the call returns `InvalidInput`. Its `cursor` takes the opaque cursor returned by `knowledge_list_page`, so a page walk and a pack continue each other.
  - An invalid, foreign, or moved cursor returns `CursorInvalid`. A bare handle has no admitted viewpoint, so passing a cursor to it returns `NotAuthorized`.
  - Revalidation covers both slots. If the Memory page, an admitted Knowledge row, or a covering `knowledge_read` grant moved while providers ran, `recall_context` returns `RevisionConflict` instead of a partial or stale pack; it never warms caches or writes vectors on release.
  - The registered cognition carrier (`minds.carrier_entry_id`) is excluded from the Knowledge slot on every path: its bytes never enter `KnowledgeSlot.entries` or `tokens_used`. The planning snapshot digest still folds every admitted live non-document row including the carrier, so a `knowledge_list_page` cursor continues a pack in both directions and `RevisionConflict` detection stays exact. Read the carrier through `knowledge_get(mind.carrier_entry_id(), None)` or `cognition_read`. See [Pinned knowledge in a context pack](../.agents/specs/architecture/facade.md#pinned-knowledge-in-a-context-pack).
- **`assemble_mind_frame`.** Assembles the unified `MindFrame` on an authenticated handle: `m1`/`m1_proc` hard rules, optional `cognition` (derived `MindState` JSON, absent without a current-view judgment), optional `fact_knowledge` (admitted non-carrier, non-spec Knowledge entries), `m2` ranked knowledge and memory, and optional `completeness_flags.retrieval_readiness` reporting `lexical`/`vector` channel readiness (`served` or `unavailable`) and the per-document `truncated` count. Empty optional fields serialize as absent on the wire. See [The handle](../.agents/specs/architecture/facade.md#the-handle).
- **`absorb`.** Runs one capture through the injected reasoner and optional lens, and returns `Settled`, `Pending`, or `Dropped` for each candidate.
  - Without a reasoner, every fresh candidate stays `Pending`. That decision is durable, so a later replay reports it.
  - `absorb` commits its capture before any provider or policy work runs. It guarantees a capture receipt, pending state, and replay rather than an engine deadline. If a provider stalls, the durable capture remains for replay.
  - On revalidation, `absorb` checks only the revisions cited by its decision and the admission and compare-and-swap state of its settlement. A change to an uncited record does not refuse it. If a cited record loses admission, `absorb` returns that admission refusal code.
  - With no `PolicyHook` bound, the runtime's `BoundedAutoPolicy` settles every validated draft. Bind `HumanReviewPolicy` through `.policy_hook(...)` (Rust) or `settlementPolicy: "human_review"` (Native Shell) to hold candidates `Pending`.
  - Host `PromptExtension` modules travel in `MindProviders.prompt_extensions` (built with `with_prompt_extension` / `with_prompt_extensions`) and are appended after the built-in methodology modules, so a host can shape reasoner guidance without forking the prompt.
- **`absorb_pending`.** Sweeps and settles already-pending candidates for one subject through the injected reasoner. It takes `AbsorbPendingRequest { subject_id, context, max_candidates, idempotency_key, cursor, skip_escalated }` (`max_candidates` defaults to `32` and stays within `1..=256`; `cursor` is the opaque `next_cursor` a previous report answered, and `skip_escalated` skips pending candidates that already hold a durable escalation marker) and returns `AbsorbPendingReport { items, has_more, next_cursor }` (`next_cursor` is present when `has_more` is set); each `AbsorbPendingItem` carries the candidate id, its `AbsorbCandidateOutcome`, and an optional `AbsorbEscalation { candidate_id, rationale, cited_record_ids }`. Candidates are evaluated sequentially and each settles per candidate in its own write-boundary transaction, never one transaction across the sweep. It requires a bound `Reasoner`; without one the workflow refuses `reasoner_unavailable`. Without a journal publisher bound on the handle, `absorb_pending` runs pure-SQLite settlement under `ReadWrite` and `SharedSqlite`; `ReadOnly` refuses `READ_ONLY_SECONDARY`.
- **`consolidate`.** Explicitly consolidates one subject's stable Memory records into Knowledge and Cognition through the injected reasoner; reads stay pure. It takes `ConsolidateRequest { subject_id, context, max_records, target, idempotency_key, cursor }` (`max_records` in `1..=256`, `target` `ConsolidateTarget::{Knowledge, Cognition, Both}`, `cursor` the opaque `next_cursor` a previous report answered) and returns `ConsolidateReport { items, settled_knowledge_ids, superseded_knowledge_ids, settled_cognition_ids, escalations, has_more, replayed, next_cursor }` (`next_cursor` is present when `has_more` is set). Each cursor page requires a fresh `idempotency_key`: reusing a key with a different cursor refuses `IDEMPOTENCY_CONFLICT`. It requires a bound `Reasoner` (without one the workflow refuses `reasoner_unavailable`), writes only through the public `knowledge_put`, `knowledge_supersede`, and `cognition_append` boundaries under deterministic per-item keys (settling per item in separate transactions), defaults to `BoundedAutoPolicy` (bind `HumanReviewPolicy` to hold each write-producing item as `Escalated` with zero writes), and replays the recorded report with zero provider calls when the same key and request repeat; after a partial failure, a same-key retry replays an already-committed leg when the Reasoner output matches and fails closed `IDEMPOTENCY_CONFLICT` when it changed. Without a journal publisher, `ReadWrite` admits all targets while `SharedSqlite` admits only `ConsolidateTarget::Cognition` and refuses `Knowledge`/`Both` `READ_ONLY_SECONDARY`; `ReadOnly` refuses `READ_ONLY_SECONDARY` for every target.

```rust
use mindcore_runtime::{ConsolidateRequest, ConsolidateTarget};

let report = ok(
    mind.consolidate(&ConsolidateRequest {
        subject_id: "subj_project",
        context: None,
        max_records: 32,
        target: ConsolidateTarget::Both,
        idempotency_key: "consolidate-001",
        cursor: None,
    })
    .await,
    "consolidate",
);
```

On a composed CLI binary with an installed `Reasoner`, the same call is `mindcore consolidate --subject subj_project --max-records 32 --target both --idempotency-key consolidate-001 --json`; `--cursor <CURSOR>` continues from a previous report's `next_cursor` when `has_more` was set, with a fresh `--idempotency-key` for each page (reusing a key with another cursor refuses `IDEMPOTENCY_CONFLICT`). The default binary hides and refuses `consolidate`. See [Explicit cross-layer consolidation](../.agents/specs/architecture/facade.md#explicit-cross-layer-consolidation).

## 8. Import sources, produce a Mind, and resume an interrupted run

Source import and the run journal require the **authenticated composition** from steps 1 and 2. A bare `Mind::open` handle returns `NOT_AUTHORIZED` before it interprets the request. That handle already points at the tenant's authority database and binds the tenant's document store, so reuse it here.

The consumer tests [`crates/mindcore-consumer-tests/tests/source_ingest.rs`](../crates/mindcore-consumer-tests/tests/source_ingest.rs) and [`crates/mindcore-consumer-tests/tests/material_to_mind.rs`](../crates/mindcore-consumer-tests/tests/material_to_mind.rs) run this composition end to end.

A run settles accepted and revised claims through the memory and review paths, so attach the journal root before any run. If a handle binds providers without a publisher, it journals the run and then refuses before the first model call, leaving the journaled run unchanged. Bind the journal publisher as in step 2:

```rust
std::fs::create_dir_all("journal").expect("create the journal root");
std::fs::File::open(".")
    .and_then(|parent| parent.sync_all())
    .expect("sync the journal root's creation entry");
let mind = mind.with_journal_publisher(journal_dir("journal"));
```

Import is create-only. Each batch writes new ids, and `correction_round` changes the request identity instead of overwriting an occupied id. Import a source document batch:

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

Each committed source in the import result carries its pinned `(entry_id, version, commit, digest)` (`AdmittedDocument`), and `read_document(entry_id, version)` reads that pinned version's exact bytes back. Replaying an import requires resending the original `batch_id`, `correction_round`, and bytes, and changing any of those values requires an unused id.

You should get an import receipt in one of four states. Take the matching action for each state:

- **Committed.** Every source reads back at its pinned version. Continue to `start_ingest`.
- **Terminal incomplete.** The gate settled a receipt naming an unpublished target. Published documents stay, and the remaining targets do not exist. Replaying the same identity republishes nothing.
- **In-flight or uncertain.** A live attempt may still publish. Retry later under the same identity.
- **Committed but unreadable.** The receipt and the Git head exist, but the disclosure row does not, so `read_document` returns `NotFound`. Replay the exact original `batch_id`, `correction_round`, and bytes to attempt repair without republishing. That repair is best-effort. The replay returns the same `Committed` receipt even if writing the row fails again, so read the pinned versions back before continuing and stop if they stay unreadable.

Production runs the built-in `mindcore-source-memory-v1` methodology. Supply the extractor `Reasoner`, the reviewer `Reasoner`, and a `PolicyHook` chosen by `PolicyDescriptor` through `with_ingest_providers`:

```rust
// `providers` is the host's `IngestProviders`; its trait types are re-exported by
// `mindcore-runtime`. A handle without them refuses a run that still has work before any model
// call: a fresh start leaves the run it just journaled `declared` and unadvanced, and a resume
// leaves the run exactly as it was. A fully terminal run that never wrote its report is finalized
// from its journal without them, and an unsupported methodology is refused before any run row is
// written.
let mind = mind.with_ingest_providers(providers);
```

`start_ingest` requires one wholly committed receipt and binds the run to that receipt's complete, ordered committed outcomes. Start the run:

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

These invalid inputs fail before any row is written:

- A shortened or reordered projection of the receipt.
- A **terminal partial** import. You cannot seed a run from a subset of a receipt, and you cannot merge two imports into one run.
- An unsupported methodology.

You should get the journaled run with its persisted report. `start_ingest` extracts and reviews every chunk outside any storage transaction, then settles accepted and revised claims through the capture and review paths. The report accounts for every proposal with committed record ids, the reviewer's decision and reason, or the rejected, pending, or failed detail. A run reaches `completed` only when every chunk and proposal is terminal. Mixed or unresolved work produces `partial` or `failed`.

To continue an interrupted run, close and reopen the store, then call `resume_ingest(run_id)`. Completed extractor and reviewer checkpoints are revalidated and never called again. An uncertain settlement reuses its receipt identity, so no Memory is duplicated. Read the report with `ingest_status(run_id)`, and read the produced records through `recall` and record read. `cognition_read` reads the separate Knowledge carrier. Production does not project Memory into it.

## 9. Drive the rest of the memory lifecycle

Continue on the step 2 `mind`, the step 1 `created`, and the step 4 `record_id`. Step 8 reused that authenticated handle and added its ingest publisher and providers, so these calls share the same Mind and bindings.

Each call takes a SPOKE request DTO re-exported by `mindcore-runtime`. The handle forces its own id as `space_id`. If a request passes a `space_id` naming another Mind, the call returns `InvalidInput` before a transaction opens.

If you do not want to settle a capture, dismiss its pending candidate under its revision:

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

You should see the candidate consumed at revision 2. Repeating the same key replays the recorded receipt instead of consuming twice. `list_candidates` returns one page of candidates that the caller may review, including `pending` and `consumed` rows. `get_candidate` reads one candidate by id. Add `"status": "pending"` to the list request to return only candidates still waiting on a decision. A page holds at most the adapter's `max_page_size` rows. If the response includes `next_cursor`, pass it back as `cursor` with the same selection until `next_cursor` is absent, or you will leave pending work unreviewed.

Fence and unfence `subj_wren`, then read its state. A fence refuses the next write under that subject:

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

You should see the assertions pass and `get_subject` return the subject's status, revision, and fenced contexts. While fenced, the subject's write gate refuses every record mutation under it with `SubjectFenced`. Passing `unfence` with revision 2 restores `active`. Unfence before you run the record steps below.

Correct and tombstone `record_id`. The same handle creates, corrects, promotes, and tombstones records. Both `update_record` and `delete_record` require a live `records_write` grant covering the record's placement. A stale `expected_revision` returns `RevisionConflict`, and repeating an idempotency key replays the recorded receipt. Without a journal publisher bound on the handle, both settle in publisher-less pure-SQLite mode under `ReadWrite` and `SharedSqlite`; with a publisher bound they require exclusive `ReadWrite` (see [Storage compatibility](storage-compatibility.md#read-only-mode-sharedsqlite-and-writer-promotion)):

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

`delete_record` tombstones the row. Its content empties, the record leaves live lists, and the tombstone row remains. Without the subject's `admin` grant, each read path treats the tombstone differently:

- `get_record` returns `NotFound`, matching an unknown record id.
- A normal `list_records` omits the tombstone instead of refusing.
- Setting `include_tombstoned: true` refuses the whole request with `NotAuthorized`, because that flag requests rows outside the caller's admin grant.

With the subject's `admin` grant and matching `records_read` or `recall` coverage, `get_record` returns the tombstone and `include_tombstoned: true` lists it. A normal `list_records` still omits it, because only the explicit flag widens the selection. The other calls in this set are `create_record`, `get_record`, and `promote_record`. `promote_record` moves a record to a context scope.

Manage live sharing and space freeze with the same DTO pattern:

- `issue_grant`, `list_grants`, and `revoke_grant` manage grants. An admin caller sees every grant. Any other caller sees only its own grants. `list_grants` returns one page, so pass `next_cursor` back as `cursor` until it is absent.
- `revoke_grant` removes only the named grant. The next operation re-reads the caller's live grants and refuses only when no remaining grant covers it. A caller holding a second covering grant continues working on the open handle.
- `freeze` and `unfreeze` transition the space itself. After `freeze`, every open handle refuses the next fresh freeze-gated mutation. Reads, the adapter's maintenance allowlist (namely `unfreeze`, a grant revocation, and a committed replay), and already-authorized maintenance work remain available.

[`crates/mindcore-consumer-tests/tests/memory_lifecycle.rs`](../crates/mindcore-consumer-tests/tests/memory_lifecycle.rs) runs the full journey across a store reopen without touching anything beneath `mindcore-runtime`. [`crates/mindcore-consumer-tests/tests/quickstart_sequence.rs`](../crates/mindcore-consumer-tests/tests/quickstart_sequence.rs) runs this step's snippets in order in one scope.

## 10. Adopt shared knowledge, write a document, search, and page

Bind the adoption route when you build the handle. The route names the host's shared collection and the wire id recorded in every copy's anchor, never a destination. A handle without a route refuses every adoption with the fixed `NotAuthorized` before any read:

```rust
use mindcore_runtime::{AdoptionRoute, KnowledgeScope};

let mind = mind.with_adoption_route(AdoptionRoute {
    scope_id: "spc_shared".to_owned(),
    source: KnowledgeScope::new("shared"),
});
```

Seed the shared row `ke_shared` at revision 1 into the shared scope through the store's own carrier write. That row belongs to the shared scope, not to the Mind:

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

Adopt `ke_shared` into the opened Mind:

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

You should get the anchored copy in `adopted`. The request's source and destination must match the route's source and the opened Mind. Any other value returns the fixed `NotAuthorized` before admission runs, collapsing the direct port's `NotFound` for a mismatched source. In one transaction, the port admits the caller, resolves the destination, walks the retirement chain, and writes the anchored copy. Repeating the same `idempotency_key` replays the recorded adoption. A different key aimed at a copy that already exists returns `already_present` from the stored anchor.

Write one document with `write_document`, which uses the same single-put gate that import reaches. `SourceDocument` is already in scope from step 8, so this snippet uses a new document id. Create-only `write_document(None)` refuses an occupied id, and `spec.notes` belongs to step 8. The exact UTF-8 bytes travel in the canonical envelope, `req-1` is the idempotency key, and the response carries `extensions.mindcore.write_receipt`:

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

A written document is not a knowledge row. Neither `knowledge_list` nor `knowledge_list_page` returns it. Search the documents that the caller may read:

```rust
for hit in ok(mind.search("birch", 10).await, "search") {
    println!("{} {:.3}", hit.handle.document.entry_id, hit.score);
}
```

You should see `spec.knowledge-note` and its score printed. `search` re-authorizes every hit on live authority. A withheld document is omitted from ranking, so a query may return no hits. Losing the caller's own grant refuses the search call itself. A zero `limit` returns `InvalidInput` before any read.

When the handle carries a bound `Embedder` whose `identity()` is `Some`, `search` embeds the query text through `embed_batch` and ranks lexically plus by vector under that identity; without an embedder, without an identity, or when the embedder answers `EmbeddingsUnavailable`, it falls back to lexical ranking unchanged. When your host already holds a query embedding, call `search_with_vector(query, vector, limit)` with a `mindcore_runtime::VectorQuery` (carrying the vector and its `EmbeddingIdentity`) to rank under that explicit vector without calling the host embedder; a zero-dimension or mismatched-length identity, a non-finite component, or an all-zero vector returns `InvalidInput`. See [Admitted search and keyset pagination](../.agents/specs/architecture/facade.md#admitted-search-and-keyset-pagination).

Walk a collection past the bounded list's 512 live entries with `knowledge_list_page`. Pass `next_cursor` back as `cursor` until it is absent:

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

You should see each admitted entry id printed once. Keep these paging rules in mind:

- The 512-row bound on `knowledge_list` counts live rows before disclosure. Over that bound, `knowledge_list` returns `COLLECTION_OVER_CAPACITY` for every caller, and `knowledge_list_page` is the only path.
- `knowledge_list_page` returns the same rows as `knowledge_list`. A caller sees its own `owner-private` rows under its own viewpoint. Another principal's `owner-private` row, or any row with another disclosure value, stays absent from both.
- The cursor binds the Mind, its collection, the caller, the disclosure predicate, the collection snapshot, and the covering live grants. It never binds the handle that read the page, so a second handle opened on the same Mind and scope can continue it.
- A cursor returns `CursorInvalid` instead of restarting or skipping rows if you use it under another Mind, collection, or caller. It also returns `CursorInvalid` if a row, the predicate, a grant revision, or a covering grant's expiry changes the bound set.
- A page and a context pack continue each other. `next_cursor` is the exact value that `recall_context_with_plan` accepts as its plan's `cursor`. A pack returns no cursor because its Knowledge slot is budget-cut rather than paged.

To retire a live Knowledge entry, call `knowledge_supersede` (naming a live successor) or `knowledge_revoke` (without a successor). Both return `KnowledgeRetireOutcome`, enforce `expected_base_revision` when supplied, refuse registered carriers and reserved `spec.` document entries, and require exclusive `ReadWrite` ownership.

List retired entries and walk one entry's supersession history with the kernel-native in-process reads:

```rust
use std::num::NonZeroU32;

let retired = ok(
    mind.knowledge_list_retired(NonZeroU32::new(50).expect("page limit"), None)
        .await,
    "retired",
);
for entry in &retired.entries {
    println!("{} -> {:?}", entry.entry_id, entry.superseded_by);
}
let chain = ok(mind.knowledge_history_chain("ke_shared").await, "history");
println!(
    "{} nodes, cycle={}, truncated={}",
    chain.nodes.len(),
    chain.cycle,
    chain.truncated
);
```

You should see retired non-document rows and the lineage of one entry printed. `knowledge_list_retired` accepts a page limit in `1..=512` and an opaque `kr1.` cursor, orders rows by `entry_id ASC`, applies the same caller-scoped disclosure predicate as the live list, and never lists `spec` document rows. `knowledge_history_chain` follows reverse `superseded_by` links to predecessors and `superseded_by` links to successors (oldest first), carries retained revision checkpoints on each node, and stops at 32 edges with `cycle` or `truncated` set; a missing or hidden entry returns `KNOWLEDGE_ENTRY_NOT_FOUND`. Both require live `knowledge_read`, write nothing, and work under `ReadOnly` and `SharedSqlite`. They are in-process facade reads only: the SPOKE wire `HistoryPort` still refuses superseded or revoked rows as `NOT_FOUND` and exposes no retired-list or lineage operation. See [Retired rows and supersession history](../.agents/specs/architecture/facade.md#retired-rows-and-supersession-history).

Two consumer tests exercise the full journey after a cold reopen:

- [`crates/mindcore-consumer-tests/tests/knowledge_journey.rs`](../crates/mindcore-consumer-tests/tests/knowledge_journey.rs) runs the document write, 513 ordinary rows written through `knowledge_put`, search, the exact-once walk, cursor refusals, and a cold reopen. With the carrier and the adopted copy, that test holds 515 live rows.
- [`crates/mindcore-consumer-tests/tests/consumer_mvp.rs`](../crates/mindcore-consumer-tests/tests/consumer_mvp.rs) runs the registry, source corpus and persisted report, lifecycle, grants and freeze, adoption, search, `recall_context`, `absorb`, and the existing consumption calls. `recall_context` runs after the 513-row phase and packs the same admitted rows that the page walked. It shares the page's set without hitting the bounded list ceiling, and it revalidates the Memory page and Knowledge snapshot together on release while `knowledge_list` keeps its 512-row refusal.

## 11. Precheck a write with Write Lint

Write Lint runs automatically on external writes, and `Mind::lint_write` runs the same checks ahead of time without writing anything. Use it to validate a payload in a form UI, in an agent tool loop, or in a batch preflight. It needs no `Embedder` and no `Reasoner`, and it works on `ReadOnly` handles as well as writers.

Run a clean memory precheck and a document precheck that intentionally fails on placeholder text:

```rust
use mindcore_runtime::WriteLintRequest;

let text = "the north gate is shut after dusk";
let content = serde_json::json!({ "text": text });
let extensions = serde_json::json!({
    "mindcore": { "source_id": "docs/north-gate", "quote_span": { "start": 0, "end": text.len() } },
});
let clean = ok(
    mind.lint_write(WriteLintRequest::Memory {
        subject: "subj_wren".to_owned(),
        context: None,
        content,
        extensions: Some(extensions),
    })
    .await,
    "lint memory",
);
assert!(clean.ok && clean.violations.is_empty());

let dirty = ok(
    mind.lint_write(WriteLintRequest::Document { text: "TODO".to_owned() }).await,
    "lint document",
);
assert!(!dirty.ok);
assert_eq!(dirty.violations[0].rule, "placeholder_content");
for violation in &dirty.violations {
    println!("{} {}: {}", violation.rule, violation.field, violation.hint);
}
```

You should see the two `assert!` checks pass and one `placeholder_content` violation line printed. Note the shape of `Mind::lint_write` compared with a real write:

- Rule violations are data here: `lint_write` returns `SpokeResult::Ok(WriteLintReport { ok: false, violations })` rather than `SpokeResult::Reject`. Only structural or storage failures, such as an invalid cognition record shape or a database read error, return `Reject`.
- Nothing is persisted. Memory, Knowledge, and Document requests run pure rules (`mindcore_base::write_lint`). A `Cognition { record }` request opens a deferred SQLite transaction, checks every id in `basis.evidence` for existence in this Mind and live readability by the caller, and rolls the transaction back. A missing or unreadable evidence id produces the same `evidence_unavailable` violation, never a leak of why it could not be read.
- `WriteLintRequest::Knowledge` takes a typed `KnowledgeEntry` and `Cognition` takes a complete record `serde_json::Value`, not shorthand fields. Source documents (`Document`) have no `MAX_TEXT_BYTES` ceiling, and violation `message` strings never echo secrets.

The CLI exposes the same precheck as `mindcore lint-write` and `--dry-run`, and MCP exposes `mind_lint_write`. See [Concepts: Write Lint](concepts.md#write-lint) and [`facade.md`](../.agents/specs/architecture/facade.md#the-operations) for the rule list and normative contract.

## 12. Append one cognition record under a revision fence

Step 6 appended to the carrier by reading the whole `KnowledgeEntry`, rebuilding its cognition module with `append_cognition_record`, and calling `knowledge_put_carrier`. When you are adding one record to an existing carrier, `Mind::cognition_append` does that atomically in one `BEGIN IMMEDIATE` transaction with a live `knowledge_write` check, without you rewriting the carrier payload or binding a journal publisher.

The snippet builds a new record with the same shape as step 6, with its own `record_id`, `target_id`, and cited evidence, and cites the live Knowledge entry `ke_shared` that step 10 adopted into this Mind's collection. `holder` points at `mind.carrier_entry_id()`, and `view` stays `"current"`:

```rust
use mindcore_runtime::CognitionAppendRequest;

let carrier = ok(
    mind.knowledge_get(mind.carrier_entry_id(), None).await,
    "read carrier revision",
);
let expected_carrier_revision = carrier.revision.expect("a stored carrier has a revision");

let record = serde_json::json!({
    "kind": "belief",
    "order": 1,
    "record_id": "cog_north_gate_append",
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
        "target_id": "prop_north_gate_append",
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
        "evidence": [{ "kind": "knowledge_entry", "namespace": "mindcore", "id": "ke_shared" }],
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

let request = CognitionAppendRequest {
    record: record.clone(),
    expected_carrier_revision,
    idempotency_key: "cog-append-north-gate".to_owned(),
};
let appended = ok(mind.cognition_append(request.clone()).await, "cognition append");
assert_eq!(appended.carrier_revision, expected_carrier_revision + 1);
assert!(!appended.replayed);

let replayed = ok(mind.cognition_append(request).await, "replay cognition append");
assert!(replayed.replayed);
assert_eq!(replayed.record_id, appended.record_id);
println!(
    "{} seq={} at revision {}",
    appended.record_id, appended.append_seq, appended.carrier_revision
);
```

`CognitionAppendRequest` derives `Clone`, so `request.clone()` resends the exact same bytes for the replay. You should see all assertions pass and the replay return the same `record_id` with `replayed: true`. `cognition_read` now derives the appended record in its current-view `MindState` alongside step 6's record.

The order of checks inside `cognition_append` explains why the replay and evidence guarantees hold:

1. Live `knowledge_write` admission, key validation, and the idempotency receipt lookup under operation `cognition.append` run first. A same-key, same-request replay returns the persisted outcome before lint or evidence checks run, so a later revocation of cited evidence cannot break a committed replay. A different request under the same key returns `IDEMPOTENCY_CONFLICT`.
2. For fresh work, Write Lint runs before `validate_cognition_record`, and cited evidence must exist and be live-readable by the caller. Missing or unreadable evidence fails with `WRITE_LINT_FAILED` (`evidence_unavailable` in `details.violations`).
3. `append_cognition` enforces `expected_carrier_revision` against the stored carrier `revision` (a stale value refuses with `STORED_REVISION_STALE`) and checks that the record's `holder` is the carrier entry and `view` is `"current"`. It then inserts the row into `cognition_records`, advances `cognition_head_seq` and the outer carrier `revision`, and records the committed receipt. Any refusal rolls the whole transaction back.

Unlike `knowledge_put_carrier`, `cognition_append` triggers no post-commit vector auto-fill for Knowledge entries. It runs in `ReadWrite` and `SharedSqlite` (`ensure_sqlite_writable`) and refuses `ReadOnly` with `READ_ONLY_SECONDARY`. See [Concepts: Controlled append](concepts.md#controlled-append) and [`cognition-record-storage.md`](../.agents/specs/data/cognition-record-storage.md) for the normative storage contract.

## 13. Backfill vectors and run semantic search

Semantic retrieval needs an `Embedder` supplied by the host. `mindcore-runtime` ships the trait (`mindcore_runtime::Embedder`) and calls `identity()` plus `embed_batch(&self, texts: &[String])` on it. Mindcore supplies no model. For an OpenAI-compatible HTTP embedder you can build `HttpEmbedder` from `mindcore-embed` (whose `identity()` becomes `Some` once its dimension is configured or learned), or supply your own `Embedder` implementation. See [`mindcore-embed/README.md`](../crates/mindcore-embed/README.md) for `HttpEmbedder` configuration.

`Embedder` is an `Arc<dyn Embedder>` owned by your host. Attach it to a handle with `with_providers` and backfill vectors:

```rust
use mindcore_runtime::MindProviders;

// `embedder` is your host's `Arc<dyn Embedder>` whose `identity()` returns `Some(...)`.
let semantic_mind = mind.with_providers(MindProviders {
    embedder: Some(embedder),
    ..Default::default()
});

let report = ok(semantic_mind.reindex_vectors().await, "reindex vectors");
println!(
    "sections={} knowledge={} memory={} batches={}",
    report.document_sections, report.knowledge_entries,
    report.memory_records, report.batches,
);

for hit in ok(semantic_mind.search("silver birch bark", 10).await, "hybrid search") {
    println!("{} {:.4}", hit.handle.document.entry_id, hit.score);
}
```

You should see the backfill counts printed (non-zero for the documents, `ke_shared`, and live Memory records your caller can read when the embedder returns vectors) and then `spec.knowledge-note` or other matching document sections in the search output. `Mind::search` embeds the query text once outside any transaction and ranks under the embedder's exact identity, falling back to lexical ranking if the embedder reports `EmbeddingsUnavailable`.

What happens around those two calls matters for cache behavior:

- Reindex covers live, non-retired, non-`spec` Knowledge entries, index-ready projected document sections, and live non-tombstone, non-archived Memory records under live `knowledge_read` and `recall` grants. It embeds in batches of 32 outside transactions and commits only rows whose revision or section fingerprint is still current when the write transaction runs. Rows under other identities are left alone.
- New single-item writes with `semantic_mind` (`write_document`, `knowledge_put`, `create_record`, `update_record`, `review`) auto-fill their vectors after commit on a best-effort basis. A cache failure never rolls back the durable write. Batch `import_documents` does not auto-fill document vectors, so call `reindex_vectors` after imports or after attaching a new embedder.
- Without an embedder, or when `embedder.identity()` is `None`, `reindex_vectors` returns an all-zero report before any SQL or provider call (and before checking grants).

If you already hold a query vector and its `EmbeddingIdentity` (for example, returned by your host's own query pipeline), call `search_with_vector(query, vector_query, limit)` with a `mindcore_runtime::VectorQuery` (`{ vector: Vec<f32>, identity: EmbeddingIdentity }`) to rank without calling the host embedder. A zero dimension, mismatched vector length, non-finite component, or all-zero vector returns `InvalidInput`. See [`embedding-vector-store.md`](../.agents/specs/data/embedding-vector-store.md) and [Concepts: Semantic retrieval and vectors](concepts.md#semantic-retrieval-and-vectors) for identity hashing, freshness, and frame `retrieval_readiness` rules.

## The Native Shell form

`mindcore-nshm` is the only in-process TypeScript-host form. It registers one nshm specifier, `"mindcore"`. TSX imports only that specifier and compiles against the declarations that `nsh check` generates.

Add the module to a Native Shell host:

```sh
nsh add mindcore-nshm
```

Open a client, create a Mind, open its handle, and close the client:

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

You should see the carrier entry id logged, and `await client.close()` releases the database for a deterministic reopen.

- Optional semantic embeddings for TypeScript hosts come from `mindcore-embed-nshm`. Add it with `nsh add mindcore-embed-nshm` to register the `"mindcore-embed"` specifier, which exports `attach`, `embed`, `probe`, and `discoverLocal` with the same canonical `EmbeddingIdentity` as Rust consumers. See [`crates/mindcore-embed-nshm/README.md`](../crates/mindcore-embed-nshm/README.md) for `EmbedderConfig` fields and a TSX example.
- [`crates/mindcore-nshm/README.md`](../crates/mindcore-nshm/README.md) documents integration, open modes, exported API, and Cargo features.
- `OpenClientOptions` also accepts `settlementPolicy?: "bounded_auto" | "human_review"` (default `"bounded_auto"`; `"human_review"` installs `HumanReviewPolicy` so candidates stay pending) and `promptExtensions?: PromptExtensionInput[]` (`{ id, title, content, taskKinds? }`, appended as Layer 3 modules to every handle the client opens).
- [`fixtures/native-shell-consumer/`](../fixtures/native-shell-consumer) is the headless consumer fixture. Run `nsh check` and `nsh test` from that directory to type-check it against the generated declarations and run it headless.
- [`native-shell-module.md`](../.agents/specs/architecture/native-shell-module.md) is the normative module contract.

### MindHandle methods for retrieval, lint, and cognition append

All new TypeScript methods below are on `MindHandle` (the `handle` from `await client.openMind(...)` above), not on `MindcoreClient`. Their normative contracts are in [`native-shell-module.md`](../.agents/specs/architecture/native-shell-module.md).

- `handle.search(query: string, limit: number, vector?: FrameVectorQuery | null): Promise<SearchHitView[]>` works in `read_write`, `shared_sqlite`, and `read_only`. `limit` must be at least `1`, or the call rejects `INVALID_INPUT` with `details.reason: "SEARCH_LIMIT_INVALID"`.
  - With `vector` omitted or `null`, it calls `Mind::search`: a bound host embedder supplies the query vector, and ranking is lexical when no embedder is installed.
  - With an explicit `vector`, it calls `Mind::search_with_vector` and never calls the host embedder. Pass `{ vector: number[], identity: { providerId: string, modelId: string, modelVersion: string, dim: number } }` with finite vector components and non-empty identity strings, or the call rejects `INVALID_INPUT` with `details.reason: "VECTOR_QUERY_INVALID"`.
  - Each hit projects `{ collection, entryId, version, sectionId, spanStart, spanEnd, spanDigest, score }`.
- `handle.reindexVectors(): Promise<ReindexVectorsReportView>` returns `{ documentSections, knowledgeEntries, memoryRecords, batches }`. It requires writable SQLite: `read_write` and `shared_sqlite` run it, and `read_only` rejects with top-level code `INTERNAL_ERROR` and `details.reason: "READ_ONLY_SECONDARY"`. Without a host embedder carrying a serving identity it returns an all-zero report with zero SQL and zero provider calls.
- `handle.lintWrite(input: WriteLintInput): Promise<WriteLintReportView>` runs the read-only Write Lint precheck in every access mode. `kind` is `"memory"`, `"knowledge"`, `"cognition"`, or `"document"`. `knowledge` requires `entry` (a full `KnowledgeEntry` object), `cognition` requires `record` (a full cognition record), and `document` requires `text`. A missing required member rejects `INVALID_INPUT` with `details.reason: "WRITE_LINT_INPUT_INVALID"`. Unlike the CLI and MCP prechecks, a rule violation resolves the Promise with `{ ok: false, violations: [...] }` rather than throwing `WRITE_LINT_FAILED`. Only authority refusals (such as a cognition record that passes pure lint but fails shape validation) throw a rejection.
- `handle.cognitionAppend(input: CognitionAppendInput): Promise<CognitionAppendResultView>` appends one record through `Mind::cognition_append` in `read_write` and `shared_sqlite` and rejects `read_only` with top-level code `INTERNAL_ERROR` and `details.reason: "READ_ONLY_SECONDARY"`. It answers `{ recordId, carrierRevision, appendSeq, receipt, replayed }`. Write Lint failure rejects `INVALID_INPUT` with `details.code: "WRITE_LINT_FAILED"`, and secret values never appear in the error.

Run this TSX snippet on the `handle` from the example above before `await client.close()`:

```tsx
const lintReport = await handle.lintWrite({ kind: "document", text: "TODO" });
console.log(lintReport.ok, lintReport.violations[0]?.rule); // false, "placeholder_content"

// Replace with a Knowledge entry or memory record id that exists and is live-readable in this Mind.
const evidenceId = "ke_existing";
const record = {
  kind: "belief", order: 1, record_id: "cog_gate", view: "current",
  holder: { kind: "knowledge_entry", namespace: "mindcore", id: handle.carrierEntryId },
  target: {
    carrier: { kind: "knowledge_entry", namespace: "mindcore", id: handle.carrierEntryId },
    target_id: "prop_gate_shut", kind: "proposition",
  },
  assessor: { kind: "principal", namespace: "mindcore", id: "caller_one" },
  assessor_role: "holder_self_report",
  // Use evidence kind "memory_record" if evidenceId is a memory record id.
  basis: { kind: "evidence", evidence: [{ kind: "knowledge_entry", namespace: "mindcore", id: evidenceId }] },
  assessment_context: { context_id: "ctx_gate_review" },
  assessed_at: "2026-01-01T00:30:00Z", effective_at: "2026-01-01T00:30:00Z",
  q: { value: 0.8, assertion: "belief_attribution", method: "two_witness_reports", calibration: "uncalibrated" },
  extensions: {},
};
const precheck = await handle.lintWrite({ kind: "cognition", record });
console.log(precheck.ok, precheck.violations); // ok is false with evidence_unavailable until evidenceId exists
if (precheck.ok) {
  const carrier = await handle.knowledgeGet(handle.carrierEntryId, null);
  if (carrier.revision == null) throw new Error("carrier has no revision");
  const appended = await handle.cognitionAppend({
    record,
    expectedCarrierRevision: carrier.revision,
    idempotencyKey: "cog-append-1",
  });
  console.log(appended.recordId, appended.carrierRevision, appended.replayed);
}

const lexicalHits = await handle.search("north gate", 10);
for (const hit of lexicalHits) console.log(hit.entryId, hit.sectionId, hit.score);
```

For cognition records, `lintWrite` checks cited evidence. With the placeholder `evidenceId` above, `precheck.ok` is `false` with rule `evidence_unavailable` and `cognitionAppend` is skipped. Substitute a live Knowledge or memory record id in this Mind to run the append branch. Note that `cognitionAppend` and `reindexVectors` refuse a handle opened in `"read_only"` mode, so open the handle with `mode: "read_write"` (or `"auto"`) to run writes.

For TypeScript semantic retrieval, add `"mindcore-embed"` with `nsh add mindcore-embed-nshm` and use `attach` and `embed` from that module. Also call `reindexVectors()` on a writable handle opened after `attach` to populate the vector caches:

```tsx
import { attach, embed } from "mindcore-embed";
import type { EmbedderConfig } from "mindcore-embed";

// `config` is your EmbedderConfig. attach installs the embedder on the client before openMind.
declare const config: EmbedderConfig;
attach(client, config);

const semanticHandle = await client.openMind(mind.id);
await semanticHandle.reindexVectors();
const hits = await semanticHandle.search("birch", 10); // uses the attached host embedder

const queryVector = await embed(config, "birch"); // FrameVectorQueryView, or null on failure/disabled
if (queryVector) {
  const explicitHits = await semanticHandle.search("birch", 10, queryVector);
  console.log(explicitHits.length);
}
```

`embed(config, text)` returns a `FrameVectorQueryView` (`{ vector, identity }`) structurally compatible with `search`'s third argument, and returns `null` on failure or when semantic retrieval is disabled. From Rust, `MindcoreClient::set_embedder` and `MindcoreClient::set_providers` (both available without Cargo features and never exported to JavaScript) set providers on the client. Handles opened afterward pick them up, while already-open handles keep their original providers. The `deliberation` Cargo feature adds `deliberate`, `deliberateStep`, `deliberateAnswer`, and their deliberation DTOs.

### The pull-based Reasoner bridge

A TypeScript host without a Rust-injected `Reasoner` can drive reasoner workflows by pulling model calls from the handle. The default `mindcore-nshm` build (no Cargo features) already includes the absorb, absorb-pending, and consolidation bridges. It is not a persistence-only module:

```ts
absorbStep(input: AbsorbWriteRequest): Promise<AbsorbStep>
absorbAnswer(input: AbsorbAnswerInput): Promise<AbsorbStep>
absorbPendingStep(input: AbsorbPendingInput): Promise<AbsorbPendingStep>
absorbPendingAnswer(input: AbsorbAnswerInput): Promise<AbsorbPendingStep>
consolidateStep(input: ConsolidateInput): Promise<ConsolidateStep>
consolidateAnswer(input: ConsolidateAnswerInput): Promise<ConsolidateStep>
// Available only when mindcore-nshm is built with features = ["deliberation"]:
deliberateStep(input: DeliberateInput): Promise<DeliberateStep>
deliberateAnswer(input: DeliberateAnswerInput): Promise<DeliberateStep>
```

Each step result has `kind: "needs" | "finished"`. A `"needs"` step carries `request: { callId, taskKind, systemPrompt, userPayload, outputSchema }`. The `taskKind` is `"absorb"` for both absorb workflows, `"consolidate"` for consolidation, and `"deliberate"` for deliberation; `promptExtensions` `taskKinds` accepts `"consolidate"` like every other `CognitiveTaskKind`. Your host sends those fields to its model, then passes the model's JSON verdict to the matching `*Answer` call. A `"finished"` step carries either `result` on success or `error` (a `MindcoreRefusal` with `code`, `message`, and optional `details`). Alongside the bridge methods, the default build also enables `handle.consolidate(input)`, `handle.listEscalations()`, and `handle.dismissEscalation(escalationId)`; the `deliberation` feature adds `handle.deliberate(input)` and the feature's `deliberate` DTOs.

Drive an absorb run in a loop until it finishes:

```tsx
let step = await handle.absorbStep({
  idempotencyKey: "absorb-gate-1",
  subject: "subj_project",
  text: "the north gate is shut after dusk",
  extensions: {
    mindcore: { source_id: "docs/north-gate", quote_span: { start: 0, end: 33 } },
  },
});

// hostReasoner: your host's model call. It receives taskKind, systemPrompt, userPayload,
// and outputSchema and returns a JSON value matching outputSchema.
declare const hostReasoner: (request: {
  taskKind: string; systemPrompt: string; userPayload: string; outputSchema: unknown;
}) => Promise<unknown>;

while (step.kind === "needs" && step.request) {
  const { callId, taskKind, systemPrompt, userPayload, outputSchema } = step.request;
  const verdict = await hostReasoner({ taskKind, systemPrompt, userPayload, outputSchema });
  step = await handle.absorbAnswer({ callId, verdict });
}

if (step.error) {
  console.error(step.error.code, step.error.message);
} else {
  console.log(step.result?.outcomes, step.result?.receipt);
}
```

Keep these bridge rules in mind:

- `step` calls require an exclusive `"read_write"` writer handle (`writable_writer`), and a handle runs one active bridged absorb, absorb-pending, consolidation, or deliberate run at a time. Starting a second run before the first finishes rejects `INVALID_INPUT` with `details.reason: "REASONER_RUN_IN_PROGRESS"`.
- `absorbPendingStep` / `absorbPendingAnswer` drive `Mind::absorb_pending` the same way and finish with an `AbsorbPendingReportView` (`{ items, hasMore, nextCursor? }`, each item carrying `candidateId`, `outcome`, and optional `escalation: { candidateId, rationale, citedRecordIds }`). `AbsorbPendingInput` accepts optional `cursor` (the opaque `nextCursor` a previous report answered) and `skipEscalated`; `handle.absorbPending(input)` calls `Mind::absorb_pending` directly when a Rust `Reasoner` is bound; without one it rejects with `code: "INTERNAL_ERROR"` and `details.kind: "reasoner_unavailable"`.
- `consolidateStep` / `consolidateAnswer` drive `Mind::consolidate` the same way and finish with a `ConsolidateReportView` (`{ items, settledKnowledgeIds, supersededKnowledgeIds, settledCognitionIds, escalations, hasMore, replayed, nextCursor? }`). `ConsolidateInput` accepts optional `target` (`"knowledge" | "cognition" | "both"`, default `"both"`), `maxRecords` (`1..=256`), and `cursor`; each cursor page requires a fresh `idempotencyKey` (reusing a key with another cursor refuses `IDEMPOTENCY_CONFLICT`); `handle.consolidate(input)` calls `Mind::consolidate` directly when a Rust `Reasoner` is bound. Under a publisher-less `"shared_sqlite"` handle `target: "cognition"` succeeds while `"knowledge"` and `"both"` reject with `details.reason: "READ_ONLY_SECONDARY"`.
- `handle.listEscalations()` returns the Mind's durable escalation markers as `MindEscalationView[]` (each carrying `escalationId`, `kind`, `subjectId`, optional `candidateId`/`candidateRevision`, `rationale`, `citedIds`, and optional `proposedDraft`), and `handle.dismissEscalation(escalationId)` dismisses one marker; dismissal requires a live unrestricted space `review` or `admin` grant, dismissing an absent or already-dismissed marker rejects `NOT_FOUND`, and `"read_only"` rejects with `READ_ONLY_SECONDARY`. With `deliberation`, `DeliberateInput` accepts optional `idempotencyKey` and replays the recorded outcome with zero additional provider calls.
- Workflow and authority failures inside the run (and cancellation) resolve the Promise as `kind: "finished"` with `error` rather than rejecting it. Open and handle misuse before the run starts can still reject.
- Answer the exact pending `callId` with the matching `*Answer` method. With no pending call, an answer rejects `INVALID_INPUT` with `details.reason: "NO_PENDING_REASONER_CALL"`; with a different pending call it rejects with `details.reason: "REASONER_CALL_MISMATCH"`; an `*Answer` call whose active run has another workflow kind rejects with `details.reason: "REASONER_RUN_MISMATCH"` without settling or disturbing the run, whose pending call stays answerable by its matching method.
- Closing or dropping the handle or client, or dropping a host driver future while it is still running, cancels the run and wakes waiters with `INTERNAL_ERROR`, `details.reason: "REASONER_CANCELLED"`, and `details.retry_class: "terminal"`. For a `deliberateStep` run, reaching the deadline from its `timeoutMs` budget finishes the run with `INTERNAL_ERROR`, `details.kind: "deadline_exceeded"`, and `details.retry_class: "retryable"`. Neither leaves a caller hanging. After `close()`, bridge calls reject `INVALID_INPUT` with `details.reason: "HANDLE_CLOSED"`. Read [`native-shell-module.md`](../.agents/specs/architecture/native-shell-module.md#the-pull-based-reasoner-bridge) for the exact timeout and drop contract.

## Run the full story

The facade above is the product path. The workspace also verifies the full record story as a runnable example covering adoption, doubt, evidence, a shared change, a reopen, and refusals:

```sh
cargo run --locked -p mindcore-sqlite --example iteration_01
```

You should see scenarios S1 through S8 pass:

- A candidate is heard, and recall stays empty.
- The catalog read is unchanged.
- A personal copy is anchored to the shared source at its revision.
- A belief with `Unknown` truth and testimony as its basis is recorded.
- Perception replaces doubt.
- The source moves to revision 2, and the adopted copy stays at revision 1.
- Reopening derives the same state.
- Wrong-scope and stale writes leave both scopes unchanged.

## Next

Read these guides next:

- [Concepts](concepts.md) explains the record model behind these calls.
- [Serve a peer](serving.md) shows how to reach the same store over SPOKE Connect with `mindcore-daemon`.
- [For agents](for-agents.md) lists repository checks and conventions.
