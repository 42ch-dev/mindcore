// The exported surface of `bindings/node/index.js`, hand-written because the addon is built
// without napi-rs's type-def feature. Every SPOKE wire object crosses as a plain object under its
// published field names; the shapes below mirror the serialized Rust structs of `spoke-schemas`
// (named beside each), so a caller can read a response without re-declaring it.

export interface MindcoreClientOptions {
  /** The one SQLite file this client serves. */
  storePath: string;
  /** The authenticated caller every facade call admits. */
  callerId: string;
  /** Journal root `review` publishes under. Absent: `review` refuses `INVALID_INPUT`. */
  journalDir?: string;
}

export interface CreateMindOptions {
  id?: string;
  displayName?: string;
}

/**
 * The host-trusted configuration an authenticated client opens with: the authority root the
 * tenant's database and repository live under, the principal every call admits, and the tenant
 * it belongs to. No later call selects any of them.
 */
export interface AuthenticatedClientOptions {
  authorityRoot: string;
  callerId: string;
  tenant: string;
  /** Journal root `review` publishes under. Absent: `review` refuses `INVALID_INPUT`. */
  journalDir?: string;
}

export interface MindInfo {
  id: string;
  displayName: string | null;
  status: 'active' | 'frozen';
  knowledgeCollection: string;
  carrierEntryId: string;
  createdAt: string;
}

/**
 * The capture anchor the native boundary requires in `extensions.mindcore`: a capture without
 * both members is refused `INVALID_INPUT` and stores nothing.
 */
export interface CaptureAnchor {
  /** The artefact the quoted bytes come from: a document ref or a record id. */
  source_id: string;
  /** The exact bytes inside it, at that revision: an object stored and returned unchanged. */
  quote_span: Record<string, unknown>;
}

export interface CaptureInput {
  subject: string;
  context?: string;
  content: object;
  occurredAt?: string;
  kindHint?: string;
  idempotencyKey: string;
  /** The wire `extensions` bag, passed through unchanged; `mindcore` carries the anchor. */
  extensions: { mindcore: CaptureAnchor } & Record<string, object>;
}

export interface RecallInput {
  subject: string;
  selection: object;
  maxItems: number;
  maxBytes?: number;
  query?: string;
  cursor?: string;
}

/**
 * SPOKE's `Decision` (`ops/memory_candidates_review_request.rs`): a union tagged on `action`.
 */
export type ReviewDecision =
  | { action: 'promote'; content_override?: object; kind?: string }
  | { action: 'fragment'; fragments: object[] }
  | { action: 'drop'; rationale?: string };

/** SPOKE's `CommittedReceipt`, the envelope every committed memory write answers. */
interface Receipt<TResult> {
  completed_at: string;
  created_at: string;
  extensions: Record<string, object>;
  idempotency_key: string;
  op: string;
  payload_digest: string;
  receipt_id: string;
  requester_principal_id: string;
  result: TResult;
  schema_version: number;
  space_id: string;
  status: string;
}

/** SPOKE's `MemoryCaptureResponse`; `CommittedReceiptResult` holds `candidate_ids`/`classified`. */
export type MemoryCaptureResponse = Receipt<{ candidate_ids: string[]; classified: number }>;

/** SPOKE's `MemoryCandidatesReviewResponse`; `Outcome` is `promoted|fragmented|dropped`. */
export type MemoryReviewResponse = Receipt<{
  outcome: 'promoted' | 'fragmented' | 'dropped';
  record_ids: string[];
}>;

/** SPOKE's `KnowledgeEntryBody`; an absent member is omitted, never `null`. */
export interface KnowledgeBody {
  attributes?: object[];
  computable?: Record<string, object>;
  state?: Record<string, object>;
  summary?: string;
  tags?: string[];
}

/** SPOKE's `KnowledgeEntry` (`data/knowledge_entry.rs`). Every optional member may be absent. */
export interface KnowledgeEntry {
  adoption_anchor?: object;
  body: KnowledgeBody;
  canonical_name: string;
  created_at?: string;
  disclosure?: string;
  entry_id: string;
  entry_type: string;
  extensions: Record<string, object>;
  /** Keyed by module name; `cognition` is the Mind's judgment module. */
  modules: Record<string, object | object[]>;
  owner?: string;
  revision?: number;
  schema_version: number;
  source_anchor?: object;
  status: string;
  updated_at?: string;
}

