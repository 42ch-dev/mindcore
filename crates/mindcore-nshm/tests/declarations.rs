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
        "export type OpenModeKind = \"read_write\" | \"read_only\" | \"auto\";",
        "export type AccessModeKind = \"read_write\" | \"shared_sqlite\" | \"read_only\";",
        "static open(options: OpenClientOptions): Promise<MindcoreClient>;",
        "static parseRefusal(error: unknown): MindcoreRefusal | null;",
        "get tenant(): string;",
        "get isClosed(): boolean;",
        "mode?: OpenModeKind | null;",
        "accessMode(): AccessModeKind;",
        "tryPromoteWriter(): Promise<AccessModeKind>;",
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
        "export interface KnowledgeEntryPageView",
        "export interface CognitionView",
        "export interface RecallInput",
        "export interface MemoryRecallPageView",
        "export interface RecordsListInput",
        "export interface MemoryRecordsPageView",
        "knowledgeGet(entryId: string, revision?: number | null): Promise<KnowledgeEntryView>;",
        "knowledgeListPage(options: KnowledgeListPageOptions): Promise<KnowledgeEntryPageView>;",
        "listRetiredKnowledge(limit: number, cursor?: string | null): Promise<KnowledgeRetiredPageView>;",
        "knowledgeHistory(entryId: string): Promise<KnowledgeHistoryChainView>;",
        "export interface KnowledgeRetiredEntryView",
        "export interface KnowledgeRetiredPageView",
        "export interface KnowledgeHistoryNodeView",
        "export interface KnowledgeHistoryChainView",
        "cognitionRead(): Promise<CognitionView | null>;",
        "recall(input: RecallInput): Promise<MemoryRecallPageView>;",
        "recordsList(input: RecordsListInput): Promise<MemoryRecordsPageView>;",
        "listCandidates(input: CandidatesListInput): Promise<MemoryCandidatesPageView>;",
        "assembleMindFrame(input: AssembleMindFrameInput): Promise<MindFrameView>;",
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
    for (name, fields) in [
        (
            "KnowledgeRetiredEntryView",
            "entryId: string; revision: number; supersededBy?: string | null;
             revokedAt?: string | null; entry: KnowledgeEntryView;",
        ),
        (
            "KnowledgeRetiredPageView",
            "entries: (KnowledgeRetiredEntryView)[]; nextCursor?: string | null;",
        ),
        (
            "KnowledgeHistoryNodeView",
            "entryId: string; revision: number; supersededBy?: string | null;
             revokedAt?: string | null; entry: KnowledgeEntryView; revisions: (number)[];",
        ),
        (
            "KnowledgeHistoryChainView",
            "entryId: string; nodes: (KnowledgeHistoryNodeView)[]; cycle: boolean; truncated: boolean;",
        ),
    ] {
        assert_interface_fields(dts, name, fields);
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
        "knowledgeReserve?: number | null;",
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
        "export interface ReviewWriteRequest",
        "export interface AbsorbWriteRequest",
        "export interface AbsorbCandidateView",
        "export interface AdoptWriteRequest",
        "export interface KnowledgePutWriteRequest",
        "export interface KnowledgePutCarrierWriteRequest",
        "export interface KnowledgeSupersedeWriteRequest",
        "export interface KnowledgeRevokeWriteRequest",
        "export interface KnowledgeRetireWriteResult",
        "export interface DocumentWriteRequest",
        "ensureSubject(input: EnsureSubjectInput): Promise<SubjectInfo>;",
        "capture(input: CaptureWriteRequest): Promise<CaptureWriteResult>;",
        "review(input: ReviewWriteRequest): Promise<ReviewWriteResult>;",
        "absorb(input: AbsorbWriteRequest): Promise<AbsorbWriteResult>;",
        "adopt(input: AdoptWriteRequest): Promise<AdoptWriteResult>;",
        "knowledgePut(input: KnowledgePutWriteRequest): Promise<KnowledgePutWriteResult>;",
        "knowledgePutCarrier(input: KnowledgePutCarrierWriteRequest): Promise<KnowledgePutWriteResult>;",
        "supersedeKnowledge(input: KnowledgeSupersedeWriteRequest): Promise<KnowledgeRetireWriteResult>;",
        "revokeKnowledge(input: KnowledgeRevokeWriteRequest): Promise<KnowledgeRetireWriteResult>;",
        "updateRecord(input: UpdateRecordWriteRequest): Promise<UpdateRecordWriteResult>;",
        "deleteRecord(input: DeleteRecordWriteRequest): Promise<DeleteRecordWriteResult>;",
        "export interface UpdateRecordWriteRequest",
        "export interface DeleteRecordWriteRequest",
        "export interface RecordWriteReceipt",
        "export interface UpdateRecordWriteResult",
        "export interface DeleteRecordWriteResult",
        "export interface WriteLintInput",
        "export interface WriteLintReportView",
        "export interface WriteLintViolationView",
        "export interface CognitionAppendInput",
        "export interface CognitionAppendResultView",
        "export type WriteLintKind = \"memory\" | \"knowledge\" | \"cognition\" | \"document\";",
        "writeDocument(input: DocumentWriteRequest): Promise<KnowledgePutWriteResult>;",
        "writeReceipt(query: WriteReceiptQuery): Promise<WriteReceipt>;",
        "lintWrite(input: WriteLintInput): Promise<WriteLintReportView>;",
        "cognitionAppend(input: CognitionAppendInput): Promise<CognitionAppendResultView>;",
        // The state and operation vocabularies are the wire's own strings.
        "export type WriteReceiptState = \"committed\" | \"incomplete\" | \"in_flight\" | \"unknown\" | \"failed\";",
        "export type WriteOperationKind = \"memory.capture\" | \"memory.candidates.review\" | \"memory.absorb\" | \"knowledge.put\" | \"knowledge.put_carrier\" | \"knowledge.supersede\" | \"knowledge.revoke\" | \"knowledge.adopt\" | \"knowledge.document.write\" | \"cognition.append\";",
        "candidateIds: (string)[];",
        "recordIds: (string)[];",
        "classified: number;",
        "subjectId: string;",
        "created: boolean;",
        "entry: KnowledgeEntryView;",
        // The write request carries the entry as the wire supplies it, open and untyped here.
        "entry: unknown;",
        "expectedBaseRevision?: number | null;",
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
fn the_promotion_and_pending_sweep_surface_is_declared() {
    let set = declarations();
    let dts = &set.declarations;
    assert_eq!(set.undocumented, Vec::<String>::new());
    for expected in [
        "export type SettlementPolicyKind = \"bounded_auto\" | \"human_review\";",
        "export type CognitiveTaskKind = \"absorb\" | \"consolidate\" | \"deliberate\" | \"rerank\" | \"route\" | \"ingest_extract\" | \"ingest_review\";",
        "export interface PromptExtensionInput",
        "export interface AbsorbPendingInput",
        "export interface AbsorbPendingStep",
        "export interface AbsorbPendingReportView",
        "export interface AbsorbPendingItemView",
        "export interface AbsorbEscalationView",
        "absorbPending(input: AbsorbPendingInput): Promise<AbsorbPendingReportView>;",
        "absorbPendingStep(input: AbsorbPendingInput): Promise<AbsorbPendingStep>;",
        "absorbPendingAnswer(input: AbsorbAnswerInput): Promise<AbsorbPendingStep>;",
    ] {
        assert!(dts.contains(expected), "missing `{expected}` in:\n{dts}");
    }
    for (name, fields) in [
        (
            "OpenClientOptions",
            "settlementPolicy?: SettlementPolicyKind | null; promptExtensions?: (PromptExtensionInput)[] | null;",
        ),
        (
            "PromptExtensionInput",
            "id: string; title: string; content: string; taskKinds?: (CognitiveTaskKind)[] | null;",
        ),
        (
            "AbsorbPendingInput",
            "idempotencyKey: string; subject: string; context?: string | null; maxCandidates?: number | null;",
        ),
        (
            "AbsorbPendingStep",
            "kind: ReasonerStepKind; request?: ReasonerStepRequest | null; result?: AbsorbPendingReportView | null; error?: MindcoreRefusal | null;",
        ),
        (
            "AbsorbPendingReportView",
            "items: (AbsorbPendingItemView)[]; hasMore: boolean;",
        ),
        (
            "AbsorbPendingItemView",
            "candidateId: string; outcome: AbsorbCandidateView; escalation?: AbsorbEscalationView | null;",
        ),
        (
            "AbsorbEscalationView",
            "candidateId: string; rationale: string; citedRecordIds: (string)[];",
        ),
    ] {
        assert_interface_fields(dts, name, fields);
    }
}

#[test]
fn the_consolidate_and_escalation_surface_is_declared() {
    let set = declarations();
    let dts = &set.declarations;
    assert_eq!(set.undocumented, Vec::<String>::new());
    for expected in [
        "export type ConsolidateTargetKind = \"knowledge\" | \"cognition\" | \"both\";",
        "export interface ConsolidateInput",
        "export interface ConsolidateEscalationView",
        "export interface ConsolidateItemOutcomeView",
        "export interface ConsolidateReportView",
        "export interface ConsolidateStep",
        "export interface ConsolidateAnswerInput",
        "export interface MindEscalationView",
        "consolidate(input: ConsolidateInput): Promise<ConsolidateReportView>;",
        "consolidateStep(input: ConsolidateInput): Promise<ConsolidateStep>;",
        "consolidateAnswer(input: ConsolidateAnswerInput): Promise<ConsolidateStep>;",
        "listEscalations(): Promise<(MindEscalationView)[]>;",
        "dismissEscalation(escalationId: string): Promise<MindEscalationView>;",
    ] {
        assert!(dts.contains(expected), "missing `{expected}` in:\n{dts}");
    }
    for (name, fields) in [
        (
            "ConsolidateInput",
            "idempotencyKey: string; subject: string; context?: string | null;
             maxRecords?: number | null; target?: ConsolidateTargetKind | null;
             cursor?: string | null;",
        ),
        (
            "ConsolidateEscalationView",
            "rationale: string; citedIds: (string)[]; proposedAction?: string | null;
             proposedDraft?: unknown | null;",
        ),
        (
            "ConsolidateItemOutcomeView",
            "kind: string; entryId?: string | null; supersededEntryId?: string | null;
             recordId?: string | null; citedRecordIds: (string)[]; citedIds: (string)[];
             escalation?: ConsolidateEscalationView | null;",
        ),
        (
            "ConsolidateReportView",
            "items: (ConsolidateItemOutcomeView)[]; settledKnowledgeIds: (string)[];
             supersededKnowledgeIds: (string)[]; settledCognitionIds: (string)[];
             escalations: (ConsolidateEscalationView)[]; hasMore: boolean;
             replayed: boolean; nextCursor?: string | null;",
        ),
        (
            "ConsolidateStep",
            "kind: ReasonerStepKind; request?: ReasonerStepRequest | null;
             result?: ConsolidateReportView | null; error?: MindcoreRefusal | null;",
        ),
        (
            "ConsolidateAnswerInput",
            "callId: string; verdict: unknown;",
        ),
        (
            "MindEscalationView",
            "escalationId: string; kind: string; subjectId: string;
             candidateId?: string | null; candidateRevision?: number | null;
             rationale: string; citedIds: (string)[]; proposedDraft?: unknown | null;",
        ),
        (
            "AbsorbPendingInput",
            "cursor?: string | null; skipEscalated?: boolean | null;",
        ),
        ("AbsorbPendingReportView", "nextCursor?: string | null;"),
    ] {
        assert_interface_fields(dts, name, fields);
    }
}

fn assert_interface_fields(dts: &str, name: &str, fields: &str) {
    let normalized = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
    let header = format!("export interface {name} {{");
    let mut lines = dts.lines().map(str::trim);
    assert!(lines.any(|line| line == header), "missing interface {name}");
    let mut body = lines
        .take_while(|line| !line.starts_with('}'))
        .collect::<Vec<_>>()
        .join(" ");
    while let Some(start) = body.find("/**") {
        let end = body[start + 3..]
            .find("*/")
            .map(|offset| start + 3 + offset + 2)
            .expect("a declaration doc comment closes");
        body.replace_range(start..end, " ");
    }
    let body = normalized(&body);
    let present: Vec<&str> = body.split_inclusive(';').map(str::trim).collect();
    for field in normalized(fields).split_inclusive(';').map(str::trim) {
        assert!(
            present.contains(&field),
            "missing `{field}` in interface {name}"
        );
    }
}

#[test]
fn interface_field_matching_ignores_source_line_wrapping() {
    let dts = "export interface Wrapped {\n  first: string;\n  second?: number |\n    null;\n}\n";
    assert_interface_fields(dts, "Wrapped", "first: string;\n  second?: number | null;");
}

#[test]
#[should_panic(expected = "missing `second: boolean;`")]
fn interface_field_matching_refuses_a_missing_field() {
    assert_interface_fields(
        "export interface Wrapped {\n  first: string;\n}\n",
        "Wrapped",
        "first: string; second: boolean;",
    );
}

#[test]
fn the_production_surface_is_declared() {
    let dts = &declarations().declarations;
    for expected in [
        "saveProfile(mindId: string, input: ProfileInput): Promise<ProfileView>;",
        "profile(): Promise<ProfileView | null>;",
        "sourceIdentities(input: SourceIdentityQuery): Promise<(SourceIdentity)[]>;",
        "importDocuments(input: DocumentImportRequest): Promise<DocumentImportResult>;",
        "readSource(entryId: string, version?: number | null): Promise<SourceDocumentView>;",
        "sourcePassage(input: PassageRequest): Promise<PassageView>;",
        "startIngest(input: StartIngestRequest): Promise<IngestStep>;",
        "ingestStep(runId: string): Promise<IngestStep>;",
        "ingestAnswer(input: IngestAnswerInput): Promise<IngestStep>;",
        "absorbStep(input: AbsorbWriteRequest): Promise<AbsorbStep>;",
        "absorbAnswer(input: AbsorbAnswerInput): Promise<AbsorbStep>;",
        "export interface AbsorbStep",
        "export interface AbsorbAnswerInput",
        "export interface ReasonerStepRequest",
        "export type ReasonerStepKind = \"needs\" | \"finished\";",
        "ingestStatus(runId: string): Promise<IngestStatusView>;",
        "listIngestRuns(): Promise<(IngestRunSummary)[]>;",
        "runContributions(runId: string): Promise<RunContributions>;",
        "export type ProductionKind = \"unfinished_setup\" | \"blank\" | \"readable\" | \"interrupted\" | \"unavailable\";",
        "export type IngestRole = \"access\" | \"extractor\" | \"reviewer\" | \"synthesis\";",
        "export type IngestStepKind = \"needs\" | \"finished\";",
        "export type RoleReplyKind = \"output\" | \"failed\";",
        "export type DocumentProgressState = \"settled\" | \"pending\" | \"uncertain\" | \"nothing_to_infer\" | \"failed\";",
        "search(query: string, limit: number, vector?: FrameVectorQuery | null): Promise<(SearchHitView)[]>;",
        "reindexVectors(): Promise<ReindexVectorsReportView>;",
        "export interface SearchHitView",
        "export interface ReindexVectorsReportView",
    ] {
        assert!(dts.contains(expected), "missing `{expected}`");
    }

    let profile =
        "name: string; tags: (string)[]; description?: string | null; aliases: (string)[];";
    let pin = "entryId: string; version: number; digest: string;";
    let source = "bytes: string; path?: string | null;";
    let receipt = "receipt: WriteReceipt;";
    let request_key = "idempotencyKey: string; requestDigest?: string | null;";
    let counts = "runId: string; state: string; totalDocuments: number; settledDocuments: number;";
    let evidence = "evidence?: (EvidenceRef)[] | null;";
    for (name, fields) in [
        ("ProfileInput", profile),
        ("ProfileView", profile),
        ("ProfileView", "profileDigest: string; savedAt: string;"),
        ("MindInfo", "production: ProductionStateView;"),
        (
            "ProductionStateView",
            "kind: ProductionKind; documentCount?: number | null; run?: IngestRunSummary | null;",
        ),
        ("SourceDocumentInput", source),
        ("SourceIdentityQuery", "documents: (SourceDocumentInput)[];"),
        (
            "SourceIdentity",
            "entryId: string; digest: string; present: boolean; analyzed: boolean;",
        ),
        (
            "DocumentImportRequest",
            "batchId: string; documents: (SourceDocumentInput)[];",
        ),
        ("DocumentImportResult", receipt),
        (
            "DocumentImportResult",
            "requestId: string; requestDigest: string; documents: (AdmittedDocument)[];",
        ),
        ("AdmittedDocument", pin),
        ("AdmittedDocument", "path?: string | null;"),
        ("SourceDocumentView", "entryId: string; version: number;"),
        ("SourceDocumentView", source),
        (
            "PassageRequest",
            "entryId: string; version: number; byteStart: number; byteEnd: number;",
        ),
        ("PassageView", "path?: string | null; text: string;"),
        ("SourcePin", pin),
        (
            "StartIngestRequest",
            "runId: string; import?: DocumentImportResult | null;
             sources?: (SourcePin)[] | null; sourceNote?: string | null;",
        ),
        (
            "RoleRequest",
            "callId: string; documentId?: string | null; role: IngestRole;
             systemPrompt: string; outputSchema: unknown; payload: string;",
        ),
        (
            "IngestStep",
            "kind: IngestStepKind; request?: RoleRequest | null; status?: IngestStatusView | null;",
        ),
        (
            "RoleReply",
            "kind: RoleReplyKind; value?: unknown | null; detail?: string | null;",
        ),
        (
            "IngestAnswerInput",
            "runId: string; callId: string; reply: RoleReply;",
        ),
        (
            "DocumentProgress",
            "documentId: string; version: number; path?: string | null; state: DocumentProgressState;",
        ),
        ("IngestStatusView", counts),
        ("IngestStatusView", "documents: (DocumentProgress)[];"),
        ("IngestRunSummary", counts),
        (
            "IngestRunSummary",
            "methodology: string; profileDigest?: string | null;",
        ),
        (
            "RunContributions",
            "runId: string; memoryRecordIds: (string)[]; knowledgeEntryIds: (string)[];
             cognitionAppendSeqs: (number)[]; revisedCognitionAppendSeqs: (number)[];",
        ),
        ("MemoryRecordView", evidence),
        ("KnowledgeEntryView", evidence),
        (
            "EvidenceRef",
            "documentId: string; version: number; byteStart: number; byteEnd: number; digest: string;",
        ),
        ("CaptureWriteResult", receipt),
        ("ReviewWriteResult", receipt),
        ("AbsorbWriteResult", receipt),
        ("AdoptWriteResult", receipt),
        ("KnowledgePutWriteResult", receipt),
        (
            "KnowledgeSupersedeWriteRequest",
            "idempotencyKey: string; entryId: string; expectedBaseRevision: number; supersedingEntryId: string;",
        ),
        (
            "KnowledgeRevokeWriteRequest",
            "idempotencyKey: string; entryId: string; expectedBaseRevision?: number | null;",
        ),
        (
            "KnowledgeRetireWriteResult",
            "entryId: string; revision: number; supersededBy?: string | null; receipt: WriteReceipt; replayed: boolean;",
        ),
        ("WriteReceiptQuery", request_key),
        ("WriteReceiptQuery", "operation: WriteOperationKind;"),
        ("WriteReceipt", request_key),
        (
            "WriteReceipt",
            "receiptId: string; state: WriteReceiptState; replayed: boolean;
             provenance: WriteProvenance; outcomes: (WriteTargetOutcome)[];
             failure?: MindcoreRefusal | null;",
        ),
        (
            "WriteProvenance",
            "principalId: string; mindId: string; operation: WriteOperationKind;
             artifactIds: (string)[]; committedRevision?: number | null;
             createdAt?: string | null; completedAt?: string | null;",
        ),
        ("WriteTargetOutcome", "published: boolean;"),
        (
            "UpdateRecordWriteRequest",
            "idempotencyKey: string; recordId: string; expectedRevision: number; content: unknown;",
        ),
        (
            "DeleteRecordWriteRequest",
            "idempotencyKey: string; recordId: string; expectedRevision: number;
             reason?: string | null;",
        ),
        (
            "RecordWriteReceipt",
            "receiptId: string; idempotencyKey: string; requestDigest: string; operation: string;
             state: WriteReceiptState; principalId: string; mindId: string;
             createdAt: string; completedAt: string;",
        ),
        (
            "UpdateRecordWriteResult",
            "recordId: string; revision: number; receipt: RecordWriteReceipt;",
        ),
        (
            "DeleteRecordWriteResult",
            "recordId: string; tombstoned: boolean; receipt: RecordWriteReceipt;",
        ),
        (
            "WriteLintViolationView",
            "rule: string; field: string; message: string; hint: string;",
        ),
        (
            "WriteLintReportView",
            "ok: boolean; violations: (WriteLintViolationView)[];",
        ),
        (
            "CognitionAppendInput",
            "record: unknown; expectedCarrierRevision: number; idempotencyKey: string;",
        ),
        (
            "CognitionAppendResultView",
            "recordId: string; carrierRevision: number; appendSeq: number;
             receipt: WriteReceipt; replayed: boolean;",
        ),
        (
            "ReasonerStepRequest",
            "callId: string; taskKind: string; systemPrompt: string;
             userPayload: string; outputSchema: unknown;",
        ),
        (
            "AbsorbStep",
            "kind: ReasonerStepKind; request?: ReasonerStepRequest | null;
             result?: AbsorbWriteResult | null; error?: MindcoreRefusal | null;",
        ),
        ("AbsorbAnswerInput", "callId: string; verdict: unknown;"),
        (
            "SearchHitView",
            "collection: string; entryId: string; version: number; sectionId: string;
             spanStart: number; spanEnd: number; spanDigest: string; score: number;",
        ),
        (
            "ReindexVectorsReportView",
            "documentSections: number; knowledgeEntries: number;
             memoryRecords: number; batches: number;",
        ),
    ] {
        assert_interface_fields(dts, name, fields);
    }
}

#[cfg(feature = "deliberation")]
#[test]
fn the_deliberation_surface_is_declared() {
    let set = declarations();
    assert_eq!(set.undocumented, Vec::<String>::new());
    let dts = &set.declarations;
    for expected in [
        "export interface DeliberateEvidenceInput",
        "export interface DeliberateInput",
        "export interface DeliberateOutcomeView",
        "export type DeliberateOutcomeKind = \"settled\" | \"needs_review\" | \"no_change\";",
        "deliberate(input: DeliberateInput): Promise<DeliberateOutcomeView>;",
        "deliberateStep(input: DeliberateInput): Promise<DeliberateStep>;",
        "deliberateAnswer(input: DeliberateAnswerInput): Promise<DeliberateStep>;",
        "export interface DeliberateStep",
        "export interface DeliberateAnswerInput",
    ] {
        assert!(dts.contains(expected), "missing `{expected}` in:\n{dts}");
    }
    for (name, fields) in [
        ("DeliberateEvidenceInput", "id: string; text: string;"),
        (
            "DeliberateInput",
            "target: unknown; evidence: (DeliberateEvidenceInput)[]; timeoutMs: number;
             idempotencyKey?: string | null;",
        ),
        (
            "DeliberateOutcomeView",
            "outcome: DeliberateOutcomeKind; verdict: unknown; record?: unknown | null; \
             draft?: unknown | null; mindStateVersion?: number | null; judgment: unknown;",
        ),
        (
            "DeliberateStep",
            "kind: ReasonerStepKind; request?: ReasonerStepRequest | null;
             result?: DeliberateOutcomeView | null; error?: MindcoreRefusal | null;",
        ),
        ("DeliberateAnswerInput", "callId: string; verdict: unknown;"),
    ] {
        assert_interface_fields(dts, name, fields);
    }
    // `setProviders` is a Rust-only seam and never crosses into the TS surface.
    assert!(
        !dts.contains("setProviders"),
        "the Rust-only provider seam must stay out of declarations:\n{dts}"
    );
}

#[test]
fn the_rust_only_embedder_seam_never_crosses_into_typescript() {
    let dts = declarations().declarations;
    let shipped = include_str!("../nsh-api/types/mindcore.d.ts");
    for surface in ["setEmbedder", "set_embedder"] {
        assert!(
            !dts.contains(surface),
            "generated declarations must omit `{surface}`:\n{dts}"
        );
        assert!(
            !shipped.contains(surface),
            "shipped mindcore.d.ts must omit `{surface}`"
        );
    }
}

#[cfg(not(feature = "deliberation"))]
#[test]
fn the_default_surface_omits_deliberation() {
    let set = declarations();
    assert_eq!(set.undocumented, Vec::<String>::new());
    let dts = &set.declarations;
    for absent in [
        "DeliberateEvidenceInput",
        "DeliberateInput",
        "DeliberateOutcomeView",
        "DeliberateOutcomeKind",
        "DeliberateStep",
        "DeliberateAnswerInput",
        "deliberate(",
        "deliberateStep(",
        "deliberateAnswer(",
        "setProviders",
        "setEmbedder",
        "set_embedder",
    ] {
        assert!(
            !dts.contains(absent),
            "default declarations must omit `{absent}`:\n{dts}"
        );
    }
}

#[test]
fn the_candidate_list_and_mind_frame_surfaces_are_declared() {
    let set = declarations();
    let dts = &set.declarations;
    assert_eq!(set.undocumented, Vec::<String>::new());
    for expected in [
        "export type CandidateStatusKind = \"pending\" | \"consumed\";",
        "export interface CandidatesListInput",
        "export interface MemoryCandidateView",
        "export interface MemoryCandidatesPageView",
        "export interface FrameEmbeddingIdentity",
        "export interface FrameVectorQuery",
        "export interface FrameRetrievalInput",
        "export interface AssembleMindFrameInput",
        "export interface FrameRuleView",
        "export interface FrameProcedureHandleView",
        "export interface FrameProcedureView",
        "export interface FrameTokenMeterView",
        "export interface FrameCompletenessFlagsView",
        "export interface MindFrameView",
        "export interface RetrievalReadinessView",
        "export type ChannelReadinessKind = \"served\" | \"unavailable\";",
        "listCandidates(input: CandidatesListInput): Promise<MemoryCandidatesPageView>;",
        "assembleMindFrame(input: AssembleMindFrameInput): Promise<MindFrameView>;",
    ] {
        assert!(dts.contains(expected), "missing `{expected}` in:\n{dts}");
    }
    for (name, fields) in [
        (
            "CandidatesListInput",
            "subjectId?: string | null; profileSubject?: boolean | null;
             status?: CandidateStatusKind | null; limit?: number | null;
             cursor?: string | null;",
        ),
        (
            "MemoryCandidateView",
            "candidateId: string; spaceId: string; subjectId: string;
             status: CandidateStatusKind; revision: number; captureScope: unknown;
             classification: unknown; provenance: unknown; proposed?: unknown | null;
             consumedBy?: unknown | null; contentDigest?: string | null;
             occurredAt?: string | null; expiresAt?: string | null;
             createdAt: string; extensions: unknown;",
        ),
        (
            "MemoryCandidatesPageView",
            "candidates: (MemoryCandidateView)[]; nextCursor?: string | null;",
        ),
        (
            "AssembleMindFrameInput",
            "recall: RecallInput; counterpartyId: string; sceneCtx: string;
             retrieval: FrameRetrievalInput; budget: number;
             minReserve?: number | null; now: string;
             hostExt?: unknown | null; watermark?: unknown | null;",
        ),
        (
            "FrameRetrievalInput",
            "text: string; query?: FrameVectorQuery | null; k: number; perDocumentCap: number;",
        ),
        (
            "FrameCompletenessFlagsView",
            "retrievalReadiness?: RetrievalReadinessView | null;",
        ),
        (
            "RetrievalReadinessView",
            "lexical: ChannelReadinessKind; vector: ChannelReadinessKind; truncated: number;",
        ),
        (
            "MindFrameView",
            "m0: string; m1: (FrameRuleView)[]; m1Proc: (FrameProcedureView)[];
             m2: (unknown)[]; mDelta: string; modHints: (string)[];
             completenessFlags: FrameCompletenessFlagsView; watermark: unknown;
             hostExtKeys: (string)[]; cognition?: unknown | null; facts: (unknown)[];",
        ),
    ] {
        assert_interface_fields(dts, name, fields);
    }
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
