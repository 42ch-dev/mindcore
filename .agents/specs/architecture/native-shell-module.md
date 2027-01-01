# Architecture: the typed Native Shell module

## Scope

`crates/mindcore-nshm` and `fixtures/native-shell-consumer`: the public, in-process Native Shell
module — the only in-process TypeScript-host form — through which a TypeScript application links
`mindcore-runtime` and operates a Mind, and the
headless fixture that compiles and drives it. The module registers one `"mindcore"` specifier and
exports one owning client and the independent Mind handles it opens — the client and handle
lifetimes, structured refusals, opaque paged reads, the context pack, the keyed write methods with
their uniform receipt and provenance, grant administration, and the host-owned roots they run
against.

It leaves out everything the module merely projects: the Rust facade's semantics
(`facade.md`), the validated document write entry and its receipt decider
(`knowledge-write-entry.md`), the served Connect surface (`serving-seam.md`) and the sidecar daemon
(`daemon-kernel.md`).

### Non-goals

- **No second facade and no second write path.** Every export calls an existing `Mind` operation or
  an existing runtime helper; the module declares no wire shape and opens no transaction of its
  own beyond the runtime calls it composes.
- **No transport and no serving surface.** The module opens no listener, links neither
  `spoke-connect` nor `libp2p`, and its manifest defines no `serving` feature.
- **No default deliberation or TypeScript provider injection.** The `deliberation` Cargo feature
  is opt-in (`default = []`). Provider injection is a Rust-only `MindcoreClient` method and is
  never exported to TypeScript.
- **No global registry and no ambient state.** No process-wide client table, no ambient
  `data_dir()`, no credential read, and no creation of the host's journal root.
- **No application in this crate.** The desktop/viewer application lives separately in
  `apps/mind-viewer/`; `fixtures/native-shell-consumer` is a headless consumer proof, not a UI.
- **No parallel scoped frame/view export.** `assemble_frame` (raw JSON) and the `knowledge_view*`
  surface stay on the facade and SPOKE forms; the module exposes only the typed
  `assembleMindFrame` method on `MindHandle` and adds no compatibility methods for `knowledge_view*`.
- **Half-promoted authority read-only fallback (`I-000503`).** `TenantRepos::with_writer_ready`
  gates write paths while promotion runs so a half-promoted `FrameComposition` falls back to
  read-only without poisoning `read_only.views`.

## Current state

### The registration entry

`crates/mindcore-nshm/src/lib.rs` holds the single entry Native Shell requires at crate root:

```rust
#[native_module("mindcore")]
fn native(registry: &mut Registry) {
    registry.class::<MindcoreClient>().class::<MindHandle>();
}
```

Native Shell generates `pub fn registry() -> Registry` for Rust-side declaration tests. There is no
`#[module]` wrapper, no second specifier and no `[package.metadata.nsh]` section.

### The client

`MindcoreClient.open(options: OpenClientOptions)` validates every option before touching the
filesystem — non-empty control-free `authorityRoot` and `principalId`, a valid `tenant` token, a
non-empty `journalDir` when one is given, `mode?: OpenModeKind | null` (`"read_write" |
"read_only" | "auto"`, default `"read_write"`; unsupported strings are rejected by the `nsh-core`
prop-enum binding boundary and at compile time by TypeScript), `settlementPolicy?:
SettlementPolicyKind | null`, and `promptExtensions?: PromptExtensionInput[] | null` — then checks
containment before any open, lock, checkpoint or migration. For `"read_write"`, it validates and creates
`<authorityRoot>/tenants/<tenant>/`; for `"read_only"` and `"auto"`, it runs
`validate_read_only_containment` so a missing root or tenant directory is never materialized ahead
of `TenantAuthorities::open_with_mode` (zero-write containment). It opens the tenant authority once
and shares that single connection with `MindStore::from_tenant`, binding the served repository set
over one shared `HostServices`. When the effective mode is `"read_only"`, it opens bare-Git
knowledge through `repos.for_tenant_read_only` (`ReadOnlyStore::open_read_only`, zero Git writes)
and skips `activation::activate`. It never creates the journal root.

`settlementPolicy` is `"bounded_auto"` (the default when omitted: the policy hook stays unset and
the runtime's `BoundedAutoPolicy` settles validated candidates autonomously) or `"human_review"`
(the client installs `HumanReviewPolicy` as its policy hook so candidates stay `Pending`). Each
`promptExtensions` entry is a Layer 3 `PromptExtensionInput` (`{ id, title, content, taskKinds? }`,
with `CognitiveTaskKind` wire names `"absorb"`, `"consolidate"`, `"deliberate"`, `"rerank"`,
`"route"`, `"ingest_extract"`, and `"ingest_review"`; an absent `taskKinds` applies to every task
kind) and is
appended through `MindProviders::with_prompt_extensions` after the built-in methodology modules, so
every handle opened from the client inherits the same policy hook and prompt extensions.

`accessMode()` returns the client's effective mode (`"read_write"`, `"shared_sqlite"` or
`"read_only"`), gated on `writer_ready` when SQLite holds `AccessMode::ReadWrite`: if SQLite is
`ReadWrite` before bare-Git open or `activation::activate` succeeds, `accessMode()` reports
`"shared_sqlite"` rather than `"read_write"` so callers observe the truthful effective capability
while exclusive writes stay refused with `READ_ONLY_SECONDARY`. `OpenModeKind::Auto` (`"auto"`)
attempts `"read_write"` first and falls back to `"shared_sqlite"` when another process (or
in-process owner) holds exclusive writer ownership. `tryPromoteWriter()` attempts to promote a
`"read_only"` or `"shared_sqlite"` secondary client to `"read_write"` in place: when already
writable (`writer_ready` and `AccessMode::ReadWrite`) it resolves `"read_write"` immediately;
otherwise it delegates to `repos.try_promote_writer(&tenant)` and runs `activation::activate` on
success before flipping `writer_ready` to `true`. If `activation::activate` fails after SQLite
promotion, `writer_ready` remains `false` and `accessMode()` continues reporting `"shared_sqlite"`.
If another process still holds the companion writer lock, it rejects with `STORE_WRITER_LOCKED`
(`retry_class: "retryable"`) and leaves the client usable in its prior mode.

In `"shared_sqlite"` mode, `MindHandle` gates writes fail-closed:

- Single-transaction pure SQLite atomic writes — `ensureSubject`, `capture`, `issueGrant` and
  `revokeGrant`, `reindexVectors` and `cognitionAppend`, `dismissEscalation`, plus `review`,
  `updateRecord`, `deleteRecord`, `absorbPending` and `consolidate` when `journalDir` is omitted
  (still gated by live `review`, `records_write`, `knowledge_write`, `recall` or admin grants as
  applicable) — run through `sqlite_writable_live` / `sqlite_writable_writer` / `settle_writer`
  and succeed in both `"read_write"` and `"shared_sqlite"`, refusing only `"read_only"` with
  `READ_ONLY_SECONDARY`. `absorbPending` evaluates candidates sequentially and settles per
  candidate in its own write-boundary transaction, never one transaction across the sweep.
  `consolidate` enforces the runtime target-specific guard: a publisher-less `"shared_sqlite"`
  handle admits `target: "cognition"` and refuses `"knowledge"` and `"both"` with
  `READ_ONLY_SECONDARY` before any provider call, matching `cognitionAppend` versus the exclusive
  `knowledgePut`/`supersedeKnowledge` boundaries.
- All other mutating methods — including `review`, `updateRecord`, `deleteRecord` and
  `absorbPending` when `journalDir` is configured (2-phase projection), `consolidate` with
  `"knowledge"`/`"both"` or with `journalDir` configured, bare-Git and multi-step operations
  (`absorb`, `adopt`, `knowledgePut`, `knowledgePutCarrier`, `supersedeKnowledge`,
  `revokeKnowledge`, `writeDocument`, `createMind`), the bridged `absorbStep` /
  `absorbPendingStep` / `consolidateStep` / `deliberateStep` entry points, `deliberate` (feature
  `deliberation`), and `freeze`/`unfreeze` — stay `"read_write"`-only and refuse with
  `READ_ONLY_SECONDARY` (`retry_class: "retryable"`) until `tryPromoteWriter()` succeeds.