/** SPOKE's `KnowledgeViewLayer` (`data/knowledge_view.rs`); `l2` is served only by hydration. */
export type KnowledgeViewLayer = 'l0' | 'l1' | 'l2';
/** View requests accept only the layers the standard view can project. */
export type ViewRequestLayer = Exclude<KnowledgeViewLayer, 'l2'>;

/** SPOKE's `HydrationHandle`: one pinned section. A handle is data, not a credential. */
export interface HydrationHandle {
  /** The pinned entry's id. On the standard face this is the opaque v1 id, never parsed. */
  entry_id: string;
  revision: number;
  section_id: string;
  label: string;
  byte_size: number;
  byte_range?: { start: number; end: number };
  digest?: { algorithm: 'sha256'; value: string };
}

/**
 * SPOKE's `KnowledgeViewEntry`: an L0 card and, with `l1`, one handle per section. Every
 * standard `entry_id` is the opaque v1 id the facade issued.
 */
export interface KnowledgeViewEntry {
  entry_id: string;
  entry_type: string;
  canonical_name: string;
  revision: number;
  summary?: string;
  layers: ['l0'] | ['l0', 'l1'];
  outline?: HydrationHandle[];
}

/** SPOKE's `KnowledgeHydrateSpan`: one resolved pinned section. */
export interface KnowledgeHydrateSpan {
  handle: HydrationHandle;
  text: string;
}

/** SPOKE's `KnowledgeHydrateResponse`; a handle that was never issued is omitted. */
export interface KnowledgeHydrateResponse {
  spans: KnowledgeHydrateSpan[];
}

/** One document on the retained extension face: a collection and the local id inside it. */
export interface DocumentRefInput {
  collection: string;
  entry_id: string;
}

/** The continuation a previous container page returned: both ordering fields. */
export interface ContainerContinuation {
  canonical_path: string;
  entry_id: string;
}

/**
 * The retained container request. It names no Mind: the `MindView` is the Mind, and a named
 * `collection` is the only way to read another admitted collection.
 */
export interface ContainerViewInput {
  path: string;
  layers: ('l0' | 'l1')[];
  collection?: string;
  after?: ContainerContinuation;
}

/** The derived L0 card of one container node. */
export interface ContainerCard {
  node_kind: 'collection' | 'document';
  canonical_path: string;
  parent: string | null;
  name: string;
  depth: number;
  summary: string;
  kind: string | null;
  children: number;
}

/** One direct child of a container node. */
export interface ContainerChild {
  node_kind: 'collection' | 'document';
  entry_id: string;
  canonical_path: string;
  kind: string | null;
  version: number;
}

/** The retained container answer; members appear only for the layers requested. */
export interface ContainerView {
  layers: ('l0' | 'l1')[];
  card?: ContainerCard;
  children?: ContainerChild[];
  truncated?: boolean;
  omitted?: number;
  continuation?: ContainerContinuation | null;
}

/** One qualified history read. */
export interface KnowledgeHistoryGetInput {
  document_ref: DocumentRefInput;
  revision: number;
}

/** One document delete through the write gate. */
export interface KnowledgeDeleteDocumentInput {
  document_ref: DocumentRefInput;
  request_id: string;
}

/** One receipt lookup. */
export interface KnowledgeWriteReceiptInput {
  request_id: string;
  digest?: string;
}

/** The replayed document version the qualified history read answers. */
export interface KnowledgeHistory {
  entity_id: string;
  entity_kind: 'knowledge_entry';
  collection: string;
  revision: number;
  deleted: boolean;
  bytes: string;
}

/** The tombstone projection a delete answers. */
export interface DeletedDocument {
  collection: string;
  entry_id: string;
  revision: number;
  status: 'deleted';
  canonical_name: string;
  sections: object[];
}

/** One target's outcome inside a settled write receipt. */
export interface WriteReceiptOutcome {
  collection: string;
  entry_id: string;
  published: boolean;
  version: number | null;
  commit: string | null;
  reason: string | null;
}

/** The decider's receipt answer; `digest` is present only when the caller declared one. */
export interface WriteReceipt {
  request_id: string;
  state: 'committed' | 'incomplete' | 'in_flight' | 'unknown';
  outcomes: WriteReceiptOutcome[];
  digest?: string;
}

/** Token accounting inside a frame's completeness flags. */
export interface TokenMeter {
  total: number;
  min_reserve: number;
  m0: number;
  m1_hard: number;
  m1_proc: number;
  m2: number;
  m_delta: number;
  m2_remain: number;
}

