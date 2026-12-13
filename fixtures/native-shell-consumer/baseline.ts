// The accepted viewer baseline (`fixtures/viewer-baseline`) driven through the generated
// `mindcore` declarations: the scripted host kept in `crates/mindcore-runtime/tests/
// viewer_baseline/corpus.rs` ported onto the public module, with no internal crate, no second
// expectation set and no model. `viewer-baseline.json` is generated from the annotation by
// `generate-viewer-baseline.mjs`; this module only indexes it and answers role calls from it.
import { expect } from "nsh/test";
import { MindcoreClient } from "mindcore";
import type {
  CognitionView,
  DocumentImportResult,
  DocumentProgressState,
  IngestRole,
  IngestStatusView,
  IngestStep,
  KnowledgeEntryView,
  MemoryRecordView,
  MindHandle,
  MindcoreRefusal,
  ProfileInput,
  RoleReply,
  RoleRequest,
} from "mindcore";
import raw from "./viewer-baseline.json";

export interface BaselineSpan {
  id: string;
  start: number;
  end: number;
  text: string;
  roles: string[];
  pm?: boolean;
}

export interface BaselineDecision {
  decision: string;
  quotes: string[];
  date: string | null;
}

export interface BaselineDocument {
  id: string;
  batch: string;
  path: string;
  bytes: number;
  text: string;
  spans: BaselineSpan[];
  access: Record<string, BaselineDecision>;
}

export interface BaselineItem {
  id: string;
  view: string;
  family: "memory" | "knowledge";
  date: string;
  text: string;
  facts: string[];
}

export interface BaselineJudgment {
  id: string;
  view: string;
  date: string;
  text: string;
  evidence: string[];
  supersedes?: string | null;
}

export interface BaselineCase {
  id: string;
  expect: "accept" | "refuse" | "unchanged";
  kind: "claim" | "judgment" | "documents" | "access";
  view: string;
  reason: string;
  document?: string;
  claim?: string;
  span?: string;
  judgment?: string;
  repeats?: string;
  as_of?: string;
  decision?: string;
  strip?: string[];
  evidence?: string[];
  variants?: Array<{
    why: string;
    anchors?: string[];
    raw_anchor?: string;
    raw_fact?: string;
    cites?: string[];
    seed?: string;
    document?: string;
  }>;
}

export interface BaselineView {
  id: string;
  name: string;
  tags: string[];
  description: string | null;
  aliases: string[];
}

interface Baseline {
  views: BaselineView[];
  documents: BaselineDocument[];
  items: BaselineItem[];
  judgments: BaselineJudgment[];
  cases: BaselineCase[];
}

const BASELINE = raw as unknown as Baseline;

/** One object member, or `undefined` when any step is missing or not an object. */
function member(value: unknown, ...path: string[]): unknown {
  let current = value;
  for (const key of path) {
    if (current === null || typeof current !== "object" || Array.isArray(current)) {
      return undefined;
    }
    current = (current as Record<string, unknown>)[key];
  }
  return current;
}

/** One value as a plain object, or `undefined`. */
export function objectOf(value: unknown): Record<string, unknown> | undefined {
  return value !== null && typeof value === "object" && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : undefined;
}

/** One value as an array; anything else is empty. */
function arrayOf(value: unknown): unknown[] {
  return Array.isArray(value) ? value : [];
}

/** One text member, or `undefined` when the member is not a string. */
export function memberText(value: unknown, ...path: string[]): string | undefined {
  const found = member(value, ...path);
  return typeof found === "string" ? found : undefined;
}

export function viewOf(id: string): BaselineView {
  const view = BASELINE.views.find((candidate) => candidate.id === id);
  if (!view) {
    throw new Error(`view ${id} is annotated`);
  }
  return view;
}

/** The definition a view's Mind is created from. */
export function profileInput(id: string): ProfileInput {
  const view = viewOf(id);
  return {
    name: view.name,
    tags: view.tags,
    description: view.description,
    aliases: view.aliases,
  };
}

export function documentOf(id: string): BaselineDocument {
  const document = BASELINE.documents.find((candidate) => candidate.id === id);
  if (!document) {
    throw new Error(`document ${id} is annotated`);
  }
  return document;
}

