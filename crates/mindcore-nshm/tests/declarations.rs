//! The frozen `mindcore` declaration surface: what every TSX consumer compiles against.

use nsh_core::element::description::{ExportKind, SetDescription};

fn declarations() -> SetDescription {
    SetDescription::of(&mindcore_nshm::registry()).expect("the module registers one specifier")
}

#[test]
fn the_module_exports_only_documented_types() {
    let set = declarations();
    assert_eq!(set.specifier, "mindcore");
    assert_eq!(set.undocumented, Vec::<String>::new());
    let classes: Vec<&str> = set.exports_of(ExportKind::Class).collect();
    assert_eq!(classes, ["MindHandle", "MindcoreClient"]);
}

#[test]
fn every_public_method_is_declared() {
    let set = declarations();
    let dts = &set.declarations;
    for expected in [
        "export declare class MindcoreClient",
        "export declare class MindHandle",
        "export interface OpenClientOptions",
        "export interface CreateMindOptions",
        "export interface MindInfo",
        "export interface MindcoreRefusal",
        "export type MindStatusKind = \"active\" | \"frozen\";",
        "static open(options: OpenClientOptions): Promise<MindcoreClient>;",
        "static parseRefusal(error: unknown): MindcoreRefusal | null;",
        "get tenant(): string;",
        "get isClosed(): boolean;",
        "createMind(options?: CreateMindOptions | null): Promise<MindInfo>;",
        "listMinds(): Promise<(MindInfo)[]>;",
        "getMind(mindId: string): Promise<MindInfo>;",
        "openMind(mindId: string): Promise<MindHandle>;",
        "get mindId(): string;",
        "get carrierEntryId(): string;",
        "info(): MindInfo;",
        "close(): void;",
        "close(): Promise<void>;",
        "dispose(): void;",
        "[Symbol.dispose](): void;",
    ] {
        assert!(dts.contains(expected), "missing `{expected}` in:\n{dts}");
    }
    assert_eq!(dts.matches("get principalId(): string;").count(), 2);
}

#[test]
fn the_paged_reads_are_declared() {
    let set = declarations();
    let dts = &set.declarations;
    assert_eq!(set.undocumented, Vec::<String>::new());
    for expected in [
        "export interface KnowledgeListPageOptions",
        "export interface KnowledgeEntryView",
        "export interface KnowledgeEntryPageView",
        "export interface CognitionView",
        "export interface RecallInput",
        "export interface MemoryRecordView",
        "export interface MemoryRecallPageView",
        "export interface RecordsListInput",
        "export interface MemoryRecordsPageView",
        "knowledgeGet(entryId: string, revision?: number | null): Promise<KnowledgeEntryView>;",
        "knowledgeListPage(options: KnowledgeListPageOptions): Promise<KnowledgeEntryPageView>;",
        "cognitionRead(): Promise<CognitionView | null>;",
        "recall(input: RecallInput): Promise<MemoryRecallPageView>;",
        "recordsList(input: RecordsListInput): Promise<MemoryRecordsPageView>;",
        // The page bound and the cursor are the caller's own input and an opaque string.
        "limit: number;",
        "cursor?: string | null;",
        // The declared docs carry each read's own bound: Memory the authority's 100, Knowledge 512.
        "Rows per page, `1` to `512`; anything else is refused `INVALID_INPUT`.",
        "Records per page, `1` to `100`; anything else is refused `INVALID_INPUT`.",
        "nextCursor?: string | null;",
        // Every bag stays `unknown`: no stored field is dropped on the way out.
        "body: unknown;",
        "sourceAnchor?: unknown | null;",
        "adoptionAnchor?: unknown | null;",
        "modules: unknown;",
        "extensions: unknown;",
        "tombstone?: unknown | null;",
        "records: (MemoryRecordView)[];",
        "entries: (KnowledgeEntryView)[];",
        "truncated?: boolean;",
        "carrierRevision: number;",
        "records: (unknown)[];",
    ] {
        assert!(dts.contains(expected), "missing `{expected}` in:\n{dts}");
    }
    // `recordsList` takes the subject and the selection it applies, both optional.
    for expected in [
        "subjectId?: string | null;",
        "profileSubject?: boolean | null;",
        "scope?: unknown | null;",
        "includeTombstoned?: boolean | null;",
        "limit?: number | null;",
    ] {
        assert!(dts.contains(expected), "missing `{expected}` in:\n{dts}");
    }
}

