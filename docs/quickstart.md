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

## Prerequisites

Install these tools before you start:

- A stable Rust toolchain that satisfies the edition declared in `Cargo.toml`. That manifest owns any future `rust-version` floor. This guide does not declare a separate floor.
- A C toolchain (`cc`) that the build can run. The workspace `sqlx` configuration enables bundled SQLite, so `libsqlite3-sys` compiles SQLite from vendored source. You do not need a system SQLite library.
- Node.js with `node:fs` support for the configuration helper below.
- The `sqlite3` CLI and `sqlx-cli`, only if you also run the repository checks.

## Run the example first

Run the documented example from a checkout of this repository:

```sh
cargo run --locked -p mindcore-runtime --example mind_facade
```

You should see the recalled record and the derived `MindState` printed to stdout. Its source is [`crates/mindcore-runtime/examples/mind_facade.rs`](../crates/mindcore-runtime/examples/mind_facade.rs). That example opens a bare store with `Mind::open`, which is enough for the record story it runs. Steps 1 and 2 build the tenant authority store and the authenticated, repository-bound handle that every later step reuses, including the source import and production runs in step 8. Step 7 needs a provider that the example does not construct.

## Add the dependency

Run these commands from your host crate so Cargo writes the manifest and dependency requirements stay machine-owned:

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

cargo add mindcore-runtime mindcore-base \
  --git https://github.com/42ch-dev/mindcore
cargo add spoke-operations@"$(workspace_dependency "$MIND_CORE_CHECKOUT/Cargo.toml" spoke-operations)" \
  spoke-schemas@"$(workspace_dependency "$MIND_CORE_CHECKOUT/Cargo.toml" spoke-schemas)"