- `writeReceipt` serves persisted terminal receipts directly with zero writes; unsettled intent
  walks remain `"read_write"`-only. `listEscalations` is a read available in every mode.

In-process ownership is unified across `MindStore` and `TenantDb` via `OwnerRegistry`: a
conflicting open against the same canonical authority database refuses with `STORE_ALREADY_OPEN`,
while read-only opens share safely. The client carries one fixed authenticated principal;
`principalId`, `tenant` and `isClosed` are getters, and every other exported member is a method.

`close()` is asynchronous, idempotent and concurrent-safe: it marks the client closed, awaits both
connection releases (tenant authority and store), and only then drops them, so a resolved `close`
means the file claim is gone and a cold reopen in the same process succeeds. A failed close keeps
the state, so a retry awaits the release it never saw rather than answering success over a live
worker. `dispose()`/`[Symbol.dispose]()` are the module's synchronous destructors: they drop the
Rust value immediately and only request the same release, so a host that must reopen from its next
statement awaits `close()` first. A disposed instance refuses every borrow with
`TypeError: <Class> is disposed`; a closed-but-live client refuses with `INVALID_INPUT`
(`HANDLE_CLOSED`).

`OpenClientOptions.adoptionRoute` (`{ scopeId, sourceCollection } | null`) is the host-owned
adoption source. When configured, both `openMind` and `openMindAs` bind it to the handle they open;
when absent, `adopt` answers its fixed `NOT_AUTHORIZED`. An invalid or empty route is
`INVALID_INPUT` before any authority directory is created, and the module never selects a source
collection itself.

### The handles

`createMind` and `getMind` answer `MindInfo`, and `listMinds` answers a `MindInfo` array;
`openMind(mindId)` and `openMindAs(mindId, principalId)` answer a `MindHandle`. Each handle holds
its own `Mind` reference and its parent client's closed flag, with
`mindId`, `principalId`, `carrierEntryId` and `isClosed` as getters. `info()` answers the row
snapshot taken when the handle opened; `getMind` is the current row.

`close()` on a handle is synchronous and idempotent: it drops only that handle's Mind reference and
never the shared connection, so siblings and the client stay operational, and later business calls
on it refuse `INVALID_INPUT` (`HANDLE_CLOSED`).

`openMindAs(mindId, principalId)` opens a cell principal's own handle over the same store through
the facade's authenticated open: the principal is validated non-empty and fixed at open, no
existing handle's principal changes, live grants are checked at open (no grant → `NOT_FOUND`), and
no grant is cached, so a live revocation refuses the next call on an already-open handle.

### The read surface

```ts
knowledgeGet(entryId: string, revision?: number | null): Promise<KnowledgeEntryView>
knowledgeListPage(options: KnowledgeListPageOptions): Promise<KnowledgeEntryPageView>
listRetiredKnowledge(limit: number, cursor?: string | null): Promise<KnowledgeRetiredPageView>
knowledgeHistory(entryId: string): Promise<KnowledgeHistoryChainView>
cognitionRead(): Promise<CognitionView | null>
recall(input: RecallInput): Promise<MemoryRecallPageView>
recordsList(input: RecordsListInput): Promise<MemoryRecordsPageView>
listCandidates(input: CandidatesListInput): Promise<MemoryCandidatesPageView>
recallContext(input: RecallContextInput): Promise<ContextPackView>
assembleMindFrame(input: AssembleMindFrameInput): Promise<MindFrameView>
search(query: string, limit: number, vector?: FrameVectorQuery | null): Promise<SearchHitView[]>
lintWrite(input: WriteLintInput): Promise<WriteLintReportView>
```

- `KnowledgeListPageOptions` is `{ limit: number; cursor?: string | null }`; `limit` is `1..=512`.
  `KnowledgeEntryPageView` is `{ entries: KnowledgeEntryView[]; nextCursor?: string | null }`.
- `listRetiredKnowledge(limit, cursor?)` delegates to `Mind::knowledge_list_retired` with the same
  `1..=512` bound and opaque `kr1.` cursor grammar as `knowledgeListPage`; a cursor bound to another
  Mind, caller, predicate or moved retired snapshot answers `CURSOR_INVALID`. It returns
  `KnowledgeRetiredPageView` (`{ entries: KnowledgeRetiredEntryView[]; nextCursor?: string | null }`),
  each row carrying `entryId`, `revision`, optional `supersededBy`, optional `revokedAt` and the
  retired `entry` as a `KnowledgeEntryView`. It is a read-only operation available in every access
  mode, including `"read_only"` and `"shared_sqlite"`.
- `knowledgeHistory(entryId)` delegates to `Mind::knowledge_history_chain` and returns
  `KnowledgeHistoryChainView` (`{ entryId, nodes: KnowledgeHistoryNodeView[], cycle, truncated }`),
  ordered oldest predecessor first. Each node carries `entryId`, `revision`, optional
  `supersededBy`, optional `revokedAt`, its `entry` as a `KnowledgeEntryView` and `revisions`: the
  retained revision checkpoints in ascending order. At most 32 edges are followed; a repeated id
  stops the walk with `cycle: true` and a walk stopped at the edge bound with another edge
  remaining answers `truncated: true`. A missing or hidden entry answers
  `KNOWLEDGE_ENTRY_NOT_FOUND`, and the read works in every access mode, including `"read_only"` and
  `"shared_sqlite"`.
- `RecallInput` carries `subject`, `selection`, `maxItems` (`1..=100`), optional `maxBytes`,
  `query` and `cursor`; `RecordsListInput` carries optional `subjectId`, `profileSubject`, `scope`,
  `includeTombstoned`, `limit` (`1..=100`) and `cursor`. An absent `subjectId` names the handle's
  own principal, and an absent `scope` lists every record that subject holds.
- `CandidatesListInput` carries optional `subjectId`, `profileSubject`, `status`
  (`CandidateStatusKind`: `"pending" | "consumed"`), `limit` (`1..=100`) and `cursor`. It delegates
  to `Mind::list_candidates`, checks live `review` grants over the subject and each candidate's
  placement, works in `"read_only"` and `"shared_sqlite"` modes, and returns
  `MemoryCandidatesPageView` (`{ candidates: MemoryCandidateView[]; nextCursor?: string | null }`).
  Each `MemoryCandidateView` projects typed core fields (`candidateId`, `spaceId`, `subjectId`,
  `status`, `revision`, `contentDigest`, `occurredAt`, `expiresAt`, `createdAt`) and keeps open
  SPOKE bags (`captureScope`, `classification`, `provenance`, `proposed`, `consumedBy`,
  `extensions`) untouched as `unknown`.