#[test]
fn the_context_pack_and_its_plan_are_declared() {
    let set = declarations();
    let dts = &set.declarations;
    assert_eq!(set.undocumented, Vec::<String>::new());
    for expected in [
        "export interface KnowledgeReadPlan",
        "export interface RecallContextInput",
        "export interface ContextPackView",
        "recallContext(input: RecallContextInput): Promise<ContextPackView>;",
        // The plan's bounds are the collection's, and its cursor stays an opaque string.
        "pageSize?: number | null;",
        "maxTokens: number;",
        "knowledge?: KnowledgeReadPlan | null;",
        "recall: RecallInput;",
        "knowledge: (KnowledgeEntryView)[];",
        "tokensUsed: number;",
    ] {
        assert!(dts.contains(expected), "missing `{expected}` in:\n{dts}");
    }
}

#[test]
fn the_write_surface_is_declared() {
    let set = declarations();
    let dts = &set.declarations;
    assert_eq!(set.undocumented, Vec::<String>::new());
    for expected in [
        "export interface EnsureSubjectInput",
        "export interface SubjectInfo",
        "export interface CaptureWriteRequest",
        "export interface CaptureWriteResult",
        "export interface ReviewWriteRequest",
        "export interface ReviewWriteResult",
        "export interface AbsorbWriteRequest",
        "export interface AbsorbCandidateView",
        "export interface AbsorbWriteResult",
        "export interface AdoptWriteRequest",
        "export interface AdoptWriteResult",
        "export interface KnowledgePutWriteRequest",
        "export interface KnowledgePutCarrierWriteRequest",
        "export interface DocumentWriteRequest",
        "export interface KnowledgePutWriteResult",
        "export interface WriteReceipt",
        "export interface WriteProvenance",
        "export interface WriteTargetOutcome",
        "export interface WriteReceiptQuery",
        "ensureSubject(input: EnsureSubjectInput): Promise<SubjectInfo>;",
        "capture(input: CaptureWriteRequest): Promise<CaptureWriteResult>;",
        "review(input: ReviewWriteRequest): Promise<ReviewWriteResult>;",
        "absorb(input: AbsorbWriteRequest): Promise<AbsorbWriteResult>;",
        "adopt(input: AdoptWriteRequest): Promise<AdoptWriteResult>;",
        "knowledgePut(input: KnowledgePutWriteRequest): Promise<KnowledgePutWriteResult>;",
        "knowledgePutCarrier(input: KnowledgePutCarrierWriteRequest): Promise<KnowledgePutWriteResult>;",
        "writeDocument(input: DocumentWriteRequest): Promise<KnowledgePutWriteResult>;",
        "writeReceipt(query: WriteReceiptQuery): Promise<WriteReceipt>;",
        // The state and operation vocabularies are the wire's own strings.
        "export type WriteReceiptState = \"committed\" | \"incomplete\" | \"in_flight\" | \"unknown\" | \"failed\";",
        "export type WriteOperationKind = \"memory.capture\" | \"memory.candidates.review\" | \"memory.absorb\" | \"knowledge.put\" | \"knowledge.put_carrier\" | \"knowledge.adopt\" | \"knowledge.document.write\";",
        "receiptId: string;",
        "idempotencyKey: string;",
        "requestDigest?: string | null;",
        "state: WriteReceiptState;",
        "replayed: boolean;",
        "provenance: WriteProvenance;",
        "outcomes: (WriteTargetOutcome)[];",
        "failure?: MindcoreRefusal | null;",
        "principalId: string;",
        "mindId: string;",
        "operation: WriteOperationKind;",
        "artifactIds: (string)[];",
        "committedRevision?: number | null;",
        "createdAt?: string | null;",
        "completedAt?: string | null;",
        "published: boolean;",
        "candidateIds: (string)[];",
        "recordIds: (string)[];",
        "classified: number;",
        "subjectId: string;",
        "created: boolean;",
        "entry: KnowledgeEntryView;",
        // The write request carries the entry as the wire supplies it, open and untyped here.
        "entry: unknown;",
        "expectedBaseRevision?: number | null;",
        "receipt: WriteReceipt;",
    ] {
        assert!(dts.contains(expected), "missing `{expected}` in:\n{dts}");
    }
}