cargo add tokio --features macros,rt-multi-thread
cargo add serde_json
```

Review what Cargo resolved in that checkout's `crates/mindcore-runtime/Cargo.toml` and `Cargo.lock`.

- The first `cargo add` command keeps the Mindcore family on one Git revision. Hosts that use `Mind::deliberate` or other facade methods need only `mindcore-runtime`. Add `mindcore-base` only for Step 6's low-level `mindcore_base::cognition::append_cognition_record` helper.
- The `workspace_dependency` helper reads the SPOKE requirements from the supplied checkout's `Cargo.toml`. That prevents `cargo add` from choosing a different cohort and keeps version pins out of this page.
- The Tokio flags enable runtime behavior that the example needs, not versions. `macros` supplies the entry-point macro, and `rt-multi-thread` supplies the executor. Cargo selects versions, not feature requirements.

By default, `mindcore-runtime` enables `spoke` and `deliberation`. Those features supply the `Mind` facade, the SPOKE protocol adapter, and the reasoner-driven settlement leg, with no transport. If your host needs a subset, disable default features and select one explicitly:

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

See [Cargo features](semver.md#cargo-features) for the full feature table and the `mindcore-sqlite`, `mindcore-spi`, and `mindcore-nshm` switches.

`MindStore::open` composes `HostServices::single_threaded()` and never looks up an async runtime. A host with its own executor supplies `HostServices` through `MindStore::open_with_services` or `with_host_services`, and every `Mind` opened over that store inherits them. `crates/mindcore-consumer-tests/tests/host_runtime.rs` drives a default-feature store on a bare poll loop without an async runtime. See [`mind-model.md`](../.agents/specs/architecture/mind-model.md) for the store host-services contract.

Do not mix registry and Git members of either the Mindcore family or the SPOKE cohort. Mixing them loads two copies of the same types.

- All six public crates publish together on crates.io for stable releases. Use matching published crates.io versions for stable builds, or pin the whole family to one Git revision when targeting unreleased or prerelease changes.
- The checkout's `Cargo.toml` owns the preparation version, and `Cargo.lock` owns the resolved revision. Read [Releasing](releasing.md) for the release authority.
- You do not need `mindcore-spi` directly unless your own code imports it. The `knowledge`, `spoke`, and `deliberation` layers are additive features of `mindcore-runtime`.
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
  - Ranking depends on the attached providers. Without an embedder, ranking uses deterministic CJK and ASCII lexical scoring (`mindcore_base::tokenize`) for both Memory and Knowledge. With an embedder and no reasoner, ranking uses embedding vectors and skips the rerank permutation. With both an embedder and a reasoner, the reasoner reranks the results.
  - Its knowledge slot does not use the bounded `knowledge_list`. A planning snapshot pins the caller's admitted Knowledge set as one digest covering the collection, the disclosure predicate, every admitted `(entry_id, revision)` pair in strict `entry_id ASC` order, and the covering `knowledge_read` grant revisions. The digest is the first 16 bytes of a BLAKE3 digest written as 32 lowercase hex characters.
  - Because the snapshot retains no entries, a caller without knowledge admission still receives a pack with an empty knowledge slot. Collections with more than 512 rows are packed through bounded keyset pages instead of hitting the `knowledge_list` ceiling.
  - Budgeting uses 50/50 bidirectional water-filling between Memory and Knowledge by default. Set `KnowledgeReadPlan.knowledge_reserve` to override the Knowledge byte reserve (clamped to `max_tokens`); unused bytes from either slot flow back to the other.
  - On release, `recall_context` re-reads the Memory page, streams the admitted Knowledge sequence in `1..=512`-row keyset pages, verifies the digest in strict `entry_id ASC` order, packs Knowledge entries ordered by `(score DESC, entry_id ASC)` when `query` is supplied (collection order otherwise), and returns the pack. It holds one page of decoded entries plus the budget's entries, so memory stays bounded by the page and the budget rather than the collection size.
  - `recall_context` runs the default plan, which starts at the first row with page size 512. `recall_context_with_plan` accepts a `KnowledgeReadPlan`. Its `page_size` must be in `1..=512`, or the call returns `InvalidInput`. Its `cursor` takes the opaque cursor returned by `knowledge_list_page`, so a page walk and a pack continue each other.
  - An invalid, foreign, or moved cursor returns `CursorInvalid`. A bare handle has no admitted viewpoint, so passing a cursor to it returns `NotAuthorized`.
  - Revalidation covers both slots. If the Memory page, an admitted Knowledge row, or a covering `knowledge_read` grant moved while providers ran, `recall_context` returns `RevisionConflict` instead of a partial or stale pack.
  - The registered cognition carrier (`minds.carrier_entry_id`) is excluded from the Knowledge slot on every path: its bytes never enter `KnowledgeSlot.entries` or `tokens_used`. The planning snapshot digest still folds every admitted live non-document row including the carrier, so a `knowledge_list_page` cursor continues a pack in both directions and `RevisionConflict` detection stays exact. Read the carrier through `knowledge_get(mind.carrier_entry_id(), None)` or `cognition_read`. See [Pinned knowledge in a context pack](../.agents/specs/architecture/facade.md#pinned-knowledge-in-a-context-pack).
- **`assemble_mind_frame`.** Assembles the unified `MindFrame` on an authenticated handle: `m1`/`m1_proc` hard rules, optional `cognition` (derived `MindState` JSON, absent without a current-view judgment), optional `fact_knowledge` (admitted non-carrier, non-spec Knowledge entries), `m2` ranked knowledge and memory, and optional `completeness_flags.retrieval_readiness` reporting `lexical`/`vector` channel readiness (`served` or `unavailable`) and the per-document `truncated` count. Empty optional fields serialize as absent on the wire. See [The handle](../.agents/specs/architecture/facade.md#the-handle).
- **`absorb`.** Runs one capture through the injected reasoner and optional lens, and returns `Settled`, `Pending`, or `Dropped` for each candidate.
  - Without a reasoner, every fresh candidate stays `Pending`. That decision is durable, so a later replay reports it.
  - `absorb` commits its capture before any provider or policy work runs. It guarantees a capture receipt, pending state, and replay rather than an engine deadline. If a provider stalls, the durable capture remains for replay.
  - On revalidation, `absorb` checks only the revisions cited by its decision and the admission and compare-and-swap state of its settlement. A change to an uncited record does not refuse it. If a cited record loses admission, `absorb` returns that admission refusal code.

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

## The Native Shell form

`crates/mindcore-nshm` is the only in-process TypeScript-host form. It registers one nshm specifier, `"mindcore"`. TSX imports only that specifier and compiles against the declarations that `nsh check` generates.

The host chooses and owns both roots. Those roots are the authority database directory and, when staged writes need one, the durable journal directory. In `mode: "read_write"` (the default), `MindcoreClient.open` creates `<authorityRoot>/tenants/<tenant>/` and any missing parents beneath the host's root. In `mode: "read_only"`, `MindcoreClient.open` runs strict zero-write containment without creating missing directories or files. In `mode: "auto"`, pre-open containment checks write nothing, and `TenantAuthorities::open_with_mode` adopts existing directories unchanged while creating missing `<authorityRoot>/tenants/<tenant>/` directories and the authority database when no other writer holds the companion lock; otherwise it falls back to `shared_sqlite` without creating or migrating. The nshm never creates `journalDir` and reads no ambient credential.

The `mode` option accepts `"read_write"`, `"read_only"`, or `"auto"`. `client.accessMode()` returns `"read_write"`, `"shared_sqlite"`, or `"read_only"`, gated by `writer_ready` so `"read_write"` is reported only after writer setup completes. `client.tryPromoteWriter()` attempts in-place promotion of a secondary client once the writer exits. The crate bundles its API compatibility manifest under `crates/mindcore-nshm/nsh-api/` (maintained with `nsh compat record` and checked by `nsh compat check`).

In Cargo, `mindcore-nshm` has no default features and depends on `mindcore-runtime` with `default-features = false, features = ["spoke"]`. Its default build links no transport and no reasoner leg. Its optional `deliberation` feature forwards `mindcore-runtime/deliberation`. Read [`native-shell-module.md`](../.agents/specs/architecture/native-shell-module.md) for the current contract.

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

- **Refusals and object lifecycle.** Every fallible call rejects with a structured refusal. `MindcoreClient.parseRefusal` returns `code`, `message`, and lossless `details`, omitting `details` when the authority returned none. It returns `null` for any other thrown error. Calls on a disposed object are the only exception. Native Shell's destructor contract throws a `TypeError` instead. `handle.info()` returns the Mind row captured when the handle opened, and `await client.getMind(mindId)` reads the current row.
- **Optional deliberation.** The default build is persistence-only. It links neither `deliberation` nor the serving transport, and it does not export `deliberate`. To enable `deliberate`, build `mindcore-nshm` with its `deliberation` Cargo feature and inject Rust providers through `MindcoreClient::set_providers(reasoner, policy, lens)`. That method is Rust-only and never exported to TypeScript. It affects only handles opened afterward, because `openMind` and `openMindAs` snapshot providers at open time. With the feature enabled, TypeScript exports `handle.deliberate({ target, evidence, timeoutMs })`, `DeliberateInput`, `DeliberateEvidenceInput`, `DeliberateOutcomeKind`, and `DeliberateOutcomeView`. Without an injected reasoner, `deliberate` rejects with `INTERNAL_ERROR` and `details.kind = "reasoner_unavailable"`.
- **Deadlines and outcomes.** `timeoutMs` is a positive millisecond budget. Passing `0` rejects with `INVALID_INPUT`. `timeoutMs` passes straight to the workflow deadline without a fixed ceiling. Only the engine overflow-safety limit of 100 years applies. On expiry, in-flight provider work is dropped, no partial cognition record is written, and the call rejects with `code = "INTERNAL_ERROR"`, `details.kind = "deadline_exceeded"`, and `details.retry_class = "retryable"`. A successful call resolves to `outcome`. The `"settled"` outcome carries `record` and `mindStateVersion`. The `"needs_review"` outcome carries an uncommitted `draft` when policy holds it. The `"no_change"` outcome carries neither. Neither `"needs_review"` nor `"no_change"` writes anything.
- **Typed reads and page bounds.** Handles expose `knowledgeGet`, `knowledgeListPage`, `cognitionRead`, `recall`, `recallContext`, `recordsList`, `listCandidates`, and `assembleMindFrame`. Cursors are opaque `string | null` values whose grammar and bindings stay owned by the authority. A malformed, foreign, or moved cursor rejects with `CURSOR_INVALID`. Open bags cross as `unknown`, so no stored field is dropped or reinterpreted at the boundary. Memory reads require `recall.maxItems` and `recordsList.limit` in `1..=100`, matching the memory adapter's `max_page_size`. Knowledge reads require `knowledgeListPage.limit` and `knowledge.pageSize` in `1..=512`. Any value outside its own bound, including `0`, rejects with `INVALID_INPUT`. `knowledgeListPage` pages past the bounded list. `recallContext({ recall, maxTokens, knowledge?: { pageSize?, cursor? }, knowledgeReserve? })` builds the context pack. Its `knowledge.cursor` continues a `knowledgeListPage`, `knowledge.pageSize` sets the Knowledge page step on release, and `knowledgeReserve` overrides the default 50/50 bidirectional water-filling byte reserve for Knowledge (clamped to `maxTokens`). `recordsList` defaults the subject to the handle's authenticated principal. `listCandidates` returns pending or consumed candidates under live `review` admission. `listRetiredKnowledge(limit, cursor?)` and `knowledgeHistory(entryId)` delegate to `Mind::knowledge_list_retired` and `Mind::knowledge_history_chain` and are available in every access mode, including `"read_only"` and `"shared_sqlite"`. `assembleMindFrame` assembles a deterministic `MindFrame` with typed `suppressedReasons`, projecting `cognition` (nullable), `facts` (the admitted `fact_knowledge` items), and `completenessFlags.retrievalReadiness`.
- **Keyed writes and receipts.** `capture`, `review`, `absorb`, `adopt`, `knowledgePut`, `knowledgePutCarrier`, `supersedeKnowledge`, `revokeKnowledge`, and `writeDocument` each require `idempotencyKey`, which must be 1 to 128 bytes long with no control characters. When `journalDir` is omitted on the client, `review`, `updateRecord`, and `deleteRecord` run publisher-less pure-SQLite settlement in both `"read_write"` and `"shared_sqlite"` modes (still gated by live `review` and `records_write` grants); configuring `journalDir` keeps two-phase projection `"read_write"`-only. `supersedeKnowledge` and `revokeKnowledge` require exclusive `"read_write"` mode. Each write returns a receipt containing `state` (which is `committed`, `incomplete`, `in_flight`, `unknown`, or `failed`), `replayed`, `requestDigest`, the per-target `outcomes` reported by document writes, and `provenance`. `provenance` names the principal, Mind, operation, artifact ids, committed revision, and timestamps. Repeating the same key with the same request replays the receipt without writing and sets `replayed` to `true`. Reusing the same key with another request rejects with `IDEMPOTENCY_CONFLICT` and `details.reason = "REQUEST_DIGEST_MISMATCH"`. `writeReceipt({ operation, idempotencyKey, requestDigest? })` reads a receipt back under the handle's own principal and Mind. A key that this principal never used, or another principal's key, returns `unknown` without disclosing the record or its digest. Every receipt lookup re-reads live grants, so a revoked grant refuses it.
- **Adoption and cell handles.** `adopt` copies one shared entry only when the client was opened with `adoptionRoute: { scopeId, sourceCollection } | null`. Both `openMind` and `openMindAs` bind that route. The request names the source entry and revision, and the route supplies the source scope, so no call selects or overrides a source. Without a route, `adopt` keeps the fixed `NOT_AUTHORIZED`. An invalid or empty route rejects with `INVALID_INPUT` before touching the authority root. `ensureSubject` provisions a subject, and `createMind` and `openMind` open the owner's handles. `openMindAs(mindId, principalId)` opens a cell principal's handle over the same store. Its principal is fixed at open time with no caller switching. Without a live grant, `openMindAs` rejects with `NOT_FOUND`. `issueGrant`, `listGrants`, and `revokeGrant` administer those grants. No handle caches a grant, so a revocation rejects the next call on an already-open cell handle with `NOT_AUTHORIZED`.

[`fixtures/native-shell-consumer/`](../fixtures/native-shell-consumer) is the headless consumer proof. `nsh check` type-checks it against the generated declarations, and `nsh test` runs it headless. Its only Mindcore import is `"mindcore"`. Both fixture commands resolve the Native Shell CLI and the crate versions configured in the repository's machine-owned manifests and CI workflow.

The fixture runs this deterministic journey:

- Create and open a Mind, then call `ensureSubject`.
- Call `capture` with replay, `review`, and `recall`.
- Call `knowledgePut` with replay and digest conflict.
- Walk 520 seeded rows once through `knowledgeListPage` and pack them with `recallContext`.
- Verify an ungranted `openMindAs` refusal, issue a grant, and run the cell handle's write and receipt.
- Verify cross-principal `writeReceipt` returns `unknown` both ways.
- Call `listGrants`, revoke the grant, and verify the already-open cell handle rejects the next call.
- Confirm `cognitionRead` returns `null`.
- Verify page and plan bound refusals and an out-of-grammar cursor.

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