export function spanOf(spanId: string): { document: BaselineDocument; span: BaselineSpan } {
  for (const document of BASELINE.documents) {
    const span = document.spans.find((candidate) => candidate.id === spanId);
    if (span) {
      return { document, span };
    }
  }
  throw new Error(`span ${spanId} is annotated`);
}

export function itemOf(id: string): BaselineItem {
  const item = BASELINE.items.find((candidate) => candidate.id === id);
  if (!item) {
    throw new Error(`item ${id} is annotated`);
  }
  return item;
}

export function judgmentOf(id: string): BaselineJudgment {
  const judgment = BASELINE.judgments.find((candidate) => candidate.id === id);
  if (!judgment) {
    throw new Error(`judgment ${id} is annotated`);
  }
  return judgment;
}

export function caseOf(id: string): BaselineCase {
  const scripted = BASELINE.cases.find((candidate) => candidate.id === id);
  if (!scripted) {
    throw new Error(`case ${id} is annotated`);
  }
  return scripted;
}

/** Every document of one import batch, in annotation order. */
export function batchDocuments(batch: string): string[] {
  return BASELINE.documents
    .filter((document) => document.batch === batch)
    .map((document) => document.id);
}

export function decisionOf(documentId: string, view: string): BaselineDecision {
  const decision = documentOf(documentId).access[view];
  if (!decision) {
    throw new Error(`document ${documentId} has no decision for ${view}`);
  }
  return decision;
}

/** The annotated access answer: its decision, the full receipt quotes and its date quote. */
export function decisionValue(documentId: string, view: string) {
  const decision = decisionOf(documentId, view);
  return {
    access: decision.decision,
    anchors: decision.quotes.map((quote) => spanOf(quote).span.text),
    date_quote: decision.date === null ? null : spanOf(decision.date).span.text,
  };
}

/** How many times `needle` occurs in `haystack`, counting non-overlapping matches. */
function occurrences(haystack: string, needle: string): number {
  let count = 0;
  let from = 0;
  for (;;) {
    const at = haystack.indexOf(needle, from);
    if (at < 0) {
      return count;
    }
    count += 1;
    from = at + needle.length;
  }
}

/** The claim one annotated item makes, when the chunk really carries every fact it quotes. */
function claimValue(item: BaselineItem, chunk: string) {
  const facts: string[] = [];
  for (const fact of item.facts) {
    const span = spanOf(fact).span;
    if (occurrences(chunk, span.text) !== 1) {
      return null;
    }
    facts.push(span.text);
  }
  return {
    family: item.family,
    kind: item.family === "memory" ? "observation" : "condition",
    text: item.text,
    as_of: item.date,
    facts,
    prior: [],
  };
}

/**
 * The items one view settles from one chunk: only those whose whole fact set lies in that document
 * and whose every fact the chunk carries exactly once, because the library locates each fact
 * inside the window being read.
 */
export function claimsFor(view: string, documentId: string, chunk: string) {
  return BASELINE.items
    .filter((item) => item.view === view)
    .filter((item) => item.facts.every((fact) => spanOf(fact).document.id === documentId))
    .map((item) => claimValue(item, chunk))
    .filter((claim) => claim !== null);
}

/** The judgment target one judgment keeps across its revisions: the root of its supersession chain. */
export function targetOf(judgmentId: string): string {
  let current = judgmentOf(judgmentId);
  while (current.supersedes) {
    current = judgmentOf(current.supersedes);
  }
  return current.id;
}

/** One accepting review of the claims or judgments a call carried. */
function accepting(decided: unknown[]): unknown {
  return {
    decisions: decided.map((_, index) => ({ index, action: "accept", reason: "supported" })),
  };
}

interface Plan {
  entry: string;
  document: string;
  decision?: unknown;
}

interface Fault {
  role: IngestRole;
  document: string | null;
  reply: RoleReply | ((payload: Record<string, unknown>) => RoleReply);
  cause: string;
}

/** One role call the driver made, as the test reads it back. */
export interface Observed {
  role: IngestRole;
  document: string | null;
  callId: string;
}

/**
 * One baseline run scripted from the annotation: the access decision of its view, one claim per
 * annotated item a window carries, an accepting review, and the judgments the run is meant to
 * make. Every answer travels through `startIngest`, `ingestStep` and `ingestAnswer`, so the library
 * validates, journals and settles it; nothing here re-implements access, chunking or settlement.
 */