/** The frame's decisions and omissions. */
export interface CompletenessFlags {
  rule_overflow: boolean;
  overflow_halt: boolean;
  overflowed_rule_ids: string[];
  overflow_needed_tokens: number;
  overflow_budget: number;
  conflict_pending: boolean;
  conflict_ids: string[];
  suppressed: string[];
  unanchored: string[];
  truncated: string[];
  token_meter: TokenMeter;
}

/** One document projection cursor in a frame's watermark. */
export interface ProjectionWatermark {
  collection: string;
  entry_id: string;
  projected_version: number;
  projected_commit: string;
  compiler_version: string;
}

/** The version vector a frame was assembled against. */
export interface FrameWatermark {
  memory_snapshot: [string, number][];
  memory_vectors: [string, string | null][];
  grant_snapshot: string;
  knowledge_rev: number;
  projection: ProjectionWatermark[];
  document_heads: [string, string][];
  now: string;
}

/**
 * One hard rule the frame carries. A section rule's body is the section text; an anchored fact's
 * body is its structured payload.
 */
export interface FrameRule {
  collection: string;
  entry_id: string;
  section_id: string | null;
  kind: string;
  body: string | object;
}

/** One soft procedure's pinned hydration handle. */
export interface ProcedureHandle {
  collection: string;
  entry_id: string;
  version: number;
  section_id: string;
  byte_start: number;
  byte_end: number;
  span_digest: string;
}

/**
 * One packed soft procedure as the frame carries it: its `m1_proc` slot, whose body is the
 * section text. An oversized procedure is not a `FrameProcedure` element; its descriptor is a
 * JSON string in `completeness_flags.truncated`.
 */
export interface FrameProcedure {
  collection: string;
  entry_id: string;
  section_id: string;
  kind: string;
  position: number;
  byte_size: number;
  oversized: false;
  body: string;
  handle: ProcedureHandle;
}

/** One admitted evidence item, tagged on its source. */
export type MindFrameItem =
  | { source: 'knowledge'; collection: string; entry_id: string; section_id: string }
  | {
      source: 'memory';
      record_id: string;
      body: object;
      version: number;
      anchor: object;
    };

/** The assembled Mind frame: slots, token accounting, watermark and the accepted host keys. */
export interface MindFrame {
  m0: string;
  m1: FrameRule[];
  m1_proc: FrameProcedure[];
  m2: MindFrameItem[];
  m_delta: string;
  mod_hints: string[];
  completeness_flags: CompletenessFlags;
  watermark: FrameWatermark;
  host_ext_keys: string[];
}

/** SPOKE's `Content` (`data/retained_record.rs`). */
export interface RecordContent {
  cognition?: object[];
  structured?: object;
  text: string;
}

/** SPOKE's `Provenance` (`data/retained_record.rs`). */
export interface Provenance {
  anchors: object[];
  captured_at: string;
  captured_by: string;
  source_context_ids: string[];
}

/**
 * SPOKE's `PlacementScope`: `shared`, or `context` with the context it is held in.
 */
export type PlacementScope =
  | { visibility: 'shared' }
  | { visibility: 'context'; context_id: string };

/** SPOKE's `RetainedRecord` (`data/retained_record.rs`), the element of a recall page. */
export interface RetainedRecord {
  content: RecordContent;
  created_at: string;
  extensions: Record<string, object>;
  import_ref?: object;
  kind: string;
  occurred_at?: string;
  provenance: Provenance;
  record_id: string;
  revision: number;
  schema_version: number;
  scope: PlacementScope;
  space_id: string;
  subject_id: string;
  tombstone?: object;
  updated_at: string;
}

/**
 * SPOKE's `MemoryRecallResponse`, whose success arm is `Variant0`. `next_cursor` and
 * `overflow_record_id` are omitted when absent, and an absent cursor ends the results.
 */
export interface MemoryRecallResponse {
  engine_policy_version: string;
  extensions?: Record<string, object>;
  next_cursor?: string;
  overflow_record_id?: string;
  records: RetainedRecord[];
  total_authorized: number;
  truncated: boolean;
}

/**
 * SPOKE's `MindState` (`data/mind_state.rs`). The facade emits five members and the schema admits
 * more optional ones, so this names what the binding always answers and admits the rest.
 */