- `AssembleMindFrameInput` carries `recall` (`RecallInput`), `counterpartyId`, `sceneCtx`,
  `retrieval` (`FrameRetrievalInput`: `{ text, query?, k, perDocumentCap }`), `budget`, optional
  `minReserve`, explicit RFC 3339 `now`, optional `hostExt` and optional `watermark`. The handle
  binds `mindId` and `collection`, omits caller `visible` so the authenticated snapshot supplies
  admission, delegates to `Mind::assemble_frame` (which runs `assemble_mind_frame` through the
  handle's authenticated `FrameComposition`), and works in `"read_only"` and `"shared_sqlite"`
  modes. `MindFrameView` projects `m0`, `m1` (`FrameRuleView[]`), `m1Proc` (`FrameProcedureView[]`
  with pinned `FrameProcedureHandleView`), `m2` (source-tagged provenance items untouched), `mDelta`,
  `modHints`, `completenessFlags` (`FrameCompletenessFlagsView` with `FrameTokenMeterView`),
  `watermark` (opaque round-trip snapshot object) and `hostExtKeys`. `MindFrameView` also carries
  `cognition` (the derived cognition carrier wire value, `null` when the authority omitted it),
  `facts` (the admitted `fact_knowledge` items untouched, `[]` when absent) and
  `completenessFlags.retrievalReadiness` (`RetrievalReadinessView | null` with
  `{ lexical, vector, truncated }`, where `ChannelReadinessKind` is `"served" | "unavailable"`);
  absent optional wire members decode as `null` or `[]` so older or omitted frames stay readable.
- `RecallContextInput` is `{ recall: RecallInput; maxTokens: number; knowledge?: KnowledgeReadPlan
  | null; knowledgeReserve?: number | null }`, and `KnowledgeReadPlan` is `{ pageSize?: number |
  null; cursor?: string | null }` with `pageSize` in `1..=512` (default `512`). When both memory
  and Knowledge are present, `knowledgeReserve` guarantees up to that byte reserve (clamped to
  `maxTokens`) to Knowledge before bidirectional water-filling; omitting it uses a 50/50 split
  (`floor(maxTokens / 2)`), and unused Knowledge bytes flow back to ranked Memory records.
  `ContextPackView` carries the packed `records`, `knowledge` and `tokensUsed`.
- `KnowledgeEntryView` and `MemoryRecordView` project the typed core fields and keep the open SPOKE
  bags as `unknown`, so no field is dropped. `KnowledgeEntryView` carries `body`, `modules`,
  `extensions`, `sourceAnchor` and `adoptionAnchor`; `MemoryRecordView` carries `scope`, `content`,
  `provenance`, `tombstone` and `extensions`. `CognitionView`, returned by `cognitionRead`, is the
  view that carries `mindState`.
- `search` delegates to `Mind::search_with_vector` when `vector` is supplied and to `Mind::search`
  when it is omitted (the latter uses the host embedder's query vector when installed and lexical
  ranking alone otherwise); a supplied `vector` carries its own query embedding and exact serving
  identity without calling the host embedder. It uses `Self::live`, so it runs in `"read_write"`,
  `"shared_sqlite"` and `"read_only"`. `limit` must be at least `1` or the call refuses
  `INVALID_INPUT` with `details.reason: "SEARCH_LIMIT_INVALID"`. An explicit `FrameVectorQuery`
  (`{ vector, identity }` with `identity` a `FrameEmbeddingIdentity`) must carry finite vector
  numbers and non-empty `providerId`, `modelId` and `modelVersion` strings or it refuses
  `INVALID_INPUT` with `details.reason: "VECTOR_QUERY_INVALID"`. Each `SearchHitView` projects
  `SearchHit.handle` (`DocumentRef` collection and `entry_id`, `version`, `section` as `sectionId`,
  UTF-8 byte span `spanStart` inclusive / `spanEnd` exclusive, `spanDigest`) plus `score`; runtime
  `SpokeReject` refusals cross unchanged through `resolve` / `reject_to_js_error`.
- `lintWrite` is a read-only Write Lint precheck over `WriteLintInput` that writes nothing and runs
  in every access mode (`Self::live`). `WriteLintInput` is `#[prop(exact)]` and carries `kind`
  (`WriteLintKind`: `"memory" | "knowledge" | "cognition" | "document"`) plus optional `subject`,
  `context`, `content`, `extensions`, `entry`, `record` and `text`. A `"knowledge"` lint requires
  `entry` and decodes it as a `KnowledgeEntry`; a `"cognition"` lint requires `record`; a
  `"document"` lint requires `text` (a missing required member refuses `INVALID_INPUT` with
  `details.reason: "WRITE_LINT_INPUT_INVALID"`, and an undecodable `entry` refuses `INVALID_INPUT`
  with `details.reason: "REQUEST_INVALID"`); a `"memory"` lint defaults an omitted `subject` to `""`
  and `content` to `null`. It returns `WriteLintReportView { ok, violations }` whose
  `WriteLintViolationView` rows carry `{ rule, field, message, hint }` sorted by `(field, rule)`
  with secret values never echoed in `message`; a clean request answers `ok: true` and `[]`.
  Authority lint refusals (such as a malformed cognition shape) cross through `resolve` unchanged.

### The vector backfill surface

```ts
reindexVectors(): Promise<ReindexVectorsReportView>
```

`reindexVectors()` delegates to `Mind::reindex_vectors` and returns
`ReindexVectorsReportView { documentSections, knowledgeEntries, memoryRecords, batches }`: the
counts of document sections, live Knowledge entries and live Memory records embedded under the
serving identity, and the provider batch calls made. It uses `sqlite_writable_live`, so it runs in
`"read_write"` and `"shared_sqlite"` and refuses `"read_only"` with `READ_ONLY_SECONDARY`. Without a
host embedder carrying a serving identity it is a zero-SQL, zero-provider no-op that answers all-zero
counts.

Cursors cross the boundary only as opaque `string | null`; no cursor field or parser is exported.
The `kp1.` Knowledge codec and the Memory codec stay in the storage and provider crates, and a
cursor bound to another Mind, another caller, another predicate or a moved snapshot answers
`CURSOR_INVALID` rather than restarting or skipping. Knowledge paging, the pinned snapshot and the
bounded pack are the facade's contract, not this module's: `facade.md` owns the `kp1.` binding, the
snapshot digest, the three-phase pack and the `REVISION_CONFLICT` revalidation. The module only
enforces its own page bounds and forwards the refusals.

### The write surface

`ensureSubject` is an unkeyed, naturally idempotent subject-provisioning transition and answers no
`WriteReceipt`. The keyed writes — `capture`, `review`, `absorb`, `adopt`, `knowledgePut`,
`knowledgePutCarrier`, `supersedeKnowledge`, `revokeKnowledge`, `writeDocument` and
`cognitionAppend` — require an `idempotencyKey` (control-free bounded bytes) and answer the
operation's result beside one uniform `WriteReceipt`.

```ts
capture(input: CaptureWriteRequest): Promise<CaptureWriteResult>            // { candidateIds, classified, receipt }
review(input: ReviewWriteRequest): Promise<ReviewWriteResult>               // { outcome, recordIds, receipt }
absorb(input: AbsorbWriteRequest): Promise<AbsorbWriteResult>               // { outcomes, receipt }
absorbPending(input: AbsorbPendingInput): Promise<AbsorbPendingReportView>  // { items, hasMore, nextCursor? }
consolidate(input: ConsolidateInput): Promise<ConsolidateReportView>        // { items, settledKnowledgeIds, supersededKnowledgeIds, settledCognitionIds, escalations, hasMore, replayed, nextCursor? }
adopt(input: AdoptWriteRequest): Promise<AdoptWriteResult>                  // { outcome, entry, receipt }
knowledgePut(input: KnowledgePutWriteRequest): Promise<KnowledgePutWriteResult>        // { entry, receipt }
knowledgePutCarrier(input: KnowledgePutCarrierWriteRequest): Promise<KnowledgePutWriteResult>
supersedeKnowledge(input: KnowledgeSupersedeWriteRequest): Promise<KnowledgeRetireWriteResult> // { entryId, revision, supersededBy?, receipt, replayed }
revokeKnowledge(input: KnowledgeRevokeWriteRequest): Promise<KnowledgeRetireWriteResult>       // { entryId, revision, supersededBy?, receipt, replayed }
updateRecord(input: UpdateRecordWriteRequest): Promise<UpdateRecordWriteResult>               // { recordId, revision, receipt }
deleteRecord(input: DeleteRecordWriteRequest): Promise<DeleteRecordWriteResult>               // { recordId, tombstoned, receipt }
writeDocument(input: DocumentWriteRequest): Promise<KnowledgePutWriteResult>
cognitionAppend(input: CognitionAppendInput): Promise<CognitionAppendResultView> // { recordId, carrierRevision, appendSeq, receipt, replayed }
writeReceipt(query: WriteReceiptQuery): Promise<WriteReceipt>
issueGrant(input: GrantIssueInput): Promise<GrantIssueResult>
listGrants(input?: GrantsListInput): Promise<GrantsListResult>
revokeGrant(input: GrantRevokeInput): Promise<GrantRevokeResult>
listEscalations(): Promise<MindEscalationView[]>
dismissEscalation(escalationId: string): Promise<MindEscalationView>
```

`absorbPending` sweeps and settles already-pending candidates for one subject through
`Mind::absorb_pending` with the Rust reasoner provider bound to handles opened from this client;
without one it refuses `reasoner_unavailable`. `AbsorbPendingInput` (`#[prop(exact)]`) is
`{ idempotencyKey, subject, context?, maxCandidates?, cursor?, skipEscalated? }`: `idempotencyKey`
is a control-free bounded caller key, `context` scopes the sweep when supplied, `maxCandidates`
defaults to `32` and must be `1..=256` (`INVALID_INPUT` with
`details.reason: "MAX_CANDIDATES_INVALID"` otherwise), `cursor` is the opaque `nextCursor` a
previous report answered, and `skipEscalated` skips pending candidates that already hold a durable
escalation marker. Each candidate settles per candidate in its own write-boundary transaction, never
one transaction across the sweep. It answers `AbsorbPendingReportView { items, hasMore, nextCursor? }`
(`nextCursor` present only when `hasMore` is set), where each `AbsorbPendingItemView` is
`{ candidateId, outcome, escalation? }`, `outcome` is the projected `AbsorbCandidateView`, and
`escalation` is an `AbsorbEscalationView { candidateId, rationale, citedRecordIds }` recorded when
the reasoner escalates the candidate. It uses `settle_writer`, so it runs in `"read_write"` and
pure-SQLite `"shared_sqlite"` when `journalDir` is omitted, and refuses `"read_only"` or a
journal-bound `"shared_sqlite"` with `READ_ONLY_SECONDARY`.

`consolidate(input: ConsolidateInput): Promise<ConsolidateReportView>` accepts
`{ idempotencyKey, subject, context?, maxRecords?, target?, cursor? }` and delegates to
`Mind::consolidate`. `maxRecords` is `1` to `256` (default `32`), `target` is
`ConsolidateTargetKind` (`"knowledge"`, `"cognition"`, or `"both"`, default `"both"`), and `cursor`
is the opaque `nextCursor` a previous report answered. The report carries `items`
(`ConsolidateItemOutcomeView` rows whose `kind` is `"knowledge_distilled"`,
`"knowledge_superseded"`, `"cognition_appended"`, `"escalated"`, or `"no_change"`, with optional
`entryId`, `supersededEntryId`, `recordId`, `escalation` and cited-id arrays),
`settledKnowledgeIds`, `supersededKnowledgeIds`, `settledCognitionIds`, `escalations`
(`ConsolidateEscalationView`: `rationale`, `citedIds`, optional `proposedAction` and
`proposedDraft`), `hasMore`, `replayed`, and `nextCursor` when `hasMore` is set. It uses
`settle_writer` and lets the runtime target guard decide admission: a publisher-less
`"shared_sqlite"` handle settles `"cognition"` and refuses `"knowledge"`/`"both"` with
`READ_ONLY_SECONDARY` (the guard runs before any provider), and `"read_only"` refuses every target
the same way. A repeated key with the same request replays the recorded report with zero provider
calls and zero writes; the same key with a different request refuses `IDEMPOTENCY_CONFLICT`.
Without a bound reasoner provider it refuses `INTERNAL_ERROR` with `details.kind =
"reasoner_unavailable"`.

`listEscalations(): Promise<MindEscalationView[]>` lists the Mind's durable escalation markers that
are not dismissed, in marker order; `dismissEscalation(escalationId: string):
Promise<MindEscalationView>` marks one marker dismissed and answers it, refusing `NOT_FOUND` for an
absent or already dismissed marker and hiding markers of fenced subjects. Each `MindEscalationView`
carries `escalationId`, `kind`, `subjectId`, optional `candidateId` and `candidateRevision`,
`rationale`, `citedIds`, and optional `proposedDraft`. Both delegate to the runtime. `listEscalations`
is a read available in every mode; `dismissEscalation` writes pure SQLite through
`sqlite_writable_live` and refuses `"read_only"` with `READ_ONLY_SECONDARY`.

`WriteReceipt` carries `receiptId`, `idempotencyKey`, optional `requestDigest`, `state`
(`committed | incomplete | in_flight | unknown | failed`), `replayed`, one `WriteProvenance` and the
per-target `outcomes`; `failure` is populated only for a `failed` receipt read back from the store.
`WriteProvenance` names the principal, the Mind, the operation, the artifact ids, the committed
revision and the authority timestamps. The receipts themselves are the facade's and the document
gate's (`facade.md`, `knowledge-write-entry.md`); this module projects both stores into one shape,
so a caller reads the same members whichever store holds the row.

Replay and conflict follow the keyed write contract: the same key with the same rendered request
replays one record and its original receipt (`replayed: true`), the same key with another request
refuses `IDEMPOTENCY_CONFLICT` (`REQUEST_DIGEST_MISMATCH`), a commit failure is never reported as
`committed`, and no hidden retry is added. `writeReceipt` resolves a key only under the handle's own
principal and Mind; another principal reads `unknown` and learns neither existence nor digest.

`updateRecord` (`{ idempotencyKey, recordId, expectedRevision, content }`) and `deleteRecord`
(`{ idempotencyKey, recordId, expectedRevision, reason? }`) delegate to `Mind::update_record` and
`Mind::delete_record` with the handle's Mind forced as the space. Both require the caller key and
an explicit `expectedRevision`; a moved revision refuses `REVISION_CONFLICT`, an already-tombstoned
record refuses `INVALID_STATUS_TRANSITION`, a reused key with another payload refuses
`IDEMPOTENCY_CONFLICT`, and the live `records_write` grant covering the record's placement is
enforced by the authority. `updateRecord` answers `UpdateRecordWriteResult` (`{ recordId, revision,
receipt }`) and `deleteRecord` answers `DeleteRecordWriteResult` (`{ recordId, tombstoned, receipt }`);
the receipt is `RecordWriteReceipt` carrying the committed receipt fields the authority actually
answers (`receiptId`, `idempotencyKey`, `requestDigest`, `operation`, `state`, `principalId`,
`mindId`, `createdAt`, `completedAt`) — no `replayed` flag is invented because the underlying
record-mutation response does not carry one. Both follow the Option 2a gate: `"read_write"` is
always permitted, pure-SQLite `"shared_sqlite"` is permitted when `journalDir` is omitted, a
journal-bound `"shared_sqlite"` and `"read_only"` refuse `READ_ONLY_SECONDARY`.

`knowledgePut` and `knowledgePutCarrier` run the validated Knowledge gate with the key as the
gate's request identity and answer a `KnowledgePutOutcome`-shaped entry plus receipt; a `spec`-typed
entry or a `spec.`-prefixed id is refused there rather than written as a raw row, and document bytes
go through `writeDocument`, which reaches the document write entry. `supersedeKnowledge` and
`revokeKnowledge` delegate to `Mind::knowledge_supersede` and `Mind::knowledge_revoke` under live
`knowledge_write` admission and exclusive `"read_write"` mode, answering
`KnowledgeRetireWriteResult` (`{ entryId, revision, supersededBy?, receipt, replayed }`) with
`WriteOperationKind` `"knowledge.supersede"` / `"knowledge.revoke"`, refusing registered carriers,
reserved `spec.` document entries, stale base revisions (`STORED_REVISION_STALE`) and mismatched
idempotency digests (`IDEMPOTENCY_CONFLICT`). Retired entries disappear from `knowledgeListPage`,
`recallContext` and `assembleMindFrame`.

`cognitionAppend(input)` delegates to `Mind::cognition_append` through `sqlite_writable_writer`
(succeeding in `"read_write"` and `"shared_sqlite"`, refusing `"read_only"` with
`READ_ONLY_SECONDARY`). `CognitionAppendInput` (`{ record, expectedCarrierRevision, idempotencyKey }`,
`#[prop(exact)]`) appends the validated `record` (a JSON value whose identity and holder the
authority checks) to the Mind's cognition carrier under live `knowledge_write` admission, Write
Lint, cited-evidence existence and the `expectedCarrierRevision` fence in one transaction; any
refusal leaves the store unchanged. It answers `CognitionAppendResultView`
(`{ recordId, carrierRevision, appendSeq, receipt, replayed }`). The receipt is filed in
`memory_receipts` under `WriteOperationKind::CognitionAppend` (`"cognition.append"`) through
`memory_receipt`, with `published_result` mapping the stored receipt `result`'s `record_id` into
`provenance.artifactIds` and `carrier_revision` into `provenance.committedRevision`. The same
`idempotencyKey` with the same request replays the persisted outcome with `replayed: true`; the
same key with a different request refuses `IDEMPOTENCY_CONFLICT`, and every authority refusal
crosses unchanged through `resolve` / `parseRefusal`.

`issueGrant` and `revokeGrant` are keyed grant operations but answer no `WriteReceipt`; `listGrants`
is a read. All three wrap the facade's issue/list/revoke with no grant cache of their own.

### The feature-gated deliberation surface

`MindHandle.deliberate(input)` is exported only when `mindcore-nshm` is built with its
`deliberation` Cargo feature enabled. The default build (`default = []`) still exports the absorb,
absorb-pending and consolidation surfaces (`absorb`, `absorbPending`, `consolidate`, their bridged
`*Step`/`*Answer` pairs, and `listEscalations`/`dismissEscalation`), but compiles neither the
`deliberate` method nor its boundary DTOs, and its generated TypeScript declarations omit
`deliberate`, `deliberateStep`, `deliberateAnswer`, `DeliberateInput`, `DeliberateEvidenceInput`,
`DeliberateOutcomeKind`, `DeliberateOutcomeView`, `DeliberateStep`, `DeliberateAnswerInput` and
`setProviders`.

With the feature enabled, the method signature is:

```ts
deliberate(input: DeliberateInput): Promise<DeliberateOutcomeView>
```

- `DeliberateInput` is
  `{ target: unknown; evidence: DeliberateEvidenceInput[]; timeoutMs: number; idempotencyKey?: string }`,
  and `DeliberateEvidenceInput` is `{ id: string; text: string }`. `target` decodes as the runtime's
  `CognitionTarget` wire value; an undecodable target refuses `INVALID_INPUT` (`TARGET_INVALID`).
  `timeoutMs` is a non-zero millisecond budget; `0` refuses `INVALID_INPUT` (`TIMEOUT_INVALID`).
  An invalid evidence id or empty evidence text refuses `INVALID_INPUT` (`EVIDENCE_INVALID`).
  Optional `idempotencyKey` replays the recorded outcome with zero additional provider calls; the
  same key with a different request refuses `IDEMPOTENCY_CONFLICT`.
- `DeliberateOutcomeKind` is `"settled" | "needs_review" | "no_change"`. `DeliberateOutcomeView`
  carries `outcome`, `verdict` (`unknown`), `judgment` (`unknown`), `record?: unknown | null`,
  `draft?: unknown | null` and `mindStateVersion?: number | null`. `record` and
  `mindStateVersion` are populated only for `settled`; `draft` is populated only for
  `needs_review`, which an injected `PolicyHook` returning `RequireHumanReview` produces without
  writing. `no_change` writes nothing. A `PolicyHook` rejection (`INVALID_INPUT` with
  `details.kind: "policy_rejected"`) or a `DomainLens` rejection also writes nothing.
- `timeoutMs` is a positive millisecond budget that bounds the whole call through
  `HostServices.timer()` (the Native Shell timer, not an auxiliary timer thread) and passes through
  to the workflow deadline with no fixed budget ceiling beyond the engine's overflow-safety limit
  (100 years). Expiry drops the in-flight provider future and rejects `INTERNAL_ERROR` with
  `details.kind: "deadline_exceeded"` and `details.retry_class: "retryable"`.
  Dropping an in-flight `deliberate` future likewise cancels the attempt. Neither expiry nor
  cancellation leaves a half-written cognition record (`cognitionRead()` still answers `null`
  when nothing was previously committed).
- Without an injected reasoner, `deliberate` refuses `INTERNAL_ERROR` with `details.kind` set to
  `"reasoner_unavailable"` and writes nothing.

**Rust-only provider injection.** `MindcoreClient::set_providers(reasoner, policy, lens)` sits in a
plain Rust `impl` block rather than `#[class] impl` and is available without Cargo features, so it
never enters the TypeScript declarations. It takes `Option<Arc<dyn Reasoner>>`,
`Option<Arc<dyn PolicyHook>>` and `Option<Arc<dyn DomainLens>>`, updates the client's
`MindProviders` snapshot, and preserves any embedder installed by `set_embedder`; `None` leaves that
capability absent. Both `open_mind` and `open_mind_as` apply the current snapshot with
`mind.with_providers(...)` before returning the handle. Handles opened after `set_providers` use that
snapshot; handles already open keep the providers they were opened with.

### The pull-based Reasoner bridge

JavaScript/TypeScript hosts can drive the `absorb`, `absorbPending`, and `consolidate` reasoner
legs (default feature set) and the `deliberate` reasoner leg (feature `deliberation` only) without
Rust-only provider injection. The direct methods `absorb`, `absorbPending`, `consolidate`, and
`deliberate` follow the same provider rule: without a bound `Reasoner`, `absorbPending`,
`consolidate`, and `deliberate` refuse `INTERNAL_ERROR` with `details.kind: "reasoner_unavailable"`,
while `absorb` degrades.

```ts
absorbStep(input: AbsorbWriteRequest): Promise<AbsorbStep>
absorbAnswer(input: AbsorbAnswerInput): Promise<AbsorbStep>
absorbPendingStep(input: AbsorbPendingInput): Promise<AbsorbPendingStep>
absorbPendingAnswer(input: AbsorbAnswerInput): Promise<AbsorbPendingStep>
consolidateStep(input: ConsolidateInput): Promise<ConsolidateStep>
consolidateAnswer(input: ConsolidateAnswerInput): Promise<ConsolidateStep>
// feature `deliberation` only:
deliberateStep(input: DeliberateInput): Promise<DeliberateStep>
deliberateAnswer(input: DeliberateAnswerInput): Promise<DeliberateStep>
```

- `ReasonerStepKind` is `"needs" | "finished"`. `ReasonerStepRequest` is
  `{ callId, taskKind, systemPrompt, userPayload, outputSchema }`: `callId` is a fresh identity
  minted per reasoning call within one run, `taskKind` is the `CognitiveTaskKind` wire name (such
  as `"absorb"` for both absorb workflows, `"consolidate"` for consolidation, or `"deliberate"` for
  deliberation; `CognitiveTaskKind::Consolidate` serializes as `"consolidate"` and is accepted by
  `promptExtensions` `taskKinds`), `systemPrompt` and `userPayload` are the strings the workflow
  passed to `Reasoner::reason_structured`, and `outputSchema` is the JSON schema value the verdict
  must satisfy. `reasoner.rs::task_kind_name` derives that wire name from the serde snake_case
  serialization of `CognitiveTaskKind` rather than an exhaustive match, so the existing names stay
  stable and a future runtime variant needs no module change; an unexpected serialization failure
  falls back to `"unknown"`.
- `AbsorbAnswerInput`, `ConsolidateAnswerInput`, and (feature-gated) `DeliberateAnswerInput` are
  `#[prop(exact)]` `{ callId: string, verdict: unknown }`. `AbsorbStep` is
  `{ kind: ReasonerStepKind; request?: ReasonerStepRequest; result?: AbsorbWriteResult; error?: MindcoreRefusal }`,
  `AbsorbPendingStep` is the same shape with `result?: AbsorbPendingReportView`,
  `ConsolidateStep` is the same shape with `result?: ConsolidateReportView`, and feature-gated
  `DeliberateStep` is the same shape with `result?: DeliberateOutcomeView`. A `"needs"` step carries
  `request` and omits `result`/`error`; a `"finished"` step omits `request` and carries either
  `result` (on success) or `error` (on workflow failure, refusal or cancellation). `DeliberateStep`,
  `DeliberateAnswerInput`, `deliberateStep` and `deliberateAnswer` are compiled only under
  `deliberation` and are exported through `lib.rs` only under that feature.
- `src/reasoner.rs` holds the crate-private `ChannelReasoner` and its `Bridge`: one `Bridge` backs
  one active run with its own `Mutex`-guarded `RunState` storing the pending
  `ReasonerStepRequest`, a reply slot, the terminal `RunOutcome`, a cancelled flag, the dropped
  call id and step/reply waker lists; run state lives on the handle's active slot rather than in
  a process-global run registry. `callId` values are allocated from a process-wide monotonic
  `AtomicU64` counter so they stay unique across runs and handles, not from a per-bridge sequence.
  Custom `Future` implementations (`WaitReply` for the reasoner leg, `NextEvent` for the host
  driver) register wakers under the lock and wake them after releasing it. None of `Bridge`,
  `ChannelReasoner` or `RunState` crosses the TypeScript boundary.
- A `MindHandle` keeps an `OpenContext` (`Arc<TenantRepos>`, `Principal`, `MindProviders`,
  optional journal `PathBuf`, optional `AdoptionRoute`) captured by `openMind`/`openMindAs` for
  the handle's principal; all non-bridged methods keep using the handle's original `Arc<Mind>`.
  Starting a bridged run opens a fresh `Mind` via `Mind::open_authenticated` with the same
  journal publisher, adoption route and providers, replaces `providers.reasoner` with the run's
  `ChannelReasoner`, and runs `write::absorb`, `write::absorb_pending`, `write::consolidate` (or
  `deliberate::deliberate`) on that fresh `Mind`
  spawned through `nsh_core::prelude::background` (an existing `nsh-core` prelude export). No
  Cargo dependency is added (`tokio` is not a direct `mindcore-nshm` dependency) and `Cargo.lock`
  and `mindcore-runtime`/`mindcore-spi` are untouched.
- One active bridged run per handle: the handle's `active` slot is shared by absorb,
  absorb-pending, consolidation, and deliberate bridges. A `step` call requires an exclusive
  `"read_write"` writer
  (`writable_writer`), refuses `INVALID_INPUT` (`details.reason: "REASONER_RUN_IN_PROGRESS"`)
  while a previous bridged run on that handle is unfinished, and otherwise replaces any
  finished slot entry and spawns the new run. It resolves to the first `next_event` — either
  the first `needs` step or an immediate `finished` step (for example when `open_authenticated`
  refuses). Workflow and authority failures inside the spawned run do not reject the
  `step`/`answer` Promise; they arrive as `kind: "finished"` with `error` (`MindcoreRefusal`
  with `code`, `message` and optional `details`).
- `answer` requires a live handle (`Self::live`) and delivers `verdict` only to the exact
  pending `callId`: with no active bridge or no pending call it rejects `INVALID_INPUT` with
  `details.reason: "NO_PENDING_REASONER_CALL"`; with a different pending `callId` it rejects
  `INVALID_INPUT` with `details.reason: "REASONER_CALL_MISMATCH"`. Each `*Answer` call also
  verifies the active run's workflow kind before consuming its pending call: an `*Answer` call
  whose active run has another `RunKind` (`Consolidate` versus `Absorb`, `AbsorbPending`, or
  `Deliberate`) rejects `INVALID_INPUT` with `details.reason: "REASONER_RUN_MISMATCH"` and
  `details.retry_class: "terminal"` without settling or dropping the pending call, which stays
  answerable by its matching method. Mismatches leave the run and its pending call undisturbed. A
  matching answer resumes the waiting `ChannelReasoner` future and awaits the next `needs` step or
  the `finished` outcome.
- Timeout and drop never hang a waiter. The deliberate deadline stays runtime-owned through
  `HostServices.timer()`: expiry drops the in-flight `reason_structured` future, and
  `Drop for WaitReply` clears the pending call/reply, marks the bridge cancelled and records
  `dropped_call` while waking step waiters. The deadline itself finishes the run with
  `kind: "finished"` and `error` carrying `INTERNAL_ERROR` with
  `details.kind: "deadline_exceeded"` (`details.retry_class: "retryable"`), with no half-written cognition
  record. An `answer` that still names that dropped `callId` is accepted without error and
  immediately resolves to that `finished` refusal so a late caller observes the end of the
  run; any further `answer` naming no pending call refuses `NO_PENDING_REASONER_CALL`.
- `MindHandle.close()` and `Drop for MindHandle` run `cancel_active`, which cancels the bridge
  and aborts its spawned task. Host driver futures (`step`/`answer` and their internal await
  helpers) arm a crate-private `BridgeGuard` that is disarmed on normal return; dropping a host
  driver future early while the guard is still armed releases that bridge from the handle's
  active slot (when still current) and cancels and aborts its task, so an abandoned host future
  never leaves an orphan run behind. `MindcoreClient.close()` and `Drop for MindcoreClient`
  mark the client closed and cancel active bridge runs on live handles opened from that client
  (tracked per client as weak references to handles' active slots) by cancelling and aborting
  each active run. A cancelled bridge's terminal outcome is `INTERNAL_ERROR` with
  `details.reason: "REASONER_CANCELLED"` and `details.retry_class: "terminal"` (`"the reasoner
  run was cancelled"`). After `close()`, bridged `step` and `answer` calls refuse
  `INVALID_INPUT` with `details.reason: "HANDLE_CLOSED"`. All bridge run state is per handle
  and each client tracks its own open handles' active slots weakly; the module keeps no
  process-global run registry.

### Errors

Every fallible export answers `Result<T, JsError>`, so a consumer awaits typed values directly. One
shared mapping turns a facade or gate refusal into a native `Error` carrying its `code`
(`SpokeRejectCode::as_str()`), its `message` and, when the refusal has one, its structured
`details`; nothing is flattened into a message string. `normalize_store_details` maps typed storage
reasons onto the module's public wire names while preserving `retry_class`:

| Storage / open condition | Public `details.reason` | `details.retry_class` |
| --- | --- | --- |
| Write attempted on a read-only secondary client or handle, or an exclusive write attempted in `"shared_sqlite"` mode | `READ_ONLY_SECONDARY` | `"retryable"` |
| Companion writer lock held by another process (`read_write` open or `tryPromoteWriter()`) | `STORE_WRITER_LOCKED` | `"retryable"` |
| Missing or empty database on `read_only` / `auto` open | `STORE_NOT_INITIALIZED` | `"terminal"` |
| Unmigrated database whose applied set lags behind the embedded set on `read_only` / `auto` open | `STORE_MIGRATION_REQUIRED` | `"terminal"` |
| Database file with hard link count above one (`nlink() > 1`) | `STORE_HARD_LINK_REFUSED` | `"terminal"` |
| Conflicting in-process open against the same canonical database | `STORE_ALREADY_OPEN` | `"terminal"` |

`MindcoreClient.parseRefusal(error)` reads those members from a thrown value and answers `null`
unless `code` is a wire refusal code, which keeps the refusal enums referenced by a registered
signature so the generated declarations include them.

### The declaration surface

`#[derive(JsObject)]` DTOs are monomorphic, documented and map `snake_case` fields to `camelCase`;
`#[derive(PropEnum)]` enums map to string unions that preserve the wire literals. Doc comments are
required on every exported class, method and DTO field because the declaration generator warns on
undocumented exports, and an undocumented boundary is a failed `nsh check`. Generated declarations
are the only TypeScript contract: no hand-written `.d.ts` exists anywhere under the fixture.

### The API compatibility records

Both `crates/mindcore-nshm/nsh-api/` and `crates/mindcore-embed-nshm/nsh-api/` hold generated
compatibility records (`types/*.d.ts` and `since.txt`) refreshed by `nsh compat record` in an
isolated `HOME` over each crate's full Cargo feature set, and never hand-edited. Their declaration
tests (`tests/declarations.rs` in each crate) assert an empty undocumented set (`undocumented == []`)
and the expected declaration strings for both feature-on and default builds where applicable.

- `crates/mindcore-nshm/nsh-api/` is recorded over all features including `deliberation` and is
  packaged via `include` in `crates/mindcore-nshm/Cargo.toml`, so it covers `deliberate`,
  `deliberateStep`/`deliberateAnswer`, `absorbStep`/`absorbAnswer`,
  `absorbPending`/`absorbPendingStep`/`absorbPendingAnswer`,
  `consolidate`/`consolidateStep`/`consolidateAnswer`,
  `listEscalations`/`dismissEscalation` and their DTOs (including the optional `cursor`,
  `skipEscalated`, `nextCursor`, and `idempotencyKey` members), plus the additive search, backfill,
  lint and cognition-append exports together. `nsh compat check` therefore expects that same
  feature set.
- `crates/mindcore-embed-nshm/nsh-api/` is recorded for the `mindcore-embed` module. Because
  `mindcore-embed-nshm` depends on `mindcore-nshm` with default features (`deliberation` off) and
  its `attach` signature references `MindcoreClient`/`MindHandle`, its generated declarations and
  `since.txt` include the transitive default-feature `MindHandle` additions (`search`,
  `reindexVectors`, `lintWrite`, `cognitionAppend`, `absorbStep`/`absorbAnswer`,
  `absorbPending`/`absorbPendingStep`/`absorbPendingAnswer`,
  `consolidate`/`consolidateStep`/`consolidateAnswer`,
  `listEscalations`/`dismissEscalation` and their DTOs) but omit the `deliberation`-gated
  `deliberate`/`deliberateStep`/`deliberateAnswer` exports.
- Under `019`, adding `CognitiveTaskKind::Consolidate` (wire `"consolidate"`) and the consolidation
  and escalation methods/DTOs is an additive pre-stable API change recorded in `nsh-api/` with
  provisional `since.txt` rows per `docs/releasing.md`; every new input member (`cursor`,
  `skipEscalated`, `idempotencyKey`) is optional so existing JS/TS calls keep working. The
  Rust-only `MindcoreClient::set_providers` never enters the TypeScript declarations and is
  available without Cargo features. The multi-surface parity matrix lives in
  `2026-12-31-autonomous-memory-promotion-and-modular-prompts.md` and
  `2026-12-31-cross-layer-consolidation.md`.

Every existing `since.txt` row from earlier published releases is preserved verbatim (refreshes
are append-only with zero deletions of prior rows); `nsh compat record` stamps only new
declarations and members with the crate's current version.

While the workspace stays at its preparation version (because `new-release.yml` alone bumps
versions in `Cargo.toml`, and `Cargo.toml`/`Cargo.lock` are never edited to curate the record),
that preparation version already names a published release carrying an older API record.
Isolated `nsh compat check` on both crates is therefore expected before release to exit non-zero
with `nsh-api-version-published` (`<version> is published with another API record`) and no other
diagnostic — in particular not `nsh-api-stale` or an API removal. Release curation is one
mechanical step: after the release workflow (`new-release.yml`) bumps the workspace version,
remove the provisional preparation-version `since.txt` lines belonging to the newly added
declarations in both crates and re-run isolated `nsh compat record` for both so those new rows
are stamped with the bumped version; `nsh compat check` then compares against the prior published
baseline and exits 0 without `nsh-api-version-published`.

### The consumer fixture

`fixtures/native-shell-consumer/` is one Native Shell application that declares exactly one
dependency, `mindcore-nshm` as a path dependency, and whose lockfile pins that package to module
`mindcore`. `App.tsx` and `mindcore.test.tsx` import only `"nsh"`/`"nsh/test"` and `"mindcore"`.

`nsh check` generates `.nsh/types/mindcore.d.ts` and type-checks the TSX against it; `nsh test`
runs the module headless with QuickJS. The suite walks the deterministic journey: create and open a
Mind, `ensureSubject`, `capture` and its replay, `review`, `recall`, `knowledgePut` with its replay
and digest conflict, more than 512 seeded rows walked through `knowledgeListPage` and packed by
`recallContext`, an ungranted `openMindAs` refusal, an issued grant, the cell handle's own write and
receipt, cross-principal `writeReceipt` answering `unknown`, `listGrants`, a revocation that
refuses the already-open cell handle, a `cognitionRead` that is `null`, `supersedeKnowledge` and
`revokeKnowledge` followed by `listRetiredKnowledge` and `knowledgeHistory`, pure-SQLite
`updateRecord`/`deleteRecord` with their receipts and `read_only` refusals, `assembleMindFrame`
exposing `cognition`, `facts` and lexical `retrievalReadiness` beside `m2`, and the consolidation,
absorb-pending cursor/escalation and deliberation `idempotencyKey` flows. The fixture's `nsh.json`
stays on default features (no `features` key).

### Manifest and dependency closure

`crates/mindcore-nshm/Cargo.toml` declares `default = []` and a `deliberation` feature that forwards
to `mindcore-runtime/deliberation` and turns on the `deliberate` export and its DTOs. The Rust-only
`set_providers` method is available in default builds too and never enters TypeScript declarations.
Its default normal dependency closure contains neither `spoke-connect` nor
`libp2p` nor `futures-timer`; deadlines run on `HostServices.timer()`. The crate depends on
`mindcore-runtime` with `default-features = false, features = ["spoke"]`, `mindcore-base`, `nsh-core`
and `serde_json`.
It defines no `serving` feature and adds no `.sqlx` entries. The crate is a workspace member, not a
default member, and is publishable — it is listed last in `PUBLISHABLE` in
`tooling/semver/check.mjs`. It carries a per-crate `edition` override
because `nsh-core` moves faster than the workspace, while `version`, `license`, `authors` and
`repository` inherit from `[workspace.package]`; both manifests own the versions, not this page.

## Invariants

- One registration entry, one `"mindcore"` specifier. A second entry or specifier is the contract
  failing to be checkable.
- Every asynchronous instance method checks `this.is_disposed()` before borrowing state and answers
  the class's disposed `TypeError`; borrowing a disposed instance panics, so the check is not
  optional.
- Exported boundary DTOs are monomorphic and documented; the declaration generator names interfaces
  by bare struct identifier, so a generic boundary struct would collide.
- A refusal reaches JavaScript with its code, message and details unchanged, and `parseRefusal`
  answers a typed refusal or `null`, never a guessed code.
- The module opens no socket, reads no ambient credential, keeps no process-wide registry and
  creates the authority root it is handed and the tenant directory beneath it, never the journal
  root.
- One exclusive writer client per physical authority database across processes (and unified
  in-process ownership through `OwnerRegistry` over the shared `TenantDb` / `MindStore::from_tenant`
  connection); `"read_only"` enforces zero-write containment (no directory creation, no SQLite
  migrations/WAL setup, no Git writes) and surfaces `READ_ONLY_SECONDARY` on writes; `"shared_sqlite"`
  (the `"auto"` fallback when another owner holds the writer lock) permits only single-transaction
  pure SQLite atomic writes (`ensureSubject`, `capture`, `issueGrant`, `revokeGrant`,
  `reindexVectors`, `cognitionAppend`, `dismissEscalation`, and `review`, `updateRecord`,
  `deleteRecord`, `absorbPending` and `consolidate` when `journalDir` is omitted — with
  `consolidate` admitting only `target: "cognition"` while `"knowledge"`/`"both"` refuse
  `READ_ONLY_SECONDARY`) while keeping journal-attached `review`/`updateRecord`/`deleteRecord`/
  `absorbPending`/`consolidate`, bare-Git, 2-phase projection, `absorb`, `deliberate`,
  `supersedeKnowledge`, `revokeKnowledge`, unsettled receipt walks, multi-step `ingest`, bridged
  `absorbStep` / `absorbPendingStep` / `consolidateStep` / `deliberateStep` runs, `createMind` and
  `freeze`/`unfreeze` fail-closed on `READ_ONLY_SECONDARY` until
  `tryPromoteWriter()` succeeds. Each
  handle has one fixed principal; closing one handle never closes another's connection.
- `settlementPolicy` defaults to `"bounded_auto"` (`BoundedAutoPolicy` via the unset policy hook)
  and `"human_review"` installs `HumanReviewPolicy`; `promptExtensions` are validated Layer 3
  modules appended to every opened handle, and `task_kind_name` stays serde-derived with an
  `"unknown"` fallback rather than an exhaustive match.
- No grant is cached: admission is re-read live on every call, so a revocation applies to an
  already-open handle.
- Cursors are opaque strings only. Page bounds are `1..=512` for Knowledge and `1..=100` for
  Memory; anything outside answers `INVALID_INPUT`, and a stale or foreign cursor answers
  `CURSOR_INVALID` without restart or skip.
- The keyed writes take a caller key and answer one receipt with provenance; grant writes
  take keys without `WriteReceipt`, record mutations answer `RecordWriteReceipt`,
  `consolidate` answers a `ConsolidateReportView` whose `replayed` flag reports top-level replay
  and refuses `IDEMPOTENCY_CONFLICT` when the request changes under the same key, and
  `ensureSubject` is unkeyed. An unsettled outcome stays uncertain and is never reported as
  committed. `listEscalations` is a read in every mode and `dismissEscalation` writes pure SQLite
  and refuses `"read_only"` with `READ_ONLY_SECONDARY`.
- Receipt lookup is principal- and Mind-scoped; another principal reads `unknown`.
- The default dependency closure links no transport: neither `spoke-connect`, `libp2p` nor
  `futures-timer`, and no deliberation leg. Blocking store, Git and journal work is offloaded through
  the shared `HostServices`, and deadlines run on its timer, never through a process-global runtime
  or an extra timer thread.
- One active bridged reasoner run per handle, one fresh `callId` per pending call and exact
  `callId` matching on `answer`; concurrent runs refuse `REASONER_RUN_IN_PROGRESS`, stale or
  mismatched answers refuse `NO_PENDING_REASONER_CALL` / `REASONER_CALL_MISMATCH`, and an `*Answer`
  call targeting another active workflow kind refuses `REASONER_RUN_MISMATCH` without settling or
  disturbing the run's pending call. Runtime deadlines, dropped reasoner futures and handle
  close/drop always finish or cancel the bridge and wake every waiter (never hanging, never writing
  half a cognition record on deadline/cancel), and use `nsh_core::prelude::background` without
  adding a Cargo dependency.
- The API compatibility records for both `mindcore-nshm` and `mindcore-embed-nshm` are generated
  by `nsh compat record` over all features of each crate, never hand-edited, and preserve every
  previously published `since.txt` row verbatim.
- The fixture's only Mindcore import is `"mindcore"`, its `nsh.json` declares that one path
  dependency, and its lockfile pins module `mindcore`.

## Where it lives

- `crates/mindcore-nshm/src/lib.rs` — the registration entry and the exported re-exports.
- `crates/mindcore-nshm/src/types.rs` — `MindcoreClient` and `MindHandle`, the client composition
  (`settlementPolicy`, `promptExtensions`, `SettlementPolicyKind`, `PromptExtensionInput`,
  `CognitiveTaskKind` including `Consolidate`), the lifecycles, the getters,
  the `search`/`reindexVectors`/`lintWrite`/`cognitionAppend` and bridged `step`/`answer` methods
  (including `absorbPending`/`absorbPendingStep`/`absorbPendingAnswer`,
  `consolidate`/`consolidateStep`/`consolidateAnswer`, and `listEscalations`/`dismissEscalation`)
  and run cancellation on close/drop, the Rust-only `set_providers`, and the
  `adopt`/`grant`/`writeReceipt` delegation.
- `crates/mindcore-nshm/src/reads.rs` — the read projections, `SearchHitView`,
  `ReindexVectorsReportView`, search/backfill execution, and the page and plan bounds.
- `crates/mindcore-nshm/src/write.rs` — the keyed write methods including `absorbPending` and
  `consolidate`, `cognitionAppend`, `WriteOperationKind::CognitionAppend`, Write Lint
  input/report DTOs and `lintWrite`,
  `AbsorbPendingInput`/`AbsorbPendingReportView`/`AbsorbPendingItemView`/`AbsorbEscalationView`,
  `ConsolidateInput`/`ConsolidateTargetKind`/`ConsolidateReportView`/`ConsolidateItemOutcomeView`/
  `ConsolidateEscalationView`, `MindEscalationView`, receipt and provenance projection
  (`memory_receipt`, `published_result`) and the principal-scoped receipt lookup.
- `crates/mindcore-nshm/src/reasoner.rs` — the crate-private `Bridge` and `ChannelReasoner`, the
  `WaitReply`/`NextEvent` futures and cancellation mapping, the serde-derived `task_kind_name`,
  `RunKind`/`RunOutcome` including `Consolidate`, plus the exported `ReasonerStepKind`,
  `ReasonerStepRequest`, `AbsorbStep`, `AbsorbPendingStep`, `ConsolidateStep`,
  `AbsorbAnswerInput`, `ConsolidateAnswerInput` and feature-gated
  `DeliberateStep`/`DeliberateAnswerInput` DTOs and `OpenContext`.
- `crates/mindcore-nshm/src/deliberate.rs` — the feature-gated deliberation boundary DTOs and
  outcome mapping.
- `crates/mindcore-nshm/src/error.rs` — the refusal probe, the wire code enum and the shared
  refusal mapping.
- `crates/mindcore-nshm/src/services.rs` — the `HostServices` wiring.
- `crates/mindcore-nshm/nsh-api/` — the API record produced by `nsh compat record` over all Cargo
  features (including `deliberation`) and packaged via `include` in
  `crates/mindcore-nshm/Cargo.toml`; `nsh compat check` therefore expects that same feature set.
- `crates/mindcore-embed-nshm/nsh-api/` — the `mindcore-embed` API record produced by `nsh compat
  record` over that crate's features, including the transitive default-feature `MindHandle`
  declarations reachable through `attach`.
- `crates/mindcore-nshm/Cargo.toml` — the features, the runtime dependency and the edition
  override.
- `crates/mindcore-nshm/tests/{client_surface,consolidate,declarations,deliberation,deliberation_run_kind_guard,multiprocess_rw,paged_reads,reasoner_bridge,run_kind_guard,v06_exports,write_contract}.rs`
  — the lifecycle, consolidation and run-kind guard, declaration, feature-gated deliberation
  (including `deliberateStep`/`deliberateAnswer` and deadline cleanup), multi-process open
  mode/promotion/error mapping, paging, reasoner bridge, write-contract and additive `v06_exports`
  suites; the declaration test enables `nsh-core`'s `declarations` feature and asserts an empty
  undocumented set, checking both feature-on and default declaration sets.
  `crates/mindcore-embed-nshm/tests/declarations.rs` checks the `mindcore-embed` declaration set
  and undocumented set.
- `fixtures/native-shell-consumer/{nsh.json,nsh.lock,App.tsx,mindcore.test.tsx}` — the consumer
  proof.
- `.github/workflows/ci.yml` — the `nshm` job that runs `nsh check` and `nsh test` in the fixture.
- `crates/mindcore-runtime/src/lib.rs` — the facade, receipt, workflow and DTO re-exports the module
  consumes (`MindEscalation`, `AbsorbPendingRequest`/`AbsorbPendingReport`,
  `ConsolidateRequest`/`ConsolidateReport`/`ConsolidateTarget`); `crates/mindcore-runtime/src/mind.rs`
  — `Mind`, `open_authenticated`, `knowledge_list_page`, `recall_context`, the keyed Knowledge puts,
  `consolidate`, `absorb_pending`, `list_escalations` and `dismiss_escalation`.
- `crates/mindcore-consumer-tests/tests/serving_feature.rs` — the assertions that the module's
  default closure links no transport and keeps deliberation off.
- `docs/quickstart.md`, `docs/serving.md` — the user-facing Native Shell form.

## Change obligations

- Adding, removing or renaming an export, or changing an argument or return object, updates the
  surface blocks, the Rust tests and the fixture against the regenerated declarations in the same
  change.
- A new asynchronous instance method carries the disposed check before its borrow, and the
  declaration test's expected exported set grows with it.
- A new or changed refusal code updates the wire code enum and `parseRefusal`'s accepted set
  together; a code the platform does not define is not invented at this boundary.
- A change to paging, the pinned snapshot, the write receipts or the document gate changes the
  page that owns it (`facade.md` or `knowledge-write-entry.md`); this page is updated only where
  the projection or the bound itself moved.
- A change to a facade signature, the tenant composition, `open_authenticated`, the owner token or
  the receipt store re-checks this page against the new signature in the same change.
- A feature, dependency or edition change updates the manifest, the closure assertions in
  `serving_feature.rs` and this page together.
- Moving or adding a listed path updates Where it lives in the same change.
- A change to the fixture's dependency, module pin or generated output updates its `nsh.json`,
  `nsh.lock` and suite in the same change.
- A change to the nshm write/read surface covered against the facade updates
  `crates/mindcore-nshm/tests/parity.rs` and `scoped-knowledge-parity.md` in the same change.