export class Script {
  /** Every annotated item this Mind settled, keyed by the annotation's own item id. */
  readonly items = new Map<string, string>();
  readonly observed: Observed[] = [];
  readonly refusals: MindcoreRefusal[] = [];
  readonly refusedAccessStates: DocumentProgressState[] = [];
  /** Every role call with the payload the driver sent, for the isolation assertions. */
  readonly callsWithPayload: Array<{
    request: RoleRequest;
    payload: Record<string, unknown>;
  }> = [];
  private readonly plans: Plan[];
  private readonly view: string;
  private judgmentIds: string[] = [];
  private explicitJudgments: unknown[] = [];
  private reopenEach = false;
  private readonly faults: Fault[] = [];

  private constructor(view: string, plans: Plan[]) {
    this.view = view;
    this.plans = plans;
  }

  /** One run over the documents an import admitted, in their declared order. */
  static over(view: string, imported: DocumentImportResult, documents: string[]): Script {
    if (imported.documents.length !== documents.length) {
      throw new Error(
        `the import admitted ${imported.documents.length} documents where ${documents.length} are named`,
      );
    }
    const plans = imported.documents.map((admitted, index) => {
      const document = documentOf(documents[index]);
      if ((admitted.path ?? null) !== document.path) {
        throw new Error(
          `the import admitted ${admitted.path} where ${document.id} declares ${document.path}`,
        );
      }
      return { entry: admitted.entryId, document: document.id };
    });
    return new Script(view, plans);
  }

  /** One run over a document whose bytes differ from the baseline, so its decision is supplied. */
  static variant(
    view: string,
    imported: DocumentImportResult,
    document: string,
    decision: unknown,
  ): Script {
    return new Script(
      view,
      imported.documents.map((admitted) => ({ entry: admitted.entryId, document, decision })),
    );
  }

  /** The judgments this run's synthesis proposes, by annotated id, in order. */
  withJudgments(ids: string[]): Script {
    this.judgmentIds = ids;
    return this;
  }

  /** Judgments whose answers the test already knows, such as a repeat of an earlier judgment. */
  withExplicitJudgments(judgments: unknown[]): Script {
    this.explicitJudgments = judgments;
    return this;
  }

  /** Close and reopen the handle after every answer, so the run proves it resumes from the journal. */
  reopeningEachAnswer(): Script {
    this.reopenEach = true;
    return this;
  }

  /** Queue one answer that must be refused, for one role and, when named, one document. */
  fault(role: IngestRole, document: string | null, cause: string, reply: Fault["reply"]): void {
    this.faults.push({
      role,
      document: document === null ? null : this.entryOf(document),
      cause,
      reply,
    });
  }

  /** The admitted document entry one annotated document settled under. */
  entryOf(document: string): string {
    const plan = this.plans.find((candidate) => candidate.document === document);
    if (!plan) {
      throw new Error(`document ${document} is in this run`);
    }
    return plan.entry;
  }

  /** The annotated document one admitted entry belongs to, or `null`. */
  documentOfEntry(entry: string | null): string | null {
    if (entry === null) {
      return null;
    }
    return this.plans.find((plan) => plan.entry === entry)?.document ?? null;
  }

  calls(role: IngestRole): Observed[] {
    return this.observed.filter((call) => call.role === role);
  }

  /** The state one document of this run reports, by its annotated name. */
  state(status: IngestStatusView, document: string): DocumentProgressState {
    const entry = this.entryOf(document);
    const progress = status.documents.find((candidate) => candidate.documentId === entry);
    if (!progress) {
      throw new Error(`the run reports document ${document}`);
    }
    return progress.state;
  }