export interface MindState {
  schema_version: number;
  mind_state_id: string;
  holder_entry_id: string;
  cognition: object;
  extensions: Record<string, object>;
  [member: string]: unknown;
}

export interface Cognition {
  /** The carrier revision the read served. */
  carrierRevision: number;
  records: object[];
  mindState: MindState;
}

/** A facade refusal: a SPOKE wire code, a message and the refusal's structured payload. */
export declare class MindcoreError extends Error {
  /**
   * Built by `settle` for each refusal; a caller reads one, never constructs one. The JavaScript
   * constructor takes the refusal's three members in that order.
   */
  constructor(code: string, message: string, details?: object);
  /**
   * The SPOKE wire code of the refusal (`NOT_FOUND`, `STORED_REVISION_STALE`, …), or
   * `BINDING_DEFECT` for an answer this addon could not render. Not a closed union: the facade
   * keeps adding codes, and a defect is not a refusal.
   */
  readonly code: string;
  /** The refusal's structured payload, absent when the refusal carries none. */
  readonly details: object | undefined;
}

export declare class MindcoreClient {
  /** Only `MindcoreClient.open` builds one: the constructor takes the addon's opaque handle. */
  private constructor(handle: object);
  /** Open the one store file this client serves. */
  static open(options: MindcoreClientOptions): Promise<MindcoreClient>;
  /** Open a client admitted by the host-supplied principal and served from its tenant. */
  static openAuthenticated(options: AuthenticatedClientOptions): Promise<MindcoreClient>;
  createMind(options?: CreateMindOptions): Promise<MindView>;
  listMinds(): Promise<MindInfo[]>;
  getMind(id: string): Promise<MindView>;
  /** Provision the subject row a memory write needs; the adapter's admission authorizes it. */
  ensureSubject(mindId: string, subjectId: string): Promise<void>;
}

export declare class MindView {
  /** Only `createMind` and `getMind` build one: the constructor takes the addon's opaque handle. */
  private constructor(handle: object);
  /** The Mind's registry id, read at open. */
  readonly id: string;
  /** The entry in the Mind's collection that holds its current judgment. */
  readonly carrierEntryId: string;
  knowledgeGet(entryId: string, revision?: number): Promise<KnowledgeEntry>;
  knowledgePut(
    entry: KnowledgeEntry,
    expectedBaseRevision: number | null,
    idempotencyKey: string,
  ): Promise<KnowledgeEntry>;
  knowledgeList(): Promise<KnowledgeEntry[]>;
  /**
   * The standard view of one primary-collection entry. `entryId` is the opaque v1 id from a
   * previous standard view or list; `l2` is refused (`knowledgeHydrate` serves pinned spans).
   */
  knowledgeView(entryId: string, layers: ViewRequestLayer[]): Promise<KnowledgeViewEntry>;
  /** The standard view of the whole primary collection. */
  knowledgeViewList(layers: ViewRequestLayer[]): Promise<KnowledgeViewEntry[]>;
  /** Hydrate the exact handles this Mind issued; any other handle is omitted from `spans`. */
  knowledgeHydrate(handles: HydrationHandle[]): Promise<KnowledgeHydrateResponse>;
  /** The retained container read: the Mind's primary collection unless one is named. */
  knowledgeContainerView(input: ContainerViewInput): Promise<ContainerView>;
  /** Replay one document version inside this Mind's admitted read set. */
  knowledgeHistoryGet(input: KnowledgeHistoryGetInput): Promise<KnowledgeHistory>;
  /** Delete one document through the write gate and answer its tombstone. */
  knowledgeDeleteDocument(input: KnowledgeDeleteDocumentInput): Promise<DeletedDocument>;
  /** Resolve one of this Mind's own document writes from its recorded receipt. */
  knowledgeWriteReceipt(input: KnowledgeWriteReceiptInput): Promise<WriteReceipt>;
  /** Assemble one frame from its complete replay request, through this Mind's composition. */
  assembleFrame(request: object): Promise<MindFrame>;
  capture(input: CaptureInput): Promise<MemoryCaptureResponse>;
  review(
    candidateId: string,
    decision: ReviewDecision,
    idempotencyKey: string,
  ): Promise<MemoryReviewResponse>;
  recall(input: RecallInput): Promise<MemoryRecallResponse>;
  /** The Mind's judgment, or `null` for a Mind that has judged nothing. */
  cognitionRead(): Promise<Cognition | null>;
}