#[test]
fn the_principal_and_grant_surface_is_declared() {
    let set = declarations();
    let dts = &set.declarations;
    assert_eq!(set.undocumented, Vec::<String>::new());
    for expected in [
        "openMindAs(mindId: string, principalId: string): Promise<MindHandle>;",
        "export interface GrantIssueInput",
        "export interface GrantIssueResult",
        "export interface GrantView",
        "export interface GrantsListInput",
        "export interface GrantsListResult",
        "export interface GrantRevokeInput",
        "export interface GrantRevokeResult",
        "issueGrant(input: GrantIssueInput): Promise<GrantIssueResult>;",
        "listGrants(input?: GrantsListInput | null): Promise<GrantsListResult>;",
        "revokeGrant(input: GrantRevokeInput): Promise<GrantRevokeResult>;",
        // The grant's own row keeps every stored member typed.
        "grantId: string;",
        "capabilities: (string)[];",
        "contextIds: (string)[];",
        "sharedAccess: boolean;",
        "expiresAt?: string | null;",
        "revokedAt?: string | null;",
        "grants: (GrantView)[];",
        // A revocation names the revision it expects and answers the moved one.
        "expectedRevision: number;",
        "revoked: boolean;",
    ] {
        assert!(dts.contains(expected), "missing `{expected}` in:\n{dts}");
    }
}

#[test]
fn the_profile_surface_is_declared() {
    let set = declarations();
    let dts = &set.declarations;
    assert_eq!(set.undocumented, Vec::<String>::new());
    for expected in [
        "export interface ProfileInput",
        "export interface ProfileView",
        // The definition is written once by the client and read back by the handle.
        "saveProfile(mindId: string, input: ProfileInput): Promise<ProfileView>;",
        "profile(): Promise<ProfileView | null>;",
        // The four fields and the two values the authority assigns.
        "name: string;",
        "tags: (string)[];",
        "description?: string | null;",
        "aliases: (string)[];",
        "profileDigest: string;",
        "savedAt: string;",
    ] {
        assert!(dts.contains(expected), "missing `{expected}` in:\n{dts}");
    }
}

#[test]
fn the_source_surface_is_declared() {
    let set = declarations();
    let dts = &set.declarations;
    assert_eq!(set.undocumented, Vec::<String>::new());
    for expected in [
        "export interface SourceDocumentInput",
        "export interface SourceIdentityQuery",
        "export interface SourceIdentity",
        "export interface DocumentImportRequest",
        "export interface DocumentImportResult",
        "export interface AdmittedDocument",
        "export interface SourceDocumentView",
        "export interface PassageRequest",
        "export interface PassageView",
        // The four source methods answer the same generated module.
        "sourceIdentities(input: SourceIdentityQuery): Promise<(SourceIdentity)[]>;",
        "importDocuments(input: DocumentImportRequest): Promise<DocumentImportResult>;",
        "readSource(entryId: string, version?: number | null): Promise<SourceDocumentView>;",
        "sourcePassage(input: PassageRequest): Promise<PassageView>;",
        // The dispositions are the authority's own booleans, never a status string.
        "present: boolean;",
        "analyzed: boolean;",
        // The import's receipt is the shared write vocabulary, replay verdict included.
        "receipt: WriteReceipt;",
        "replayed: boolean;",
        // Documents and paths stay paired on import and on both reads.
        "documents: (SourceDocumentInput)[];",
        "documents: (AdmittedDocument)[];",
        "requestId: string;",
        "requestDigest: string;",
        "entryId: string;",
        "version: number;",
        "digest: string;",
        "bytes: string;",
        "path?: string | null;",
        // A passage names the pinned version and a UTF-8 byte span, and answers text.
        "byteStart: number;",
        "byteEnd: number;",
        "text: string;",
    ] {
        assert!(dts.contains(expected), "missing `{expected}` in:\n{dts}");
    }
}