  /** Drive the run to its finished status, answering every role call from the annotation. */
  async run(
    client: MindcoreClient,
    mindId: string,
    runId: string,
    imported: DocumentImportResult,
  ): Promise<IngestStatusView> {
    let handle = await client.openMind(mindId);
    try {
      let step: IngestStep = await handle.startIngest({ runId, import: imported, sourceNote: null });
      for (let round = 0; round < 4_000; round += 1) {
        if (step.kind === "finished") {
          expect(this.faults.length).toBe(0);
          if (!step.status) {
            throw new Error(`run ${runId} finished without a status`);
          }
          expect(step.status.runId).toBe(runId);
          expect(step.status.state).toBe("completed");
          return step.status;
        }
        const request = step.request;
        if (!request) {
          throw new Error(`run ${runId} asked for an answer without a request`);
        }
        const fault = this.faults[0];
        const expected = fault && fault.role === request.role &&
          fault.document === (request.documentId ?? null);
        const reply = this.reply(request, expected ? fault : undefined);
        const answer = { runId, callId: request.callId, reply };
        if (expected) {
          const refusal = await refused(handle.ingestAnswer(answer));
          expect(refusal.code).toBe("INVALID_INPUT");
          expect(refusal.message).toContain(fault.cause);
          this.refusals.push(refusal);
          this.faults.shift();
          if (request.role === "synthesis") {
            expect((await handle.runContributions(runId)).cognitionAppendSeqs).toEqual([]);
          }
          if (request.role === "access" && request.documentId) {
            const status = await handle.ingestStatus(runId);
            const progress = status.documents.find((row) => row.documentId === request.documentId);
            if (!progress) throw new Error(`missing access progress for ${request.callId}`);
            this.refusedAccessStates.push(progress.state);
          }
          const pending = await handle.ingestStep(runId);
          expect(pending).toEqual(step);
          step = pending;
          continue;
        }
        step = await handle.ingestAnswer(answer);
        if (this.reopenEach) {
          handle.close();
          handle = await client.openMind(mindId);
          const resumed = await handle.ingestStep(runId);
          expect(resumed).toEqual(step);
          step = resumed;
        }
      }
      throw new Error(`run ${runId} did not finish inside the scripted bound`);
    } finally {
      handle.close();
    }
  }

  /** The scripted answer to one role call. */
  reply(request: RoleRequest, fault?: Fault): RoleReply {
    const payload = objectOf(JSON.parse(request.payload)) ?? {};
    this.observed.push({
      role: request.role,
      document: request.documentId ?? null,
      callId: request.callId,
    });
    this.callsWithPayload.push({ request, payload });
    if (fault) {
      return typeof fault.reply === "function" ? fault.reply(payload) : fault.reply;
    }
    const document = this.documentOfEntry(request.documentId ?? null);
    switch (request.role) {
      case "access": {
        if (document === null) {
          throw new Error("an access call names its document");
        }
        const plan = this.plans.find((candidate) => candidate.document === document);
        if (!plan) {
          throw new Error(`the access document ${document} is in this run`);
        }
        return {
          kind: "output",
          value: plan.decision ?? decisionValue(document, this.view),
        };
      }
      case "extractor": {
        if (document === null) {
          throw new Error("an extractor call names its document");
        }
        const chunk = typeof payload.chunk_text === "string" ? payload.chunk_text : "";
        return { kind: "output", value: { claims: claimsFor(this.view, document, chunk) } };
      }
      case "reviewer": {
        const decided =
          request.documentId === null || request.documentId === undefined
            ? arrayOf(payload.judgments)
            : arrayOf(payload.claims);
        return { kind: "output", value: accepting(decided) };
      }
      case "synthesis":
        return { kind: "output", value: { judgments: this.judgments(payload) } };
    }
  }

  /** The judgments this batch makes, resolved against the items the payload carries. */
  private judgments(payload: Record<string, unknown>): unknown[] {
    if (this.explicitJudgments.length > 0) {
      return this.explicitJudgments;
    }
    const batch = arrayOf(payload.batch_items);
    const currents = arrayOf(payload.current_judgments);
    this.registerItems(batch);
    return this.judgmentIds.map((id) => {
      const judgment = judgmentOf(id);
      const evidence = judgment.evidence.map((cited) => {
        const text = itemOf(cited).text;
        const row = batch.find((candidate) => member(candidate, "text") === text);
        const runtimeId = memberText(row, "id");
        if (!runtimeId) {
          throw new Error(`judgment ${id} cites ${cited}, which this batch does not carry`);
        }
        return runtimeId;
      });
      const predecessor = judgment.supersedes ? judgmentOf(judgment.supersedes).text : null;
      const current = predecessor
        ? currents.find((candidate) => member(candidate, "statement") === predecessor)
        : undefined;
      return {
        target: targetOf(id),
        statement: judgment.text,
        as_of: judgment.date,
        supersedes: memberText(current, "id") ?? null,
        evidence,
      };
    });
  }

  /** Remember which runtime id each annotated item settled under, by its annotated statement. */
  private registerItems(batch: unknown[]): void {
    for (const row of batch) {
      const text = memberText(row, "text");
      const runtimeId = memberText(row, "id");
      if (!text || !runtimeId) {
        continue;
      }
      const annotated = BASELINE.items.find(
        (candidate) => candidate.text === text && candidate.view === this.view,
      );
      if (annotated) {
        this.items.set(annotated.id, runtimeId);
      }
    }
  }
}

export async function refused(operation: Promise<unknown>): Promise<MindcoreRefusal> {
  try {
    await operation;
  } catch (error) {
    return refusalOf(error);
  }
  throw new Error("expected a Mindcore refusal, but the operation succeeded");
}

/** The structured refusal a call threw. */
export function refusalOf(error: unknown): MindcoreRefusal {
  const refusal = MindcoreClient.parseRefusal(error);
  if (!refusal) {
    throw new Error(`not a Mindcore refusal: ${String(error)}`);
  }
  return refusal;
}

/** The authority's own reason code inside a refusal's details, when it carries one. */
export function refusalReason(refusal: MindcoreRefusal): string | undefined {
  return memberText(refusal.details, "reason");
}

/** The settlement provenance one settled view carries, wherever its anchor nests it. */
export function provenanceOf(settled: unknown): {
  sourceId: string | null;
  quoteSpan: Record<string, unknown>;
} {
  const sourceId = findText(settled, "source_id");
  const quoteSpan = findObject(settled, "quote_span");
  if (!quoteSpan) {
    throw new Error(`the settled item carries no quote span: ${JSON.stringify(settled)}`);
  }
  return { sourceId, quoteSpan };
}

function findText(value: unknown, name: string): string | null {
  const object = objectOf(value);
  if (object) {
    const found = object[name];
    if (typeof found === "string") {
      return found;
    }
    for (const nested of Object.values(object)) {
      const text = findText(nested, name);
      if (text !== null) {
        return text;
      }
    }
    return null;
  }
  for (const nested of arrayOf(value)) {
    const text = findText(nested, name);
    if (text !== null) {
      return text;
    }
  }
  return null;
}

function findObject(value: unknown, name: string): Record<string, unknown> | null {
  const object = objectOf(value);
  if (object) {
    const found = objectOf(object[name]);
    if (found) {
      return found;
    }
    for (const nested of Object.values(object)) {
      const hit = findObject(nested, name);
      if (hit) {
        return hit;
      }
    }
    return null;
  }
  for (const nested of arrayOf(value)) {
    const hit = findObject(nested, name);
    if (hit) {
      return hit;
    }
  }
  return null;
}

/** One committed judgment as `cognitionRead` answers it, found by its annotated statement. */
export function judgmentRecord(cognition: CognitionView, judgment: BaselineJudgment): Record<string, unknown> {
  for (const record of cognition.records) {
    const object = objectOf(record);
    if (object && memberText(object, "extensions", "mindcore", "statement") === judgment.text) {
      return object;
    }
  }
  throw new Error(`judgment ${judgment.id} is not in the cognition read`);
}

/** Each target's current record id, as the derived mind state selects it. */
export function currentSelection(cognition: CognitionView): Map<string, string> {
  const selected = new Map<string, string>();
  for (const item of arrayOf(member(cognition.mindState, "cognition", "items"))) {
    const target = memberText(item, "target", "target_id");
    const record = memberText(item, "selection", "selected_record_id");
    if (target && record) {
      selected.set(target, record);
    }
  }
  return selected;
}

/** The content digest the authority answers for one document's exact bytes. */
export async function digestOf(handle: MindHandle, documentId: string): Promise<string> {
  const document = documentOf(documentId);
  const [identity] = await handle.sourceIdentities({
    documents: [{ bytes: document.text, path: document.path }],
  });
  return identity.digest;
}

/** One pinned source version, asserted against the baseline's own bytes and display path. */
export async function assertPinnedSource(
  handle: MindHandle,
  documentId: string,
  entryId: string,
  version: number,
): Promise<void> {
  const document = documentOf(documentId);
  const view = await handle.readSource(entryId, version);
  expect(view.entryId).toBe(entryId);
  expect(view.version).toBe(version);
  expect(view.path).toBe(document.path);
  expect(view.bytes).toBe(document.text);
  expect(new TextEncoder().encode(view.bytes).length).toBe(document.bytes);
}