#[test]
fn the_run_and_evidence_surface_is_declared() {
    let set = declarations();
    let dts = &set.declarations;
    assert_eq!(set.undocumented, Vec::<String>::new());
    for expected in [
        "export interface RoleRequest",
        "export interface IngestStep",
        "export interface RoleReply",
        "export interface IngestAnswerInput",
        "export interface DocumentProgress",
        "export interface IngestStatusView",
        "export interface IngestRunSummary",
        "export interface RunContributions",
        "export interface EvidenceRef",
        // The continuation is one generated method per step of the host loop.
        "ingestStep(runId: string): Promise<IngestStep>;",
        "ingestAnswer(input: IngestAnswerInput): Promise<IngestStep>;",
        "ingestStatus(runId: string): Promise<IngestStatusView>;",
        "listIngestRuns(): Promise<(IngestRunSummary)[]>;",
        "runContributions(runId: string): Promise<RunContributions>;",
        // The role, step, reply and document vocabularies are the contract's strings.
        "export type IngestRole = \"access\" | \"extractor\" | \"reviewer\" | \"synthesis\";",
        "export type IngestStepKind = \"needs\" | \"finished\";",
        "export type RoleReplyKind = \"output\" | \"failed\";",
        "export type DocumentProgressState = \"settled\" | \"pending\" | \"uncertain\" | \"nothing_to_infer\" | \"failed\";",
        // A role call names its call and document and carries the fixed prompt, schema and payload.
        "callId: string;",
        "documentId?: string | null;",
        "role: IngestRole;",
        "systemPrompt: string;",
        "outputSchema: unknown;",
        "payload: string;",
        // A step is discriminated by `kind`; the other member is absent.
        "kind: IngestStepKind;",
        "request?: RoleRequest | null;",
        "status?: IngestStatusView | null;",
        // A reply carries exactly one of an output value or a failure detail.
        "value?: unknown | null;",
        "detail?: string | null;",
        "reply: RoleReply;",
        // Progress and the listing carry the contract's counts.
        "documents: (DocumentProgress)[];",
        "path?: string | null;",
        "state: DocumentProgressState;",
        "totalDocuments: number;",
        "settledDocuments: number;",
        "methodology: string;",
        "profileDigest?: string | null;",
        "memoryRecordIds: (string)[];",
        "knowledgeEntryIds: (string)[];",
        "cognitionAppendSeqs: (number)[];",
        "revisedCognitionAppendSeqs: (number)[];",
        // The three read views carry the settlement references, null before the contract.
        "evidence?: (EvidenceRef)[] | null;",
        "byteStart: number;",
        "byteEnd: number;",
        "digest: string;",
    ] {
        assert!(dts.contains(expected), "missing `{expected}` in:\n{dts}");
    }
}

fn assert_interface_fields(dts: &str, name: &str, fields: &[&str]) {
    let header = format!("export interface {name} {{");
    let mut lines = dts.lines().map(str::trim);
    assert!(lines.any(|line| line == header), "missing interface {name}");
    let body = lines.take_while(|line| !line.starts_with('}'));
    for &field in fields {
        assert!(
            body.clone().any(|line| line == field),
            "missing `{field}` in interface {name}"
        );
    }
}

#[test]
fn the_start_and_production_surface_is_declared() {
    let set = declarations();
    let dts = &set.declarations;
    assert_eq!(set.undocumented, Vec::<String>::new());
    for expected in [
        "export type ProductionKind = \"unfinished_setup\" | \"blank\" | \"readable\" | \"interrupted\" | \"unavailable\";",
        "startIngest(input: StartIngestRequest): Promise<IngestStep>;",
    ] {
        assert!(dts.contains(expected), "missing `{expected}` in:\n{dts}");
    }
    assert_interface_fields(
        dts,
        "SourcePin",
        &["entryId: string;", "version: number;", "digest: string;"],
    );
    assert_interface_fields(
        dts,
        "StartIngestRequest",
        &[
            "runId: string;",
            "import?: DocumentImportResult | null;",
            "sources?: (SourcePin)[] | null;",
            "sourceNote?: string | null;",
        ],
    );
    assert_interface_fields(dts, "MindInfo", &["production: ProductionStateView;"]);
    assert_interface_fields(
        dts,
        "ProductionStateView",
        &[
            "kind: ProductionKind;",
            "documentCount?: number | null;",
            "run?: IngestRunSummary | null;",
        ],
    );
}

#[test]
fn every_rejection_code_is_a_wire_string() {
    let dts = declarations().declarations;
    assert!(
        dts.contains("export type SpokeRejectCode = \"INVALID_INPUT\""),
        "{dts}"
    );
    for code in [
        "NOT_AUTHORIZED",
        "GRANT_REVOKED",
        "SPACE_FROZEN",
        "SUBJECT_FENCED",
        "CURSOR_INVALID",
        "IDEMPOTENCY_CONFLICT",
        "OUTCOME_UNCERTAIN",
        "REVISION_CONFLICT",
        "STORED_REVISION_STALE",
        "ADOPTION_ANCHOR_IMMUTABLE",
        "RECEIPT_EXPIRED",
    ] {
        assert!(
            dts.contains(&format!("\"{code}\"")),
            "missing rejection code `{code}` in:\n{dts}"
        );
    }
}