/** One fact span cut from the pinned bytes through the public passage read. */
export async function assertPassage(
  handle: MindHandle,
  entryId: string,
  version: number,
  span: BaselineSpan,
): Promise<void> {
  const passage = await handle.sourcePassage({
    entryId,
    version,
    byteStart: span.start,
    byteEnd: span.end,
  });
  expect(passage.text).toBe(span.text);
}

/**
 * One settled Knowledge item against the annotation: its statement, its date, and every fact's
 * document, version, exact byte range and content digest, replaying each passage from the pinned
 * bytes through the public reads.
 */
export async function assertKnowledgeItem(
  handle: MindHandle,
  item: BaselineItem,
  script: Script,
): Promise<void> {
  const id = script.items.get(item.id);
  if (!id) {
    throw new Error(`item ${item.id} did not settle`);
  }
  const entry: KnowledgeEntryView = await handle.knowledgeGet(id);
  expect(memberText(entry.body, "summary")).toBe(item.text);
  const entryId = script.entryOf(spanOf(item.facts[0]).document.id);
  await assertPinnedSource(handle, spanOf(item.facts[0]).document.id, entryId, 1);
  const evidence = entry.evidence;
  if (!evidence) {
    throw new Error(`item ${item.id} carries no evidence reference set`);
  }
  expect(evidence.length).toBe(item.facts.length);
  const factDocument = spanOf(item.facts[0]).document;
  const digest = await digestOf(handle, factDocument.id);
  item.facts.forEach((factId, index) => {
    const { document, span } = spanOf(factId);
    expect(document.id).toBe(factDocument.id);
    const reference = evidence[index];
    expect(reference.documentId).toBe(entryId);
    expect(reference.version).toBe(1);
    expect(reference.byteStart).toBe(span.start);
    expect(reference.byteEnd).toBe(span.end);
    expect(reference.digest).toBe(digest);
  });
  for (const factId of item.facts) {
    await assertPassage(handle, entryId, 1, spanOf(factId).span);
  }
  const provenance = provenanceOf(entry.sourceAnchor ?? entry);
  const first = spanOf(item.facts[0]).span;
  expect(provenance.sourceId).toBe(entryId);
  expect(provenance.quoteSpan.byte_start).toBe(first.start);
  expect(provenance.quoteSpan.byte_end).toBe(first.end);
  expect(provenance.quoteSpan.as_of).toBe(item.date);
}

/**
 * Every fact reference one committed judgment's cognition read carries: each cuts an annotated
 * fact of an item it cites, from the pinned version and its content digest.
 */
export async function assertJudgmentFacts(
  handle: MindHandle,
  judgment: BaselineJudgment,
  script: Script,
  record: Record<string, unknown>,
): Promise<void> {
  const references = arrayOf(record.evidence);
  if (references.length === 0) {
    throw new Error(`judgment ${judgment.id} carries no fact references`);
  }
  const expected = new Map<string, BaselineSpan>();
  for (const cited of judgment.evidence) {
    for (const factId of itemOf(cited).facts) {
      const { document, span } = spanOf(factId);
      expected.set(`${script.entryOf(document.id)}:${span.start}:${span.end}`, span);
    }
  }
  expect(references.length).toBe(expected.size);
  const digests = new Map<string, string>();
  for (const reference of references) {
    const documentId = memberText(reference, "documentId");
    const version = member(reference, "version");
    const byteStart = member(reference, "byteStart");
    const byteEnd = member(reference, "byteEnd");
    if (!documentId || typeof version !== "number" || typeof byteStart !== "number" || typeof byteEnd !== "number") {
      throw new Error(`judgment ${judgment.id} carries a malformed fact reference`);
    }
    const key = `${documentId}:${byteStart}:${byteEnd}`;
    const span = expected.get(key);
    if (!span) {
      throw new Error(`judgment ${judgment.id} references ${key}, which no cited fact covers`);
    }
    expected.delete(key);
    const document = spanOf(span.id).document;
    let digest = digests.get(document.id);
    if (!digest) {
      digest = await digestOf(handle, document.id);
      digests.set(document.id, digest);
    }
    expect(version).toBe(1);
    expect(member(reference, "digest")).toBe(digest);
    await assertPassage(handle, documentId, version, span);
  }
  expect(expected.size).toBe(0);
  const date = member(record, "extensions", "mindcore", "as_of_span");
  const dateDocument = memberText(date, "document_id");
  const byteStart = member(date, "byte_start");
  const byteEnd = member(date, "byte_end");
  const source = script.documentOfEntry(dateDocument ?? null);
  if (!dateDocument || !source || !digests.has(source) ||
      typeof byteStart !== "number" || typeof byteEnd !== "number") {
    throw new Error(`judgment ${judgment.id} has no date pointer into its cited sources`);
  }
  expect(member(date, "version")).toBe(1);
  expect(member(date, "digest")).toBe(digests.get(source));
  const passage = await handle.sourcePassage({ entryId: dateDocument, version: 1, byteStart, byteEnd });
  expect(passage.text).toBe(judgment.date);
}

/** One committed judgment against the annotation: target, statement, date, citations, predecessor. */
export function assertJudgment(
  cognition: CognitionView,
  judgment: BaselineJudgment,
  script: Script,
  supersedes: string | null,
): Record<string, unknown> {
  const record = judgmentRecord(cognition, judgment);
  expect(member(record, "target", "target_id")).toBe(targetOf(judgment.id));
  expect(member(record, "extensions", "mindcore", "as_of")).toBe(judgment.date);
  const citations = arrayOf(member(record, "basis", "evidence")).map((reference) =>
    memberText(reference, "id"),
  );
  const settled = judgment.evidence.map((cited) => script.items.get(cited));
  if (settled.some((id) => id === undefined)) {
    throw new Error(`judgment ${judgment.id} cites an item this Mind did not settle`);
  }
  expect(citations).toEqual(settled);
  expect(member(record, "extensions", "mindcore", "supersedes") ?? null).toBe(supersedes);
  expect(currentSelection(cognition).get(targetOf(judgment.id))).toBe(record.record_id);
  return record;
}

/** One settled Memory record by id, from a records list this handle answers. */
export function memoryRecord(records: MemoryRecordView[], id: string): MemoryRecordView {
  const record = records.find((candidate) => candidate.recordId === id);
  if (!record) {
    throw new Error(`the record ${id} is not in the records list`);
  }
  return record;
}

/**
 * One settled Memory item against the annotation: its statement, its date, and every fact's exact
 * byte range and content digest, replaying each passage from the pinned bytes.
 */
export async function assertMemoryItem(
  handle: MindHandle,
  records: MemoryRecordView[],
  item: BaselineItem,
  script: Script,
): Promise<void> {
  const id = script.items.get(item.id);
  if (!id) {
    throw new Error(`item ${item.id} did not settle`);
  }
  const record = memoryRecord(records, id);
  expect(memberText(record.content, "text")).toBe(item.text);
  const evidence = record.evidence;
  if (!evidence) {
    throw new Error(`item ${item.id} carries no evidence reference set`);
  }
  expect(evidence.length).toBe(item.facts.length);
  const factDocument = spanOf(item.facts[0]).document;
  const entryId = script.entryOf(factDocument.id);
  await assertPinnedSource(handle, factDocument.id, entryId, 1);
  const digest = await digestOf(handle, factDocument.id);
  item.facts.forEach((factId, index) => {
    const { document, span } = spanOf(factId);
    expect(document.id).toBe(factDocument.id);
    const reference = evidence[index];
    expect(reference.documentId).toBe(entryId);
    expect(reference.version).toBe(1);
    expect(reference.byteStart).toBe(span.start);
    expect(reference.byteEnd).toBe(span.end);
    expect(reference.digest).toBe(digest);
  });
  for (const factId of item.facts) {
    await assertPassage(handle, entryId, 1, spanOf(factId).span);
  }
  const provenance = provenanceOf(record.provenance);
  const first = spanOf(item.facts[0]).span;
  expect(provenance.sourceId).toBe(entryId);
  expect(provenance.quoteSpan.byte_start).toBe(first.start);
  expect(provenance.quoteSpan.byte_end).toBe(first.end);
  expect(provenance.quoteSpan.as_of).toBe(item.date);
}

export { BASELINE };
