// The Q05–Q07 lifecycle the `mindcore` nshm promises, driven through the declarations `nsh check`
// generates: no internal crate, no hand-written `.d.ts`, no window, no network, no provider.
import { expect, test } from "nsh/test";
import { MindcoreClient } from "mindcore";
import type { IngestStep, MemoryRecordView, MindHandle, OpenClientOptions, RoleRequest } from "mindcore";
import {
  BASELINE,
  Script,
  assertJudgment,
  assertJudgmentFacts,
  assertKnowledgeItem,
  assertMemoryItem,
  assertPassage,
  assertPinnedSource,
  batchDocuments,
  caseOf,
  claimsFor,
  decisionValue,
  documentOf,
  itemOf,
  judgmentOf,
  memberText,
  objectOf,
  profileInput,
  refused,
  refusalOf,
  refusalReason,
  spanOf,
  targetOf,
  viewOf,
} from "./baseline";

const TENANT = "tenant_one";
/** The seeded ordinary rows, past the 512-row list bound on their own. */
const SEEDED = 520;

/** A root of this run's own: the owner token is per physical database, so runs must not share. */
function freshRoot(): string {
  return `q07-authority-${Date.now()}-${Math.random().toString(36).slice(2)}`;
}

/**
 * The owner's options. `open` creates `<authorityRoot>/tenants/<tenant>/` before any write, so
 * the tenant directory doubles as the host-created journal root the staged review publishes into.
 */
function ownerOptions() {
  const authorityRoot = freshRoot();
  return {
    authorityRoot,
    tenant: TENANT,
    principalId: "caller_one",
    journalDir: `${authorityRoot}/tenants/${TENANT}`,
    // The host's one shared adoption source: `adopt` is usable exactly when the client carries it.
    adoptionRoute: { scopeId: "spc_shared", sourceCollection: "shared_source" },
  };
}

/** One ordinary Knowledge entry with the source anchor a public put carries. */
function knowledgeEntry(entryId: string, name: string) {
  return {
    schema_version: 1,
    entry_id: entryId,
    entry_type: "character",
    canonical_name: name,
    status: "confirmed",
    body: {},
    extensions: {},
    source_anchor: {
      schema_version: 1,
      source_id: `docs/${entryId}`,
      extensions: { mindcore: {} },
    },
  };
}

/** One capture body, anchored as a served caller sends it. */
function captureBody(key: string, text: string) {
  return {
    idempotencyKey: key,
    subject: "subject_one",
    text,
    extensions: {
      mindcore: {
        source_id: `docs/${key}`,
        quote_span: { start: 0, end: text.length },
      },
    },
  };
}

type PromotionOptions = Pick<OpenClientOptions, "settlementPolicy" | "promptExtensions">;

/** One client, Mind and subject opened for a promotion-surface test of its own. */
async function openPromotionClient(extra: PromotionOptions = {}) {
  const client = await MindcoreClient.open({ ...ownerOptions(), ...extra });
  const mind = await client.createMind({ displayName: "Promotion" });
  const handle = await client.openMind(mind.id);
  await handle.ensureSubject({ subjectId: "subject_one" });
  return { client, handle };
}

test("an empty caller is refused before the authority root is touched", async () => {
  // The root's parent is a file: any filesystem attempt would refuse differently.
  const authorityRoot = "nsh.json/authority";
  let thrown: unknown;
  try {
    await MindcoreClient.open({ authorityRoot, tenant: "tenant_one", principalId: "" });
  } catch (error) {
    thrown = error;
  }
  const refusal = refusalOf(thrown);
  expect(refusal.code).toBe("INVALID_INPUT");
  expect(refusal.message).toContain("principal");
  expect(refusal.details).toEqual({ reason: "PRINCIPAL_ID_INVALID", retry_class: "terminal" });
  expect(MindcoreClient.parseRefusal(new Error("plain"))).toBeNull();
});

test("an adoption route with no source is refused before the authority root is touched", async () => {
  const authorityRoot = "nsh.json/authority";
  let thrown: unknown;
  try {
    await MindcoreClient.open({
      authorityRoot,
      tenant: "tenant_one",
      principalId: "caller_one",
      adoptionRoute: { scopeId: "spc_shared", sourceCollection: "" },
    });
  } catch (error) {
    thrown = error;
  }
  const refusal = refusalOf(thrown);
  expect(refusal.code).toBe("INVALID_INPUT");
  expect(refusal.details).toEqual({
    reason: "ADOPTION_ROUTE_INVALID",
    retry_class: "terminal",
  });
});

test("a refusal the authority raised without details carries none", async () => {
  const client = await MindcoreClient.open({
    authorityRoot: freshRoot(),
    tenant: "tenant_one",
    principalId: "caller_one",
  });
  let thrown: unknown;
  try {
    await client.getMind("missing");
  } catch (error) {
    thrown = error;
  }
  // The authority raised this one without details: the refusal must not invent a `null` property.
  const refusal = refusalOf(thrown);
  expect(refusal.code).toBe("NOT_FOUND");
  expect("details" in refusal).toBe(false);
  expect(refusal.details).toBeUndefined();
  await client.close();
});

test("the deterministic journey writes, replays and pages past the collection bound", async () => {
  const client = await MindcoreClient.open(ownerOptions());
  const mind = await client.createMind({ mindId: "mind_journey", displayName: "Journey" });
  const handle = await client.openMind("mind_journey");
  expect(handle.principalId).toBe("caller_one");

  // ensureSubject → capture → review → recall.
  const subject = await handle.ensureSubject({ subjectId: "subject_one" });
  expect(subject.subjectId).toBe("subject_one");
  expect(subject.created).toBe(true);

  const captured = await handle.capture(captureBody("cap-1", "silver birch bark"));
  expect(captured.classified).toBe(1);
  expect(captured.candidateIds.length).toBe(1);
  expect(captured.receipt.state).toBe("committed");
  expect(captured.receipt.replayed).toBe(false);
  expect(captured.receipt.provenance.principalId).toBe("caller_one");
  expect(captured.receipt.provenance.mindId).toBe("mind_journey");

  // The repeated key replays the one candidate and its receipt instead of classifying again.
  const replayed = await handle.capture(captureBody("cap-1", "silver birch bark"));
  expect(replayed.candidateIds).toEqual(captured.candidateIds);
  expect(replayed.receipt.replayed).toBe(true);
  expect(replayed.receipt.receiptId).toBe(captured.receipt.receiptId);

  const reviewed = await handle.review({
    idempotencyKey: "rev-1",
    candidateId: captured.candidateIds[0],
    decision: { action: "promote" },
  });
  expect(reviewed.outcome).toBe("promoted");
  expect(reviewed.recordIds.length).toBe(1);
  expect(reviewed.receipt.state).toBe("committed");

  const recallInput = {
    subject: "subject_one",
    selection: { mode: "subject_all" },
    maxItems: 10,
  };
  const recalled = await handle.recall(recallInput);
  expect(recalled.records.map((record) => record.recordId)).toEqual(reviewed.recordIds);
  expect(recalled.records[0].subjectId).toBe("subject_one");

  // knowledgePut: one entry, its replay, and the same key carrying another request.
  const entry = knowledgeEntry("ke_journey_1", "the journey note");
  const first = await handle.knowledgePut({ idempotencyKey: "kp-1", entry });
  expect(first.entry.entryId).toBe("ke_journey_1");
  expect(first.entry.revision).toBe(1);
  expect(first.receipt.replayed).toBe(false);
  const replay = await handle.knowledgePut({ idempotencyKey: "kp-1", entry });
  expect(replay.receipt.replayed).toBe(true);
  expect(replay.receipt.receiptId).toBe(first.receipt.receiptId);
  expect(replay.entry.revision).toBe(1);

  let conflict: unknown;
  try {
    await handle.knowledgePut({
      idempotencyKey: "kp-1",
      entry: knowledgeEntry("ke_journey_1", "the changed note"),
    });
  } catch (error) {
    conflict = error;
  }
  const conflictRefusal = refusalOf(conflict);
  expect(conflictRefusal.code).toBe("IDEMPOTENCY_CONFLICT");
  expect(conflictRefusal.details).toEqual({
    reason: "REQUEST_DIGEST_MISMATCH",
    retry_class: "terminal",
  });

  const stored = await handle.knowledgeGet("ke_journey_1");
  expect(stored.canonicalName).toBe("the journey note");
  expect(stored.revision).toBe(1);

  // Seed past the 512-row list bound through the same exported write path.
  for (let index = 0; index < SEEDED; index += 1) {
    const id = `ke_seed_${index.toString().padStart(4, "0")}`;
    await handle.knowledgePut({
      idempotencyKey: `kp-seed-${index}`,
      entry: knowledgeEntry(id, `row ${index}`),
    });
  }

  // Every page traverses the collection exactly once: the carrier plus 1 + SEEDED rows.
  const expectedRows = SEEDED + 2;
  const listed: string[] = [];
  let cursor: string | null | undefined = null;
  do {
    const page = await handle.knowledgeListPage({ limit: 512, cursor });
    listed.push(...page.entries.map((row) => row.entryId));
    cursor = page.nextCursor;
  } while (cursor);
  expect(listed.length).toBe(expectedRows);
  expect(new Set(listed).size).toBe(expectedRows);
  expect(listed[0]).toBe(mind.carrierEntryId);
  expect(listed[listed.length - 1]).toBe(`ke_seed_${(SEEDED - 1).toString().padStart(4, "0")}`);

  // The page bound is the collection's: 0 and 513 are the caller's own refusal.
  for (const limit of [0, 513]) {
    let thrown: unknown;
    try {
      await handle.knowledgeListPage({ limit });
    } catch (error) {
      thrown = error;
    }
    const refusal = refusalOf(thrown);
    expect(refusal.code).toBe("INVALID_INPUT");
    expect(refusal.message).toContain("512");
  }

  // A cursor is an opaque string: one outside the authority's grammar is refused, never restarted.
  let malformed: unknown;
  try {
    await handle.knowledgeListPage({ limit: 2, cursor: "kp1.not-json" });
  } catch (error) {
    malformed = error;
  }
  expect(refusalOf(malformed).code).toBe("CURSOR_INVALID");

  // The context pack streams the same admitted rows except the registered carrier into its
  // Knowledge slot, page by page.
  const pack = await handle.recallContext({
    recall: recallInput,
    maxTokens: 2_000_000,
    knowledge: { pageSize: 512 },
  });
  expect(pack.knowledge.map((row) => row.entryId)).toEqual(
    listed.filter((entryId) => entryId !== mind.carrierEntryId),
  );
  expect(pack.records.map((record) => record.recordId)).toEqual(reviewed.recordIds);
  expect(pack.tokensUsed).toBeGreaterThan(0);

  // The same refusals cross the pack's bounded plan.
  let packCursor: unknown;
  try {
    await handle.recallContext({
      recall: recallInput,
      maxTokens: 2_000_000,
      knowledge: { pageSize: 2, cursor: "kp1.not-json" },
    });
  } catch (error) {
    packCursor = error;
  }
  expect(refusalOf(packCursor).code).toBe("CURSOR_INVALID");

  let packOver: unknown;
  try {
    await handle.recallContext({
      recall: recallInput,
      maxTokens: 2_000_000,
      knowledge: { pageSize: 513 },
    });
  } catch (error) {
    packOver = error;
  }
  const packRefusal = refusalOf(packOver);
  expect(packRefusal.code).toBe("INVALID_INPUT");
  expect(packRefusal.message).toContain("512");

  // The client carries the host's one adoption source, so `adopt` reaches the authority: the source
  // entry is absent, which is the authority's own answer rather than the unconfigured refusal.
  let absentSource: unknown;
  try {
    await handle.adopt({
      idempotencyKey: "adopt-absent",
      sourceScopeId: "spc_shared",
      sourceEntryId: "ke_absent",
      sourceRevision: 1,
    });
  } catch (error) {
    absentSource = error;
  }
  expect(refusalOf(absentSource).code).toBe("NOT_FOUND");

  // A cell principal opens its own granted handle over the owner's one store.
  let ungranted: unknown;
  try {
    await client.openMindAs("mind_journey", "cell_one");
  } catch (error) {
    ungranted = error;
  }
  expect(refusalOf(ungranted).code).toBe("NOT_FOUND");

  const issued = await handle.issueGrant({
    principalId: "cell_one",
    capabilities: ["knowledge_read", "knowledge_write"],
    idempotencyKey: "g-cell-1",
  });
  expect(issued.grantId.length).toBeGreaterThan(0);
  expect(issued.revision).toBe(1);

  const cell = await client.openMindAs("mind_journey", "cell_one");
  expect(cell.principalId).toBe("cell_one");
  expect(handle.principalId).toBe("caller_one");
  expect(handle.isClosed).toBe(false);

  const cellWrite = await cell.knowledgePut({
    idempotencyKey: "kp-cell-1",
    entry: knowledgeEntry("ke_cell_1", "the cell note"),
  });
  expect(cellWrite.receipt.provenance.principalId).toBe("cell_one");
  const cellHeld = await cell.writeReceipt({
    operation: "knowledge.put",
    idempotencyKey: "kp-cell-1",
  });
  expect(cellHeld.state).toBe("committed");
  expect(cellHeld.receiptId).toBe(cellWrite.receipt.receiptId);

  // Cross-principal lookups answer unknown and disclose neither the record nor its digest.
  const ownerLooking = await handle.writeReceipt({
    operation: "knowledge.put",
    idempotencyKey: "kp-cell-1",
  });
  expect(ownerLooking.state).toBe("unknown");
  expect(ownerLooking.requestDigest).toBeUndefined();
  expect(ownerLooking.provenance.artifactIds).toEqual([]);
  const cellLooking = await cell.writeReceipt({
    operation: "knowledge.put",
    idempotencyKey: "kp-1",
  });
  expect(cellLooking.state).toBe("unknown");
  expect(cellLooking.requestDigest).toBeUndefined();

  const grants = await handle.listGrants();
  const cellGrant = grants.grants.filter((grant) => grant.principalId === "cell_one")[0];
  expect(cellGrant.grantId).toBe(issued.grantId);
  expect(cellGrant.revision).toBe(1);
  expect(cellGrant.revokedAt ?? null).toBeNull();

  // The revocation refuses the next operation on the already-open cell handle, without reopening.
  const revoked = await handle.revokeGrant({
    grantId: cellGrant.grantId,
    expectedRevision: 1,
    idempotencyKey: "grv-1",
  });
  expect(revoked.revoked).toBe(true);
  expect(revoked.revision).toBe(2);

  let afterRevoke: unknown;
  try {
    await cell.knowledgeGet("ke_cell_1");
  } catch (error) {
    afterRevoke = error;
  }
  expect(refusalOf(afterRevoke).code).toBe("NOT_AUTHORIZED");
  let revokedOpen: unknown;
  try {
    await client.openMindAs("mind_journey", "cell_one");
  } catch (error) {
    revokedOpen = error;
  }
  expect(refusalOf(revokedOpen).code).toBe("NOT_FOUND");

  // The owner's handle still serves the shared Mind, and nothing judged cognition.
  const ownerRead = await handle.knowledgeGet("ke_cell_1");
  expect(ownerRead.canonicalName).toBe("the cell note");
  expect(await handle.cognitionRead()).toBeNull();

  cell.close();
  expect(cell.isClosed).toBe(true);
  expect(handle.isClosed).toBe(false);
  handle.close();
  await client.close();
});

test("two Minds live independently and the client reopens after close", async () => {
  const options = {
    authorityRoot: freshRoot(),
    tenant: "tenant_one",
    principalId: "caller_one",
  };
  const client = await MindcoreClient.open(options);
  expect(client.principalId).toBe("caller_one");
  expect(client.tenant).toBe("tenant_one");
  expect(client.isClosed).toBe(false);
  expect(await client.listMinds()).toEqual([]);

  const first = await client.createMind({ mindId: "mind_one", displayName: "First" });
  const second = await client.createMind({ mindId: "mind_two", displayName: "Second" });
  expect(first.id).toBe("mind_one");
  expect(first.displayName).toBe("First");
  expect(first.status).toBe("active");
  expect(first.carrierEntryId.length).toBeGreaterThan(0);
  expect(second.id).toBe("mind_two");

  const listed = await client.listMinds();
  expect(listed.map((mind) => mind.id).sort()).toEqual(["mind_one", "mind_two"]);

  const one = await client.openMind("mind_one");
  const two = await client.openMind("mind_two");
  expect(one.mindId).toBe("mind_one");
  expect(one.principalId).toBe("caller_one");
  expect(two.mindId).toBe("mind_two");

  // Without an `adoptionRoute` the exported method keeps its fixed refusal.
  let unconfigured: unknown;
  try {
    await two.adopt({
      idempotencyKey: "adopt-unconfigured",
      sourceScopeId: "spc_shared",
      sourceEntryId: "ke_absent",
      sourceRevision: 1,
    });
  } catch (error) {
    unconfigured = error;
  }
  expect(refusalOf(unconfigured).code).toBe("NOT_AUTHORIZED");

  // Closing one handle drops only its own Mind: the sibling and the client still serve.
  one.close();
  expect(one.isClosed).toBe(true);
  let closed: unknown;
  try {
    one.info();
  } catch (error) {
    closed = error;
  }
  expect(refusalOf(closed).details).toEqual({ reason: "HANDLE_CLOSED", retry_class: "terminal" });
  expect(two.isClosed).toBe(false);
  expect(two.info().id).toBe("mind_two");
  expect((await client.getMind("mind_two")).id).toBe("mind_two");

  // Closing the client releases the owner token; a cold reopen of the same root succeeds.
  await client.close();
  expect(client.isClosed).toBe(true);
  expect(two.isClosed).toBe(true);
  let afterClose: unknown;
  try {
    await client.listMinds();
  } catch (error) {
    afterClose = error;
  }
  expect(refusalOf(afterClose).code).toBe("INVALID_INPUT");

  const reopened = await MindcoreClient.open(options);
  expect((await reopened.listMinds()).map((mind) => mind.id).sort()).toEqual([
    "mind_one",
    "mind_two",
  ]);
  await reopened.close();
});

test("two Minds in one process keep their writes and reads isolated", async () => {
  const client = await MindcoreClient.open(ownerOptions());
  await client.createMind({ mindId: "mind_iso_one", displayName: "Iso One" });
  await client.createMind({ mindId: "mind_iso_two", displayName: "Iso Two" });
  const one = await client.openMind("mind_iso_one");
  const two = await client.openMind("mind_iso_two");

  // A Knowledge write in one Mind is readable only there.
  const written = await one.knowledgePut({
    idempotencyKey: "iso-kp-1",
    entry: knowledgeEntry("ke_iso_one", "one mind's note"),
  });
  expect(written.entry.entryId).toBe("ke_iso_one");
  expect((await one.knowledgeGet("ke_iso_one")).canonicalName).toBe("one mind's note");
  let missing: unknown;
  try {
    await two.knowledgeGet("ke_iso_one");
  } catch (error) {
    missing = error;
  }
  expect(refusalOf(missing).code).toBe("KNOWLEDGE_ENTRY_NOT_FOUND");
  const twoPage = await two.knowledgeListPage({ limit: 512 });
  expect(twoPage.entries.map((entry) => entry.entryId)).toEqual([two.carrierEntryId]);

  // A captured and promoted Memory record in one Mind is absent from its sibling.
  await one.ensureSubject({ subjectId: "subject_one" });
  await two.ensureSubject({ subjectId: "subject_one" });
  const captured = await one.capture(captureBody("iso-cap-1", "silver birch bark"));
  const reviewed = await one.review({
    idempotencyKey: "iso-rev-1",
    candidateId: captured.candidateIds[0],
    decision: { action: "promote" },
  });
  const recallInput = {
    subject: "subject_one",
    selection: { mode: "subject_all" },
    maxItems: 10,
  };
  const recalledOne = await one.recall(recallInput);
  expect(recalledOne.records.map((record) => record.recordId)).toEqual(reviewed.recordIds);
  const recalledTwo = await two.recall(recallInput);
  expect(recalledTwo.records).toEqual([]);

  one.close();
  two.close();
  await client.close();
});

test("an idempotent write replays one record and a changed payload conflicts", async () => {
  const client = await MindcoreClient.open(ownerOptions());
  await client.createMind({ mindId: "mind_idem", displayName: "Idem" });
  const handle = await client.openMind("mind_idem");
  await handle.ensureSubject({ subjectId: "subject_one" });

  const captured = await handle.capture(captureBody("idem-cap", "silver birch bark"));
  const replayedCapture = await handle.capture(captureBody("idem-cap", "silver birch bark"));
  expect(replayedCapture.receipt.replayed).toBe(true);
  expect(replayedCapture.receipt.receiptId).toBe(captured.receipt.receiptId);
  expect(replayedCapture.candidateIds).toEqual(captured.candidateIds);

  // The promoted record replays under its key without appending a second record.
  const second = await handle.capture(captureBody("idem-cap-2", "alpine fir"));
  const review = {
    idempotencyKey: "idem-rev",
    candidateId: captured.candidateIds[0],
    decision: { action: "promote" },
  };
  const settled = await handle.review(review);
  expect(settled.receipt.replayed).toBe(false);
  expect(settled.recordIds.length).toBe(1);
  const replayed = await handle.review(review);
  expect(replayed.receipt.replayed).toBe(true);
  expect(replayed.receipt.receiptId).toBe(settled.receipt.receiptId);
  expect(replayed.recordIds).toEqual(settled.recordIds);

  const recalled = await handle.recall({
    subject: "subject_one",
    selection: { mode: "subject_all" },
    maxItems: 10,
  });
  expect(recalled.records.map((record) => record.recordId)).toEqual(settled.recordIds);
  expect(recalled.records.length).toBe(1);

  let conflict: unknown;
  try {
    await handle.review({
      idempotencyKey: "idem-rev",
      candidateId: second.candidateIds[0],
      decision: { action: "promote" },
    });
  } catch (error) {
    conflict = error;
  }
  expect(refusalOf(conflict).code).toBe("IDEMPOTENCY_CONFLICT");

  // knowledgePut: the same key and payload replays one entry; another payload conflicts.
  const first = await handle.knowledgePut({
    idempotencyKey: "idem-kp",
    entry: knowledgeEntry("ke_idem", "first payload"),
  });
  const putReplay = await handle.knowledgePut({
    idempotencyKey: "idem-kp",
    entry: knowledgeEntry("ke_idem", "first payload"),
  });
  expect(putReplay.receipt.replayed).toBe(true);
  expect(putReplay.receipt.receiptId).toBe(first.receipt.receiptId);
  let putConflict: unknown;
  try {
    await handle.knowledgePut({
      idempotencyKey: "idem-kp",
      entry: knowledgeEntry("ke_idem", "different payload"),
    });
  } catch (error) {
    putConflict = error;
  }
  const refusal = refusalOf(putConflict);
  expect(refusal.code).toBe("IDEMPOTENCY_CONFLICT");
  expect(refusal.details).toEqual({
    reason: "REQUEST_DIGEST_MISMATCH",
    retry_class: "terminal",
  });
  const stored = await handle.knowledgeGet("ke_idem");
  expect(stored.canonicalName).toBe("first payload");
  expect(stored.revision).toBe(1);

  handle.close();
  await client.close();
});

test("an authority root or tenant outside the store root is refused and the journal root is never created", async () => {
  // A tenant token cannot escape <authorityRoot>/tenants: it is refused before any path is touched.
  const untouched = freshRoot();
  let escaped: unknown;
  try {
    await MindcoreClient.open({
      authorityRoot: untouched,
      tenant: "../escape",
      principalId: "caller_one",
    });
  } catch (error) {
    escaped = error;
  }
  const tenantRefusal = refusalOf(escaped);
  expect(tenantRefusal.code).toBe("INVALID_INPUT");
  expect(tenantRefusal.details).toEqual({
    reason: "TENANT_INVALID",
    retry_class: "terminal",
  });

  // A regular file is not a store root: the storage boundary refuses it without opening anything.
  let fileRoot: unknown;
  try {
    await MindcoreClient.open({
      authorityRoot: "nsh.json",
      tenant: TENANT,
      principalId: "caller_one",
    });
  } catch (error) {
    fileRoot = error;
  }
  const rootRefusal = refusalOf(fileRoot);
  expect(rootRefusal.code).toBe("INTERNAL_ERROR");
  expect(rootRefusal.message).toContain("could not be opened");

  // The module never creates the host-owned journal root: a path under the regular file cannot
  // exist, yet a client configured with it opens and serves a Mind.
  const client = await MindcoreClient.open({
    authorityRoot: freshRoot(),
    tenant: TENANT,
    principalId: "caller_one",
    journalDir: "nsh.json/journal",
  });
  await client.createMind({ mindId: "mind_journal_absent", displayName: "Journal Absent" });
  const handle = await client.openMind("mind_journal_absent");
  expect(handle.mindId).toBe("mind_journal_absent");
  handle.close();
  await client.close();
});

// ---------------------------------------------------------------------------------------------
// The accepted viewer baseline through the generated declarations: P1–P5, N1–N8, B1–B9 and the
// consumer column of integration contract §8. Every answer is scripted from the annotation; no
// model, process, provider or second expectation set takes part.
// ---------------------------------------------------------------------------------------------

/** One view's Mind: its annotated definition saved under the owner's live admin. */
async function annotatedMind(client: MindcoreClient, view: string, mindId: string): Promise<string> {
  await client.createMind({ mindId, displayName: viewOf(view).name });
  await client.saveProfile(mindId, profileInput(view));
  return mindId;
}

/** The pinned sources of the named documents, in declared order. */
function pinnedSources(documents: string[]) {
  return documents.map((id) => ({ bytes: documentOf(id).text, path: documentOf(id).path }));
}

async function importPinned(handle: MindHandle, batchId: string, documents: string[]) {
  return handle.importDocuments({ batchId, documents: pinnedSources(documents) });
}

/** Every Memory record the Mind's saved definition bound, page by page. */
async function recalledMemory(handle: MindHandle): Promise<MemoryRecordView[]> {
  const records: MemoryRecordView[] = [];
  let cursor: string | null | undefined = null;
  do {
    const page = await handle.recordsList({ profileSubject: true, limit: 100, cursor });
    records.push(...page.records);
    cursor = page.nextCursor;
  } while (cursor);
  return records;
}

function requestOf(step: IngestStep, role: RoleRequest["role"]) {
  if (step.kind !== "needs" || !step.request || step.request.role !== role) {
    throw new Error(`expected ${role}, got ${step.request?.role ?? step.kind}`);
  }
  return step.request;
}

async function expectEmptyRun(handle: MindHandle, runId: string) {
  expect(await handle.runContributions(runId)).toEqual({
    runId,
    memoryRecordIds: [],
    knowledgeEntryIds: [],
    cognitionAppendSeqs: [],
    revisedCognitionAppendSeqs: [],
  });
}

function batchIdOf(payload: Record<string, unknown>, text: string): string {
  const rows = payload.batch_items;
  if (!Array.isArray(rows)) throw new Error("missing synthesis batch");
  const id = memberText(rows.find((row) => memberText(row, "text") === text), "id");
  if (!id) throw new Error(`the synthesis batch has no item for ${text}`);
  return id;
}

/** One committed cognition record by id. */
function recordById(cognition: { records: unknown[] }, recordId: string) {
  const record = objectOf(
    cognition.records.find((candidate) => memberText(candidate, "record_id") === recordId),
  );
  if (!record) {
    throw new Error(`record ${recordId} is not in the cognition read`);
  }
  return record;
}

/** One current-view belief record, shaped as the cognitive carrier keeps it. */
function beliefRecord(carrierEntryId: string, mindId: string, recordId: string) {
  return {
    kind: "belief",
    order: 1,
    record_id: recordId,
    holder: { kind: "knowledge_entry", namespace: "mindcore", id: carrierEntryId },
    target: {
      carrier: { kind: "knowledge_entry", namespace: "mindcore", id: carrierEntryId },
      target_id: `prop_${recordId}`,
      kind: "proposition",
    },
    assessor: { kind: "principal", namespace: "mindcore", id: "caller_one" },
    assessor_role: "holder_self_report",
    basis: {
      kind: "evidence",
      evidence: [{ kind: "knowledge_entry", namespace: "mindcore", id: carrierEntryId }],
    },
    assessment_context: { context_id: mindId },
    assessed_at: "2026-11-20T09:00:00Z",
    effective_at: "2026-11-20T09:00:00Z",
    view: "current",
    q: {
      value: 0.8,
      assertion: "belief_attribution",
      method: "read_bound",
      calibration: "uncalibrated",
    },
    extensions: { mindcore: { run_id: "run.seeded", batch: 0 } },
  };
}

test(
  "the annotated views settle their items and judgments through the generated driver",
  async () => {
    const client = await MindcoreClient.open(ownerOptions());
    try {
      const october = batchDocuments("october");
      const november = batchDocuments("november");

      // A · 程野, October: D1, D3 and D4 settle; D2 and the library list are nothing to infer.
      const mindA = await annotatedMind(client, "A", "mind_a");
      const a = await client.openMind(mindA);
      const aOctoberImport = await importPinned(a, "batch.a.october", october);
      const aOctober = Script.over("A", aOctoberImport, october)
        .withJudgments(["cy-c1"])
        .reopeningEachAnswer();
      const aOctoberStatus = await aOctober.run(client, mindA, "run.a.october", aOctoberImport);
      expect(aOctoberStatus.state).toBe("completed");
      expect(aOctoberStatus.totalDocuments).toBe(7);
      expect(aOctoberStatus.settledDocuments).toBe(3);
      for (const id of ["D1", "D3", "D4"]) {
        expect(aOctober.state(aOctoberStatus, id)).toBe("settled");
      }
      for (const id of ["D2", "D5", "D6", "D7"]) {
        expect(aOctober.state(aOctoberStatus, id)).toBe("nothing_to_infer");
        expect(
          aOctober.calls("extractor").some((call) => call.document === aOctober.entryOf(id)),
        ).toBe(false);
      }
      // Reopening the handle after every answer asks no call twice.
      expect(new Set(aOctober.observed.map((call) => call.callId)).size).toBe(
        aOctober.observed.length,
      );
      const aOctoberContributions = await a.runContributions("run.a.october");
      expect(aOctoberContributions.memoryRecordIds.length).toBe(4);
      expect(aOctoberContributions.knowledgeEntryIds.length).toBe(2);
      expect(aOctoberContributions.cognitionAppendSeqs.length).toBe(1);
      expect(aOctoberContributions.revisedCognitionAppendSeqs.length).toBe(0);
      for (const id of ["cy-k1", "cy-k2"]) {
        await assertKnowledgeItem(a, itemOf(id), aOctober);
      }
      const aOctoberMemory = await recalledMemory(a);
      expect(aOctoberMemory.length).toBe(4);
      for (const id of ["cy-m1", "cy-m2", "cy-m3", "cy-m4"]) {
        await assertMemoryItem(a, aOctoberMemory, itemOf(id), aOctober);
      }
      await assertPinnedSource(a, "D1", aOctober.entryOf("D1"), 1);
      let cognition = await a.cognitionRead();
      if (!cognition) {
        throw new Error("A settled no cognition in October");
      }
      expect(cognition.records.length).toBe(1);
      const cyC1 = assertJudgment(cognition, judgmentOf("cy-c1"), aOctober, null);
      await assertJudgmentFacts(a, judgmentOf("cy-c1"), aOctober, cyC1);

      // A · November: D8, D9 and D10 settle, D11 has nothing to infer, and cy-c2 revises cy-c1.
      const aNovemberImport = await importPinned(a, "batch.a.november", november);
      const aNovember = Script.over("A", aNovemberImport, november).withJudgments(["cy-c2"]);
      const aNovemberStatus = await aNovember.run(client, mindA, "run.a.november", aNovemberImport);
      expect(aNovemberStatus.state).toBe("completed");
      expect(aNovemberStatus.totalDocuments).toBe(4);
      expect(aNovemberStatus.settledDocuments).toBe(3);
      for (const id of ["D8", "D9", "D10"]) {
        expect(aNovember.state(aNovemberStatus, id)).toBe("settled");
      }
      expect(aNovember.state(aNovemberStatus, "D11")).toBe("nothing_to_infer");
      for (const id of ["cy-k3", "cy-k4"]) {
        await assertKnowledgeItem(a, itemOf(id), aNovember);
      }
      const aNovemberMemory = await recalledMemory(a);
      expect(aNovemberMemory.length).toBe(7);
      for (const id of ["cy-m5", "cy-m6", "cy-m7"]) {
        await assertMemoryItem(a, aNovemberMemory, itemOf(id), aNovember);
      }
      const aNovemberContributions = await a.runContributions("run.a.november");
      expect(aNovemberContributions.memoryRecordIds.length).toBe(3);
      expect(aNovemberContributions.knowledgeEntryIds.length).toBe(2);
      expect(aNovemberContributions.cognitionAppendSeqs.length).toBe(1);
      expect(aNovemberContributions.revisedCognitionAppendSeqs.length).toBe(1);
      cognition = await a.cognitionRead();
      if (!cognition) {
        throw new Error("A holds no cognition after November");
      }
      expect(cognition.records.length).toBe(2);
      const cyC2 = assertJudgment(cognition, judgmentOf("cy-c2"), aNovember, String(cyC1.record_id));
      await assertJudgmentFacts(a, judgmentOf("cy-c2"), aNovember, cyC2);
      expect(recordById(cognition, String(cyC1.record_id))).toEqual(cyC1);
      await assertPinnedSource(a, "D10", aNovember.entryOf("D10"), 1);

      // The listing answers one methodology, one profile digest and each run's own identity.
      const aRuns = await a.listIngestRuns();
      expect(aRuns.map((run) => run.runId).sort()).toEqual(["run.a.november", "run.a.october"]);
      for (const run of aRuns) {
        expect(run.methodology).toBe("mindcore-perspective-v2");
        expect(run.profileDigest).toBeTruthy();
      }
      expect((await a.profile())?.name).toBe(viewOf("A").name);

      // B · 许棠, October: D1 is a mention in text, so it never reaches the extractor.
      const mindB = await annotatedMind(client, "B", "mind_b");
      const b = await client.openMind(mindB);
      const bOctoberImport = await importPinned(b, "batch.b.october", october);
      const bOctober = Script.over("B", bOctoberImport, october)
        .withJudgments(["xt-c1"])
        .reopeningEachAnswer();
      const bOctoberStatus = await bOctober.run(client, mindB, "run.b.october", bOctoberImport);
      expect(bOctoberStatus.state).toBe("completed");
      expect(bOctoberStatus.totalDocuments).toBe(7);
      expect(bOctoberStatus.settledDocuments).toBe(3);
      expect(bOctober.state(bOctoberStatus, "D1")).toBe("nothing_to_infer");
      expect(
        bOctober.calls("extractor").some((call) => call.document === bOctober.entryOf("D1")),
      ).toBe(false);
      for (const id of ["D2", "D3", "D4"]) {
        expect(bOctober.state(bOctoberStatus, id)).toBe("settled");
      }
      for (const id of ["D5", "D6", "D7"]) {
        expect(bOctober.state(bOctoberStatus, id)).toBe("nothing_to_infer");
      }
      expect(new Set(bOctober.observed.map((call) => call.callId)).size).toBe(
        bOctober.observed.length,
      );
      const bOctoberContributions = await b.runContributions("run.b.october");
      expect(bOctoberContributions.memoryRecordIds.length).toBe(5);
      expect(bOctoberContributions.knowledgeEntryIds.length).toBe(3);
      expect(bOctoberContributions.cognitionAppendSeqs.length).toBe(1);
      expect(bOctoberContributions.revisedCognitionAppendSeqs.length).toBe(0);
      for (const id of ["xt-k1", "xt-k2", "xt-k3"]) {
        await assertKnowledgeItem(b, itemOf(id), bOctober);
      }
      const bOctoberMemory = await recalledMemory(b);
      expect(bOctoberMemory.length).toBe(5);
      for (const id of ["xt-m1", "xt-m2", "xt-m3", "xt-m4", "xt-m8"]) {
        await assertMemoryItem(b, bOctoberMemory, itemOf(id), bOctober);
      }
      let bCognition = await b.cognitionRead();
      if (!bCognition) {
        throw new Error("B settled no cognition in October");
      }
      const xtC1 = assertJudgment(bCognition, judgmentOf("xt-c1"), bOctober, null);
      await assertJudgmentFacts(b, judgmentOf("xt-c1"), bOctober, xtC1);

      // B · November: xt-c2 revises xt-c1 and leaves the October record byte for byte.
      const bNovemberImport = await importPinned(b, "batch.b.november", november);
      const bNovember = Script.over("B", bNovemberImport, november).withJudgments(["xt-c2"]);
      const bNovemberStatus = await bNovember.run(client, mindB, "run.b.november", bNovemberImport);
      expect(bNovemberStatus.state).toBe("completed");
      expect(bNovemberStatus.totalDocuments).toBe(4);
      expect(bNovemberStatus.settledDocuments).toBe(3);
      expect(bNovember.state(bNovemberStatus, "D11")).toBe("nothing_to_infer");
      for (const id of ["xt-k4", "xt-k5"]) {
        await assertKnowledgeItem(b, itemOf(id), bNovember);
      }
      const bNovemberMemory = await recalledMemory(b);
      expect(bNovemberMemory.length).toBe(8);
      for (const id of ["xt-m5", "xt-m6", "xt-m7"]) {
        await assertMemoryItem(b, bNovemberMemory, itemOf(id), bNovember);
      }
      const bNovemberContributions = await b.runContributions("run.b.november");
      expect(bNovemberContributions.memoryRecordIds.length).toBe(3);
      expect(bNovemberContributions.knowledgeEntryIds.length).toBe(2);
      expect(bNovemberContributions.cognitionAppendSeqs.length).toBe(1);
      expect(bNovemberContributions.revisedCognitionAppendSeqs.length).toBe(1);
      bCognition = await b.cognitionRead();
      if (!bCognition) {
        throw new Error("B holds no cognition after November");
      }
      const xtC2 = assertJudgment(bCognition, judgmentOf("xt-c2"), bNovember, String(xtC1.record_id));
      await assertJudgmentFacts(b, judgmentOf("xt-c2"), bNovember, xtC2);
      expect(recordById(bCognition, String(xtC1.record_id))).toEqual(xtC1);

      // C · 白湖科考站, October: D1 and D2 are not the station's and no extractor call follows.
      const mindC = await annotatedMind(client, "C", "mind_c");
      const c = await client.openMind(mindC);
      const cOctoberImport = await importPinned(c, "batch.c.october", october);
      const cOctober = Script.over("C", cOctoberImport, october).withJudgments(["st-c1"]);
      const cOctoberStatus = await cOctober.run(client, mindC, "run.c.october", cOctoberImport);
      expect(cOctoberStatus.state).toBe("completed");
      expect(cOctoberStatus.settledDocuments).toBe(2);
      expect(cOctober.state(cOctoberStatus, "D1")).toBe("nothing_to_infer");
      expect(cOctober.state(cOctoberStatus, "D2")).toBe("nothing_to_infer");
      expect(cOctober.state(cOctoberStatus, "D3")).toBe("settled");
      expect(cOctober.state(cOctoberStatus, "D4")).toBe("settled");
      for (const id of ["D1", "D2"]) {
        expect(
          cOctober.calls("extractor").some((call) => call.document === cOctober.entryOf(id)),
        ).toBe(false);
      }
      const cOctoberContributions = await c.runContributions("run.c.october");
      const cOctoberMemory = await recalledMemory(c);
      expect(cOctoberMemory.length).toBe(2);
      for (const id of ["st-m1", "st-m2"]) {
        await assertMemoryItem(c, cOctoberMemory, itemOf(id), cOctober);
      }
      expect(cOctoberContributions.memoryRecordIds.length).toBe(2);
      expect(cOctoberContributions.knowledgeEntryIds.length).toBe(0);
      expect(cOctoberContributions.cognitionAppendSeqs.length).toBe(1);
      let cCognition = await c.cognitionRead();
      if (!cCognition) {
        throw new Error("C settled no cognition in October");
      }
      const stC1 = assertJudgment(cCognition, judgmentOf("st-c1"), cOctober, null);
      await assertJudgmentFacts(c, judgmentOf("st-c1"), cOctober, stC1);

      // C · November: every document settles and the station's two judgments commit.
      const cNovemberImport = await importPinned(c, "batch.c.november", november);
      const cNovember = Script.over("C", cNovemberImport, november).withJudgments([
        "st-c2",
        "st-c3",
      ]);
      const cNovemberStatus = await cNovember.run(client, mindC, "run.c.november", cNovemberImport);
      expect(cNovemberStatus.state).toBe("completed");
      expect(cNovemberStatus.totalDocuments).toBe(4);
      expect(cNovemberStatus.settledDocuments).toBe(4);
      await assertKnowledgeItem(c, itemOf("st-k1"), cNovember);
      const cNovemberMemory = await recalledMemory(c);
      expect(cNovemberMemory.length).toBe(5);
      for (const id of ["st-m3", "st-m4", "st-m5"]) {
        await assertMemoryItem(c, cNovemberMemory, itemOf(id), cNovember);
      }
      const cNovemberContributions = await c.runContributions("run.c.november");
      expect(cNovemberContributions.memoryRecordIds.length).toBe(3);
      expect(cNovemberContributions.knowledgeEntryIds.length).toBe(1);
      expect(cNovemberContributions.cognitionAppendSeqs.length).toBe(2);
      expect(cNovemberContributions.revisedCognitionAppendSeqs.length).toBe(1);
      cCognition = await c.cognitionRead();
      if (!cCognition) {
        throw new Error("C holds no cognition after November");
      }
      const stC2 = assertJudgment(cCognition, judgmentOf("st-c2"), cNovember, String(stC1.record_id));
      await assertJudgmentFacts(c, judgmentOf("st-c2"), cNovember, stC2);
      const stC3 = assertJudgment(cCognition, judgmentOf("st-c3"), cNovember, null);
      await assertJudgmentFacts(c, judgmentOf("st-c3"), cNovember, stC3);
      expect(recordById(cCognition, String(stC1.record_id))).toEqual(stC1);

      a.close();
      b.close();
      c.close();
    } finally {
      await client.close();
    }
  },
  300_000,
);

test(
  "a document without a receipt never reaches the extractor",
  async () => {
    const client = await MindcoreClient.open(ownerOptions());
    try {
      // N1: B's view of D1, which only names 许师傅 in 程野's private note.
      const mindB = await annotatedMind(client, "B", "mind_n1");
      const b = await client.openMind(mindB);
      const n1Import = await importPinned(b, "batch.n1", ["D1"]);
      const n1 = Script.over("B", n1Import, ["D1"]);
      const n1Status = await n1.run(client, mindB, "run.n1", n1Import);
      expect(n1.state(n1Status, "D1")).toBe("nothing_to_infer");
      expect(n1.calls("access").length).toBe(1);
      expect(n1.calls("extractor").length).toBe(0);
      expect(n1.calls("synthesis").length).toBe(1);
      await expectEmptyRun(b, n1Status.runId);

      // N2: A's view of D4 once the signed receipt line is gone.
      const mindA = await annotatedMind(client, "A", "mind_n2");
      const a = await client.openMind(mindA);
      const d4 = documentOf("D4");
      const receipt = spanOf("D4.4").span;
      const stripped =
        new TextDecoder()
          .decode(new TextEncoder().encode(d4.text).slice(0, receipt.start))
          .trimEnd() + "\n";
      const n2Import = await a.importDocuments({
        batchId: "batch.n2",
        documents: [{ bytes: stripped, path: d4.path }],
      });
      const n2 = Script.variant("A", n2Import, "D4", {
        access: caseOf("N2").decision ?? "none",
        anchors: [],
        date_quote: null,
      });
      const n2Status = await n2.run(client, mindA, "run.n2", n2Import);
      expect(n2.state(n2Status, "D4")).toBe("nothing_to_infer");
      expect(n2.calls("extractor").length).toBe(0);
      await expectEmptyRun(a, n2Status.runId);

      // N3: A's view of D2, 许棠's private duty log.
      const n3Import = await importPinned(a, "batch.n3", ["D2"]);
      const n3 = Script.over("A", n3Import, ["D2"]);
      const n3Status = await n3.run(client, mindA, "run.n3", n3Import);
      expect(n3.state(n3Status, "D2")).toBe("nothing_to_infer");
      expect(n3.calls("extractor").length).toBe(0);
      await expectEmptyRun(a, n3Status.runId);
      b.close();
      a.close();
    } finally {
      await client.close();
    }
  },
  180_000,
);

test(
  "a malformed access decision is refused and asked again",
  async () => {
    const client = await MindcoreClient.open(ownerOptions());
    try {
      const mindB = await annotatedMind(client, "B", "mind_n4");
      const b = await client.openMind(mindB);
      const imported = await importPinned(b, "batch.n4", ["D3"]);
      const script = Script.over("B", imported, ["D3"]);
      const dateQuote = spanOf("D3.t").span.text;
      const causes: Record<string, string> = {
        quote_missing: "needs at least one receipt quote",
        quote_absent: "receipt quote does not occur",
        quote_twice: "receipt quote occurs more than once",
      };
      for (const variant of caseOf("N4").variants ?? []) {
        script.fault("access", "D3", causes[variant.why], {
          kind: "output",
          value: {
            access: caseOf("N4").decision,
            anchors: variant.raw_anchor
              ? [variant.raw_anchor]
              : (variant.anchors ?? []).map((id) => spanOf(id).span.text),
            date_quote: dateQuote,
          },
        });
      }
      const status = await script.run(client, mindB, "run.n4", imported);
      expect(status.state).toBe("completed");
      expect(script.refusals.length).toBe(3);
      for (const refusal of script.refusals) {
        expect(refusal.code).toBe("INVALID_INPUT");
      }
      const accesses = script.observed
        .map((call, index) => ({ call, index }))
        .filter((row) => row.call.role === "access");
      const accepted = accesses[accesses.length - 1].index;
      expect(script.observed.slice(0, accepted).some((call) => call.role === "extractor")).toBe(
        false,
      );
      expect(script.state(status, "D3")).toBe("settled");
      await assertKnowledgeItem(b, itemOf("xt-k3"), script);
      expect(script.refusedAccessStates).toEqual(["uncertain", "uncertain", "uncertain"]);
      b.close();
    } finally {
      await client.close();
    }
  },
  180_000,
);

test(
  "a claim outside its window is refused",
  async () => {
    const client = await MindcoreClient.open(ownerOptions());
    try {
      const mindB = await annotatedMind(client, "B", "mind_n5");
      const b = await client.openMind(mindB);
      const imported = await importPinned(b, "batch.n5", ["D3"]);
      const script = Script.over("B", imported, ["D3"]);
      for (const variant of caseOf("N5").variants ?? []) {
        const cause = variant.why === "fact_absent"
          ? "fact does not occur in the chunk" : "fact occurs more than once in the chunk";
        script.fault("extractor", "D3", cause, {
          kind: "output",
          value: {
            claims: [
              {
                family: "memory",
                kind: "observation",
                text: "一条引用了不可定位原句的声称。",
                as_of: "10 月 22 日",
                facts: [variant.raw_fact ?? ""],
                prior: [],
              },
            ],
          },
        });
      }
      const status = await script.run(client, mindB, "run.n5", imported);
      expect(status.state).toBe("completed");
      expect(script.refusals.length).toBe(2);
      for (const refusal of script.refusals) {
        expect(refusal.code).toBe("INVALID_INPUT");
      }
      await assertKnowledgeItem(b, itemOf("xt-k3"), script);
      b.close();
    } finally {
      await client.close();
    }
  },
  180_000,
);

test(
  "a judgment date must be written in its evidence",
  async () => {
    const client = await MindcoreClient.open(ownerOptions());
    try {
      const mindB = await annotatedMind(client, "B", "mind_n6");
      const b = await client.openMind(mindB);
      const october = batchDocuments("october");
      const imported = await importPinned(b, "batch.n6", october);
      const script = Script.over("B", imported, october).withJudgments(["xt-c1"]);
      const statement = judgmentOf("xt-c1").text;
      const cited = ["xt-k3", "xt-m4"].map((id) => itemOf(id).text);
      const target = targetOf("xt-c1");
      const misplaced = caseOf("N6").as_of;
      script.fault("synthesis", null, "as_of date does not occur in the cited evidence", (payload) => {
        const evidence = cited.map((text) => batchIdOf(payload, text));
        return {
          kind: "output",
          value: {
            judgments: [{ target, statement, as_of: misplaced, supersedes: null, evidence }],
          },
        };
      });
      const status = await script.run(client, mindB, "run.n6", imported);
      expect(status.state).toBe("completed");
      expect(script.refusals.length).toBe(1);
      expect(script.refusals[0].code).toBe("INVALID_INPUT");
      const cognition = await b.cognitionRead();
      if (!cognition) {
        throw new Error("B settled no cognition");
      }
      // The committed judgment keeps the date its evidence states, not the refused one.
      const xtC1 = assertJudgment(cognition, judgmentOf("xt-c1"), script, null);
      expect((await b.runContributions(status.runId)).cognitionAppendSeqs).toEqual([0]);
      await assertJudgmentFacts(b, judgmentOf("xt-c1"), script, xtC1);
      b.close();
    } finally {
      await client.close();
    }
  },
  180_000,
);

test(
  "a judgment cannot cite another view's or an unsettled item",
  async () => {
    const client = await MindcoreClient.open(ownerOptions());
    try {
      const october = batchDocuments("october");
      const november = batchDocuments("november");

      // A settles cy-m1, which B's Mind must never accept as its own evidence.
      const mindA = await annotatedMind(client, "A", "mind_n7a");
      const a = await client.openMind(mindA);
      const aImport = await importPinned(a, "batch.n7.a", october);
      const aScript = Script.over("A", aImport, october).withJudgments(["cy-c1"]);
      await aScript.run(client, mindA, "run.n7.a", aImport);
      const foreign = aScript.items.get("cy-m1");
      if (!foreign) {
        throw new Error("A settled cy-m1");
      }

      const mindB = await annotatedMind(client, "B", "mind_n7b");
      const b = await client.openMind(mindB);
      const bOctoberImport = await importPinned(b, "batch.n7.b.october", october);
      const bOctober = Script.over("B", bOctoberImport, october).withJudgments(["xt-c1"]);
      await bOctober.run(client, mindB, "run.n7.b.october", bOctoberImport);
      let bCognition = await b.cognitionRead();
      if (!bCognition) {
        throw new Error("B settled no cognition in October");
      }
      const xtC1Id = String(assertJudgment(bCognition, judgmentOf("xt-c1"), bOctober, null).record_id);

      const bNovemberImport = await importPinned(b, "batch.n7.b.november", november);
      const script = Script.over("B", bNovemberImport, november).withJudgments(["xt-c2"]);
      const target = targetOf("xt-c2");
      const runId = "run.n7.b.november";
      const first = await b.startIngest({ runId, import: bNovemberImport });
      const access = requestOf(first, "access");
      expect(access.documentId).toBe(script.entryOf("D8"));
      const extraction = await b.ingestAnswer({
        runId, callId: access.callId, reply: script.reply(access),
      });
      const extractor = requestOf(extraction, "extractor");
      const review = await b.ingestAnswer({
        runId, callId: extractor.callId, reply: script.reply(extractor),
      });
      const reviewer = requestOf(review, "reviewer");
      expect(reviewer.documentId).toBe(script.entryOf("D8"));
      const candidate = caseOf("N7").variants?.find((row) => row.seed === "document_uncertain");
      const pending = candidate?.cites?.[0];
      if (!pending) throw new Error("N7 needs an uncertain candidate");
      expect(candidate?.document).toBe("D8");
      const claims = objectOf(JSON.parse(reviewer.payload))?.claims;
      if (!Array.isArray(claims)) throw new Error("no D8 claims to review");
      expect(claims.map((row: unknown) => memberText(row, "text"))).toEqual([itemOf(pending).text]);
      const again = await b.ingestAnswer({
        runId, callId: reviewer.callId, reply: { kind: "failed", detail: "review interrupted" },
      });
      expect(again).toEqual(review);
      expect(await b.ingestStep(runId)).toEqual(review);
      expect(script.state(await b.ingestStatus(runId), "D8")).toBe("uncertain");
      await expectEmptyRun(b, runId);
      expect(await b.cognitionRead()).toEqual(bCognition);
      const continued = await b.ingestAnswer({
        runId, callId: reviewer.callId, reply: {
          kind: "output",
          value: { decisions: [{ index: 0, action: "reject", reason: "unconfirmed" }] },
        },
      });
      expect(requestOf(continued, "access").documentId).toBe(script.entryOf("D9"));
      await expectEmptyRun(b, runId);

      // A rejected candidate has no runtime identifier. Its label is not an admitted reference.
      for (const id of [foreign, pending]) {
        script.fault("synthesis", null, `cites ${id}, which is not a settled item of this Mind`, (payload) => {
          expect(JSON.stringify(payload)).not.toContain(itemOf(pending).text);
          return {
            kind: "output",
            value: { judgments: [{
              target, statement: judgmentOf("xt-c2").text, as_of: judgmentOf("xt-c2").date,
              supersedes: xtC1Id, evidence: [id],
            }] },
          };
        });
      }
      // Two entries that are each a valid revision on their own, differing only in a statement,
      // both naming one target: the second must meet the duplicate-target guard.
      const firstTexts = judgmentOf("xt-c2").evidence.map((id) => itemOf(id).text);
      const secondText = itemOf("xt-k5").text;
      const firstStatement = judgmentOf("xt-c2").text;
      const firstAsOf = judgmentOf("xt-c2").date;
      script.fault("synthesis", null, "repeats target", (payload) => {
        return {
          kind: "output",
          value: {
            judgments: [
              {
                target,
                statement: firstStatement,
                as_of: firstAsOf,
                supersedes: xtC1Id,
                evidence: firstTexts.map((text) => batchIdOf(payload, text)),
              },
              {
                target,
                statement: "同批内重复目标的第二条。",
                as_of: "11 月 21 日",
                supersedes: xtC1Id,
                evidence: [batchIdOf(payload, secondText)],
              },
            ],
          },
        };
      });
      const status = await script.run(client, mindB, runId, bNovemberImport);
      expect(script.state(status, "D8")).toBe("nothing_to_infer");
      expect(script.items.has(pending)).toBe(false);
      expect(status.state).toBe("completed");
      expect(script.refusals.length).toBe(3);
      for (const refusal of script.refusals) {
        expect(refusal.code).toBe("INVALID_INPUT");
      }
      expect(script.refusals[0].message).toContain("not a settled item of this Mind");
      expect(script.refusals[1].message).toContain("not a settled item of this Mind");
      expect(script.refusals[2].message).toContain("repeats target");
      bCognition = await b.cognitionRead();
      if (!bCognition) {
        throw new Error("B holds no cognition after November");
      }
      const xtC2 = assertJudgment(bCognition, judgmentOf("xt-c2"), script, xtC1Id);
      await assertJudgmentFacts(b, judgmentOf("xt-c2"), script, xtC2);
      expect((await b.runContributions("run.n7.b.november")).cognitionAppendSeqs.length).toBe(1);
      expect(bCognition.records.length).toBe(2);
      a.close();
      b.close();
    } finally {
      await client.close();
    }
  },
  300_000,
);

test(
  "a repeated current judgment appends nothing",
  async () => {
    const client = await MindcoreClient.open(ownerOptions());
    try {
      const mindA = await annotatedMind(client, "A", "mind_n8");
      const a = await client.openMind(mindA);
      const october = batchDocuments("october");
      const november = batchDocuments("november");
      const aOctoberImport = await importPinned(a, "batch.n8.october", october);
      const aOctober = Script.over("A", aOctoberImport, october)
        .withJudgments(["cy-c1"])
        .reopeningEachAnswer();
      await aOctober.run(client, mindA, "run.n8.october", aOctoberImport);
      const aNovemberImport = await importPinned(a, "batch.n8.november", november);
      const aNovember = Script.over("A", aNovemberImport, november).withJudgments(["cy-c2"]);
      await aNovember.run(client, mindA, "run.n8.november", aNovemberImport);
      const scenario = caseOf("N8");
      if (!scenario.repeats || !scenario.evidence) throw new Error("missing N8 evidence");
      const prior = scenario.evidence.map((id) => {
        const runtime = aOctober.items.get(id);
        if (!runtime) throw new Error(`${id} was not settled in October`);
        return runtime;
      });
      const evidence = judgmentOf(scenario.repeats).evidence.map((id) => {
        const runtime = aNovember.items.get(id);
        if (!runtime) {
          throw new Error(`${id} settled in the November run`);
        }
        return runtime;
      });
      const before = await a.cognitionRead();
      if (!before) {
        throw new Error("A holds no cognition before the repeat");
      }

      // A document with nothing to infer still closes the run's judgment leg: the repeat is judged
      // against the current judgment and writes nothing.
      const quietImport = await a.importDocuments({
        batchId: "batch.n8.quiet",
        documents: [{ bytes: "设备清单\n\n梯子两把。\n", path: "备注/设备清单.md" }],
      });
      const repeat = {
        target: targetOf("cy-c2"),
        statement: judgmentOf("cy-c2").text,
        as_of: judgmentOf("cy-c2").date,
        supersedes: null,
        evidence,
      };
      const quiet = Script.variant("A", quietImport, "D5", {
        access: "none",
        anchors: [],
        date_quote: null,
      }).withExplicitJudgments([repeat]);
      // Superseded citations are absent from the batch's admitted items.
      const cause = `cites ${prior[0]}, which is not a settled item of this Mind`;
      quiet.fault("synthesis", null, cause, (payload) => {
        const currents = payload.current_judgments;
        if (!Array.isArray(currents)) throw new Error("missing current judgments");
        expect(currents.length).toBe(1);
        expect(objectOf(currents[0])?.evidence).toEqual(evidence);
        for (const id of prior) expect(JSON.stringify(payload)).not.toContain(id);
        return { kind: "output", value: { judgments: [{ ...repeat, evidence: prior }] } };
      });
      const status = await quiet.run(client, mindA, "run.n8.quiet", quietImport);
      expect(status.state).toBe("completed");
      expect(quiet.refusals.length).toBe(1);
      const after = await a.cognitionRead();
      if (!after) {
        throw new Error("A holds no cognition after the repeat");
      }
      expect(after).toEqual(before);
      const contributions = await a.runContributions("run.n8.quiet");
      expect(contributions.cognitionAppendSeqs.length).toBe(0);
      expect(contributions.revisedCognitionAppendSeqs.length).toBe(0);
      expect(quiet.calls("synthesis").length).toBe(2);
      expect(quiet.calls("reviewer").length).toBe(1);
      a.close();
    } finally {
      await client.close();
    }
  },
  300_000,
);

test(
  "the same bytes under another path are one analyzed document",
  async () => {
    const client = await MindcoreClient.open(ownerOptions());
    try {
      const mindA = await annotatedMind(client, "A", "mind_b7");
      const a = await client.openMind(mindA);
      const bytes = documentOf("D1").text;
      const aliases = [
        { bytes, path: documentOf("D1").path },
        { bytes, path: "副本/观测日志-10月20日.md" },
      ];
      const before = await a.sourceIdentities({ documents: aliases });
      expect(before.length).toBe(2);
      const identity = before[0].entryId;
      for (const row of before) {
        expect(row.entryId).toBe(identity);
        expect(row.present).toBe(false);
        expect(row.analyzed).toBe(false);
      }
      const imported = await a.importDocuments({ batchId: "batch.b7", documents: aliases });
      expect(imported.documents.length).toBe(1);
      expect(imported.documents[0].entryId).toBe(identity);
      const script = Script.over("A", imported, ["D1"]);
      const status = await script.run(client, mindA, "run.b7", imported);
      expect(script.state(status, "D1")).toBe("settled");
      const after = await a.sourceIdentities({ documents: aliases });
      expect(after.length).toBe(2);
      for (const row of after) {
        expect(row.entryId).toBe(identity);
        expect(row.present).toBe(true);
        expect(row.analyzed).toBe(true);
      }
      const view = await a.readSource(identity, null);
      expect(view.path).toBe(documentOf("D1").path);
      expect(view.bytes).toBe(bytes);
      const changed = [{ path: view.path, bytes: documentOf("D8").text }];
      const [fresh] = await a.sourceIdentities({ documents: changed });
      expect(fresh.entryId).not.toBe(identity);
      expect(fresh.present).toBe(false);
      expect(fresh.analyzed).toBe(false);
      const replacement = await a.importDocuments({ batchId: "batch.b7.changed", documents: changed });
      const changedScript = Script.variant("A", replacement, "D8", decisionValue("D8", "A"));
      const changedStatus = await changedScript.run(client, mindA, "run.b7.changed", replacement);
      expect(changedScript.state(changedStatus, "D8")).toBe("settled");
      expect((await a.sourceIdentities({ documents: changed }))[0].analyzed).toBe(true);
      expect(await a.readSource(identity, 1)).toEqual(view);
      a.close();
    } finally {
      await client.close();
    }
  },
  180_000,
);

test(
  "reselecting October and then D1-D8 analyzes only D8 for each perspective",
  async () => {
    const client = await MindcoreClient.open(ownerOptions());
    try {
      const october = batchDocuments("october");
      const november = batchDocuments("november");
      for (const [view, initial, memory] of [
        ["A", "cy-c1", "cy-m5"], ["B", "xt-c1", "xt-m5"], ["C", "st-c1", "st-m3"],
      ]) {
        const mind = await annotatedMind(client, view, `mind_overlap_${view.toLowerCase()}`);
        const handle = await client.openMind(mind);
        const imported = await importPinned(handle, "batch.october", october);
        const first = Script.over(view, imported, october).withJudgments([initial]);
        await first.run(client, mind, "run.october", imported);
        const prior = await handle.cognitionRead();
        const priorRows = await recalledMemory(handle);
        const priorKnowledge = await handle.knowledgeListPage({ limit: 512 });
        const previous = await handle.runContributions("run.october");
        const select = async (ids: string[]) => {
          const states = await handle.sourceIdentities({ documents: pinnedSources(ids) });
          expect(states.length).toBe(ids.length);
          return ids.filter((_, index) => !states[index].analyzed);
        };
        expect(await select(october)).toEqual([]);
        expect(await handle.listIngestRuns()).toHaveLength(1);
        expect(await recalledMemory(handle)).toEqual(priorRows);
        expect(await handle.knowledgeListPage({ limit: 512 })).toEqual(priorKnowledge);
        const overlap = await select([...october, "D8"]);
        expect(overlap).toEqual(["D8"]);
        const fresh = await importPinned(handle, "batch.overlap", overlap);
        const added = Script.over(view, fresh, overlap);
        const status = await added.run(client, mind, "run.overlap", fresh);
        expect(status.totalDocuments).toBe(1);
        expect(added.state(status, "D8")).toBe("settled");
        const delta = await handle.runContributions(status.runId);
        expect(delta.memoryRecordIds).toEqual([added.items.get(memory)]);
        expect(delta.knowledgeEntryIds).toEqual(view === "A" ? [added.items.get("cy-k3")] : []);
        expect(delta.cognitionAppendSeqs).toEqual([]);
        const remaining = await select(november);
        expect(remaining).toEqual(["D9", "D10", "D11"]);
        const rest = await importPinned(handle, "batch.rest", remaining);
        const last = Script.over(view, rest, remaining);
        await last.run(client, mind, "run.rest", rest);
        expect(await select([...october, ...november])).toEqual([]);
        expect(await handle.runContributions("run.october")).toEqual(previous);
        expect(await handle.cognitionRead()).toEqual(prior);
        const rows = await recalledMemory(handle);
        for (const row of priorRows) expect(rows).toContainEqual(row);
        expect(rows.filter((row) => memberText(row.content, "text") === itemOf(memory).text).length).toBe(1);
        await assertMemoryItem(handle, rows, itemOf(memory), added);
        if (view === "A") {
          await assertKnowledgeItem(handle, itemOf("cy-k3"), added);
          const page = await handle.knowledgeListPage({ limit: 512 });
          expect(page.entries.filter((row) => memberText(row.body, "summary") === itemOf("cy-k3").text).length).toBe(1);
        }
        handle.close();
      }
    } finally {
      await client.close();
    }
  },
  300_000,
);

test(
  "D5-D7 alone produce no items or judgments in any perspective",
  async () => {
    const client = await MindcoreClient.open(ownerOptions());
    try {
      for (const { id } of BASELINE.views) {
        const mind = await annotatedMind(client, id, `mind_empty_${id.toLowerCase()}`);
        const handle = await client.openMind(mind);
        const ids = ["D5", "D6", "D7"];
        const imported = await importPinned(handle, "batch.empty", ids);
        const script = Script.over(id, imported, ids);
        const status = await script.run(client, mind, "run.empty", imported);
        expect(status.documents.map((row) => row.state)).toEqual(ids.map(() => "nothing_to_infer"));
        expect(script.calls("extractor")).toEqual([]);
        await expectEmptyRun(handle, status.runId);
        expect(await handle.cognitionRead()).toBeNull();
        expect(await recalledMemory(handle)).toEqual([]);
        handle.close();
      }
    } finally {
      await client.close();
    }
  },
  180_000,
);

test(
  "an uncertain document settles once on retry",
  async () => {
    const client = await MindcoreClient.open(ownerOptions());
    try {
      const mindA = await annotatedMind(client, "A", "mind_b9");
      const a = await client.openMind(mindA);
      const november = batchDocuments("november");
      const imported = await importPinned(a, "batch.b9", november);
      const script = Script.over("A", imported, november).withJudgments(["cy-c2"]);

      const first = await a.startIngest({ runId: "run.b9", import: imported, sourceNote: null });
      expect(await a.ingestStep("run.b9")).toEqual(first);
      expect(first.kind).toBe("needs");
      expect(first.request?.role).toBe("access");
      expect(first.request?.documentId).toBe(script.entryOf("D8"));
      const callId = first.request?.callId;
      if (!callId) {
        throw new Error("the first step names no call");
      }
      const askedAgain = await a.ingestAnswer({
        runId: "run.b9",
        callId,
        reply: { kind: "failed", detail: "no confirmed answer" },
      });
      expect(askedAgain.kind).toBe("needs");
      expect(askedAgain.request?.callId).toBe(callId);
      const uncertain = await a.ingestStatus("run.b9");
      expect(script.state(uncertain, "D8")).toBe("uncertain");
      await expectEmptyRun(a, "run.b9");
      expect(await recalledMemory(a)).toEqual([]);
      expect(await a.cognitionRead()).toBeNull();

      // Continue: the same call is answered from the annotation and the document settles once.
      const status = await script.run(client, mindA, "run.b9", imported);
      expect(status.state).toBe("completed");
      expect(script.state(status, "D8")).toBe("settled");
      expect(
        script.calls("extractor").some((call) => call.document === script.entryOf("D8")),
      ).toBe(true);
      const contributions = await a.runContributions("run.b9");
      expect(contributions.knowledgeEntryIds.length).toBe(2);
      expect(contributions.memoryRecordIds.length).toBe(3);
      const rows = await recalledMemory(a);
      expect(rows.length).toBe(3);
      await assertMemoryItem(a, rows, itemOf("cy-m5"), script);
      await assertKnowledgeItem(a, itemOf("cy-k3"), script);
      expect((await a.sourceIdentities({ documents: pinnedSources(["D8"]) }))[0].analyzed).toBe(true);
      const current = await a.cognitionRead();
      if (!current) throw new Error("the recovered run has no judgment");
      expect(current.records.length).toBe(1);
      const judgment = assertJudgment(current, judgmentOf("cy-c2"), script, null);
      await assertJudgmentFacts(a, judgmentOf("cy-c2"), script, judgment);
      const page = await a.knowledgeListPage({ limit: 512 });
      const summaries = page.entries.map((entry) => memberText(entry.body, "summary"));
      expect(summaries.filter((summary) => summary === itemOf("cy-k3").text).length).toBe(1);
      a.close();
    } finally {
      await client.close();
    }
  },
  300_000,
);

test(
  "a Mind without a profile imports and keeps its persistence-only writes",
  async () => {
    const client = await MindcoreClient.open(ownerOptions());
    try {
      const created = await client.createMind({ mindId: "mind_legacy", displayName: "Legacy" });
      expect(created.production.kind).toBe("unfinished_setup");
      const handle = await client.openMind("mind_legacy");
      expect(await handle.profile()).toBeNull();
      let absentSubject: unknown;
      try {
        await handle.recordsList({ profileSubject: true, limit: 10 });
      } catch (error) {
        absentSubject = error;
      }
      expect(refusalReason(refusalOf(absentSubject))).toBe("PROFILE_ABSENT");

      const imported = await importPinned(handle, "batch.legacy", ["D1"]);
      expect(imported.documents.length).toBe(1);
      const identities = await handle.sourceIdentities({ documents: pinnedSources(["D1"]) });
      expect(identities[0].present).toBe(true);
      expect(identities[0].analyzed).toBe(false);
      await assertPinnedSource(handle, "D1", imported.documents[0].entryId, 1);
      expect((await client.getMind("mind_legacy")).production.kind).toBe("unfinished_setup");

      // The persistence-only writes keep their behavior on a Mind without a profile.
      const subject = await handle.ensureSubject({ subjectId: "subject_one" });
      expect(subject.created).toBe(true);
      const captured = await handle.capture(captureBody("legacy-cap", "silver birch bark"));
      expect(captured.receipt.state).toBe("committed");
      const reviewed = await handle.review({
        idempotencyKey: "legacy-rev",
        candidateId: captured.candidateIds[0],
        decision: { action: "promote" },
      });
      expect(reviewed.recordIds.length).toBe(1);
      await handle.ensureSubject({ subjectId: "subject_two" });
      const second = await handle.capture({
        ...captureBody("legacy-second", "alpine fir"), subject: "subject_two",
      });
      const promoted = await handle.review({
        idempotencyKey: "legacy-rev-two", candidateId: second.candidateIds[0],
        decision: { action: "promote" },
      });
      expect(promoted.recordIds.length).toBe(1);
      for (const [subject, ids] of [
        ["subject_one", reviewed.recordIds],
        ["subject_two", promoted.recordIds],
      ] as const) {
        const recalled = await handle.recall({
          subject, selection: { mode: "subject_all" }, maxItems: 10,
        });
        expect(recalled.records.map((row) => row.recordId)).toEqual(ids);
      }
      const put = await handle.knowledgePut({
        idempotencyKey: "legacy-kp",
        entry: knowledgeEntry("ke_legacy", "a legacy note"),
      });
      expect(put.entry.entryId).toBe("ke_legacy");

      // The new contract's only profile gate.
      let absent: unknown;
      try {
        await handle.startIngest({ runId: "run.legacy", import: imported, sourceNote: null });
      } catch (error) {
        absent = error;
      }
      const gate = refusalOf(absent);
      expect(gate.code).toBe("INVALID_INPUT");
      expect(refusalReason(gate)).toBe("PROFILE_ABSENT");

      // One definition: its save, its replay and the conflict another definition meets.
      const saved = await client.saveProfile("mind_legacy", profileInput("A"));
      const replay = await client.saveProfile("mind_legacy", profileInput("A"));
      expect(replay.savedAt).toBe(saved.savedAt);
      expect(replay.profileDigest).toBe(saved.profileDigest);
      expect((await handle.profile())?.name).toBe(viewOf("A").name);
      let exclusive: unknown;
      try {
        await handle.recordsList({ profileSubject: true, subjectId: "subject_one", limit: 10 });
      } catch (error) {
        exclusive = error;
      }
      expect(refusalReason(refusalOf(exclusive))).toBe("SUBJECT_SELECTION_INVALID");
      let conflict: unknown;
      try {
        await client.saveProfile("mind_legacy", profileInput("B"));
      } catch (error) {
        conflict = error;
      }
      const conflictRefusal = refusalOf(conflict);
      expect(conflictRefusal.code).toBe("IDEMPOTENCY_CONFLICT");
      expect(refusalReason(conflictRefusal)).toBe("PROFILE_ALREADY_SAVED");
      const readable = await client.getMind("mind_legacy");
      expect(readable.production.kind).toBe("readable");
      expect(readable.production.documentCount).toBe(1);

      // The same import identity now starts its run, and its first call names the document.
      const first = await handle.startIngest({
        runId: "run.legacy",
        import: imported,
        sourceNote: null,
      });
      expect(first.kind).toBe("needs");
      expect(first.request?.role).toBe("access");
      expect(first.request?.documentId).toBe(imported.documents[0].entryId);
      handle.close();
    } finally {
      await client.close();
    }
  },
  180_000,
);

test(
  "profile saves require a live admin and revocation interrupts an admitted pending run",
  async () => {
    const options = ownerOptions();
    const mind = "mind_live";
    const principalId = "cell_writer";
    let client = await MindcoreClient.open(options);
    try {
      await client.createMind({ mindId: mind, displayName: viewOf("B").name });
      const owner = await client.openMind(mind);
      const grant = await owner.issueGrant({
        principalId, capabilities: ["knowledge_read", "knowledge_write"],
        idempotencyKey: "grant-writer",
      });
      owner.close();
      await client.close();
      client = await MindcoreClient.open({ ...options, principalId });
      expect((await refused(client.saveProfile(mind, profileInput("A")))).code).toBe("NOT_AUTHORIZED");
      await client.close();

      client = await MindcoreClient.open(options);
      const handle = await client.openMind(mind);
      expect(await handle.profile()).toBeNull();
      const saved = await client.saveProfile(mind, profileInput("B"));
      const writer = await client.openMindAs(mind, principalId);
      const imported = await importPinned(writer, "batch.pending", ["D3"]);
      const runId = "run.pending";
      const step = await writer.startIngest({ runId, import: imported });
      const access = requestOf(step, "access");
      const answer = {
        runId, callId: access.callId, reply: { kind: "output", value: decisionValue("D3", "B") },
      } as const;
      expect(await writer.ingestStep(runId)).toEqual(step);
      expect(await handle.listIngestRuns()).toEqual([]);
      expect((await refused(handle.ingestStep(runId))).code).toBe("NOT_FOUND");
      expect((await refused(handle.ingestAnswer(answer))).code).toBe("NOT_FOUND");
      expect(await writer.ingestStep(runId)).toEqual(step);
      await handle.revokeGrant({
        grantId: grant.grantId, expectedRevision: grant.revision, idempotencyKey: "revoke-writer",
      });
      expect((await refused(writer.ingestStep(runId))).code).toBe("NOT_AUTHORIZED");
      expect((await refused(writer.ingestAnswer(answer))).code).toBe("NOT_AUTHORIZED");
      writer.close();
      handle.close();
      await client.close();

      client = await MindcoreClient.open({ ...options, principalId });
      expect((await refused(client.saveProfile(mind, profileInput("A")))).code).toBe("NOT_FOUND");
      await client.close();
      client = await MindcoreClient.open(options);
      const reopened = await client.openMind(mind);
      expect(await reopened.profile()).toEqual(saved);
      reopened.close();
    } finally {
      if (!client.isClosed) await client.close();
    }
  },
  180_000,
);

test(
  "authority, ownership and replay refuse before any role work",
  async () => {
    const options = ownerOptions();
    let client = await MindcoreClient.open(options);
    try {
      const mindB = await annotatedMind(client, "B", "mind_authority");
      const october = ["D3", "D4", "D1"];
      const initial = await client.openMind(mindB);
      const batchId = "batch.authority";
      const imported = await importPinned(initial, batchId, october);
      const collection = initial.info().knowledgeCollection;
      initial.close();
      await client.close();

      client = await MindcoreClient.open(options);
      const handle = await client.openMind(mindB);
      const replay = await importPinned(handle, batchId, october);
      expect(imported.receipt.replayed).toBe(false);
      expect(replay.receipt.replayed).toBe(true);
      expect(replay.receipt.receiptId).toBe(imported.receipt.receiptId);
      expect(imported.documents).toHaveLength(october.length);
      expect(imported.receipt.outcomes).toHaveLength(imported.documents.length);
      expect(replay.receipt.outcomes).toHaveLength(imported.documents.length);
      for (const document of imported.documents) {
        const target = imported.receipt.outcomes.find((row) => row.entryId === document.entryId);
        if (!target) throw new Error(`no publication for ${document.entryId}`);
        expect(target.published).toBe(true);
        expect(target.collection).toBe(collection);
        expect(target.version).toBe(document.version);
        expect(target.commit?.trim().length).toBeGreaterThan(0);
        const retained = replay.receipt.outcomes.find((row) => row.entryId === document.entryId);
        expect(retained).toEqual(target);
      }

      // One client owns one physical authority database per process.
      let second: unknown;
      try {
        await MindcoreClient.open(options);
      } catch (error) {
        second = error;
      }
      const storeRefusal = refusalOf(second);
      expect(storeRefusal.code).toBe("INTERNAL_ERROR");
      expect(refusalReason(storeRefusal)).toBe("STORE_ALREADY_OPEN");

      // A live capture grant is not a supplemental production read grant.
      await handle.issueGrant({
        principalId: "cell_one",
        capabilities: ["capture"],
        idempotencyKey: "grant-cell",
      });
      const cell = await client.openMindAs(mindB, "cell_one");
      // A capture-only cell keeps its open and reads its own summary, never the owner's.
      const cellInfo = cell.info();
      expect(cellInfo.production.kind).toBe("unavailable");
      expect(cellInfo.production.documentCount ?? null).toBeNull();
      expect(cellInfo.production.run ?? null).toBeNull();
      expect(cell.isClosed).toBe(false);
      expect(cell.info().id).toBe(mindB);
      expect((await refused(cell.listIngestRuns())).code).toBe("NOT_AUTHORIZED");

      // A closed handle refuses its step.
      const closed = await client.openMind(mindB);
      closed.close();
      let closedStep: unknown;
      try {
        await closed.ingestStep("run.authority");
      } catch (error) {
        closedStep = error;
      }
      expect(refusalReason(refusalOf(closedStep))).toBe("HANDLE_CLOSED");

      // The same call id and reply replays; another reply is a conflict.
      const script = Script.over("B", imported, october).withJudgments(["xt-c1"]);
      const first = await handle.startIngest({
        runId: "run.authority",
        import: imported,
        sourceNote: null,
      });
      const request = first.request;
      if (!request) {
        throw new Error("the run starts with a call");
      }
      expect(request.documentId).toBe(script.entryOf("D3"));
      const reply = script.reply(request);
      expect(reply.value).toEqual(decisionValue("D3", "B"));
      expect(memberText(reply.value, "access")).toBe("experienced");
      const next = await handle.ingestAnswer({ runId: "run.authority", callId: request.callId, reply });
      expect(requestOf(next, "extractor").documentId).toBe(request.documentId);
      const replayed = await handle.ingestAnswer({
        runId: "run.authority",
        callId: request.callId,
        reply,
      });
      expect(replayed).toEqual(next);
      let conflict: unknown;
      try {
        await handle.ingestAnswer({
          runId: "run.authority",
          callId: request.callId,
          reply: { kind: "output", value: { access: "none", anchors: [], date_quote: null } },
        });
      } catch (error) {
        conflict = error;
      }
      expect(refusalOf(conflict).code).toBe("IDEMPOTENCY_CONFLICT");
      expect(await handle.ingestStep("run.authority")).toEqual(next);

      // The same run id and manifest answer the journal, not a second run.
      const restarted = await handle.startIngest({
        runId: "run.authority",
        import: imported,
        sourceNote: null,
      });
      expect(restarted).toEqual(next);
      let running: unknown;
      try {
        await handle.startIngest({
          runId: "run.authority.second",
          import: imported,
          sourceNote: null,
        });
      } catch (error) {
        running = error;
      }
      expect(refusalReason(refusalOf(running))).toBe("RUN_IN_PROGRESS");

      // The scripted continuation never asks the answered document for its access decision again.
      const status = await script.run(client, mindB, "run.authority", imported);
      expect(status.state).toBe("completed");
      expect(
        script.calls("access").filter((call) => call.document === request.documentId).length,
      ).toBe(1);

      // Two Minds never share a run listing or an entry.
      const mindC = await annotatedMind(client, "C", "mind_isolated");
      const other = await client.openMind(mindC);
      expect(await other.listIngestRuns()).toEqual([]);
      const settled = script.items.get("xt-k3");
      if (!settled) throw new Error("xt-k3 did not settle");
      await assertKnowledgeItem(handle, itemOf("xt-k3"), script);
      let foreignRead: unknown;
      try {
        await other.knowledgeGet(settled);
      } catch (error) {
        foreignRead = error;
      }
      expect(refusalOf(foreignRead).code).toBe("KNOWLEDGE_ENTRY_NOT_FOUND");

      cell.close();
      other.close();
      handle.close();
    } finally {
      if (!client.isClosed) await client.close();
    }
  },
  300_000,
);

test(
  "a knowledge cursor follows its Mind, its caller and its snapshot",
  async () => {
    const client = await MindcoreClient.open(ownerOptions());
    try {
      const mindA = await annotatedMind(client, "A", "mind_cursor");
      const a = await client.openMind(mindA);
      const october = batchDocuments("october");
      const imported = await importPinned(a, "batch.cursor", october);
      await a.knowledgePut({
        idempotencyKey: "cursor-seed", entry: knowledgeEntry("ke_cursor", "cursor seed"),
      });
      const beforeRun = (await a.knowledgeListPage({ limit: 1 })).nextCursor;
      if (!beforeRun) throw new Error("missing knowledge cursor before ingestion");
      const script = Script.over("A", imported, october).withJudgments(["cy-c1"]);
      await script.run(client, mindA, "run.cursor", imported);

      // A cursor minted before an ingest write is refused, never restarted.
      let moved: unknown;
      try {
        await a.knowledgeListPage({ limit: 1, cursor: beforeRun });
      } catch (error) {
        moved = error;
      }
      expect(refusalOf(moved).code).toBe("CURSOR_INVALID");

      const snapshot = (await a.knowledgeListPage({ limit: 1 })).nextCursor;
      if (!snapshot) throw new Error("missing knowledge cursor after ingestion");

      // A cursor minted for the profile subject is refused for the caller-default subject.
      const profileCursor = (await a.recordsList({ profileSubject: true, limit: 1 })).nextCursor;
      if (!profileCursor) throw new Error("missing profile cursor");
      let wrongSubject: unknown;
      try {
        await a.recordsList({ limit: 1, cursor: profileCursor });
      } catch (error) {
        wrongSubject = error;
      }
      expect(refusalOf(wrongSubject).code).toBe("CURSOR_INVALID");

      // Another Mind cannot continue this page.
      const mindC = await annotatedMind(client, "C", "mind_cursor_other");
      const other = await client.openMind(mindC);
      let wrongMind: unknown;
      try {
        await other.knowledgeListPage({ limit: 1, cursor: snapshot });
      } catch (error) {
        wrongMind = error;
      }
      expect(refusalOf(wrongMind).code).toBe("CURSOR_INVALID");

      // Another caller on the same Mind cannot continue it either.
      await a.issueGrant({
        principalId: "cell_pages",
        capabilities: ["knowledge_read"],
        idempotencyKey: "grant-pages",
      });
      const cell = await client.openMindAs(mindA, "cell_pages");
      let wrongCaller: unknown;
      try {
        await cell.knowledgeListPage({ limit: 1, cursor: snapshot });
      } catch (error) {
        wrongCaller = error;
      }
      expect(refusalOf(wrongCaller).code).toBe("CURSOR_INVALID");

      // More than 512 cognition records read back whole from one carrier snapshot.
      const carrier = await a.knowledgeGet(a.carrierEntryId);
      const modules = objectOf(carrier.modules) ?? {};
      const cognitionModule = objectOf(modules.cognition) ?? {};
      const existing = Array.isArray(cognitionModule.records) ? cognitionModule.records : [];
      const seeded = Array.from({ length: 520 }, (_, index) =>
        beliefRecord(
          carrier.entryId,
          mindA,
          `cog_seed_${String(index).padStart(3, "0")}`,
        ),
      );
      await a.knowledgePutCarrier({
        idempotencyKey: "kp-carrier-bound",
        expectedBaseRevision: carrier.revision ?? null,
        entry: {
          schema_version: 1,
          entry_id: carrier.entryId,
          entry_type: carrier.entryType,
          canonical_name: carrier.canonicalName,
          status: carrier.status,
          body: carrier.body ?? {},
          modules: {
            ...modules,
            cognition: {
              ...cognitionModule,
              records: [...existing, ...seeded],
              world_facts: Array.isArray(cognitionModule.world_facts)
                ? cognitionModule.world_facts
                : [],
              extensions: objectOf(cognitionModule.extensions) ?? {},
            },
          },
          extensions: carrier.extensions ?? {},
        },
      });
      const cognition = await a.cognitionRead();
      if (!cognition) {
        throw new Error("the seeded carrier answers no cognition");
      }
      const recordIds = cognition.records.map((record) => memberText(record, "record_id"));
      expect(recordIds.length).toBe(existing.length + 520);
      expect(new Set(recordIds).size).toBe(recordIds.length);
      expect(recordIds).toContain("cog_seed_000");
      expect(recordIds).toContain("cog_seed_519");
      expect(cognition.carrierRevision).toBeGreaterThan(carrier.revision ?? 0);
      const again = await a.cognitionRead();
      expect(again?.carrierRevision).toBe(cognition.carrierRevision);
      expect(again?.records.length).toBe(recordIds.length);

      cell.close();
      other.close();
      a.close();
    } finally {
      await client.close();
    }
  },
  300_000,
);

test(
  "each pulled payload names one document and the cited items only",
  async () => {
    const client = await MindcoreClient.open(ownerOptions());
    try {
      const mindB = await annotatedMind(client, "B", "mind_payload");
      const b = await client.openMind(mindB);
      const historyImport = await importPinned(b, "batch.payload.history", ["D2"]);
      const history = Script.over("B", historyImport, ["D2"]);
      await history.run(client, mindB, "run.payload.history", historyImport);
      const ids = ["D1", "D3", "D4"];
      const imported = await importPinned(b, "batch.payload", ids);
      const script = Script.over("B", imported, ids).withJudgments(["xt-c1"]);
      await script.run(client, mindB, "run.payload", imported);
      const memory = await recalledMemory(b);
      const knowledge = (await b.knowledgeListPage({ limit: 512 })).entries;
      const admitted = BASELINE.items.filter((item) => item.view === "B" &&
        ["D2", ...ids].includes(spanOf(item.facts[0]).document.id));
      const items = admitted.map((item) => {
        const id = item.family === "memory"
          ? memory.find((row) => memberText(row.content, "text") === item.text)?.recordId
          : knowledge.find((row) => memberText(row.body, "summary") === item.text)?.entryId;
        if (!id) throw new Error(`no public read for ${item.id}`);
        const source = spanOf(item.facts[0]).document;
        const origin = source.id === "D2" ? history : script;
        expect(origin.items.get(item.id)).toBe(id);
        return {
          source: source.id,
          value: {
            id, family: item.family, text: item.text, as_of: item.date,
            facts: item.facts.map((fact) => spanOf(fact).span.text),
          },
        };
      });
      const batch = items.filter(({ source }) => source !== "D2").map(({ value, source }) => ({
        ...value,
        facts: value.facts.map((text) => ({
          text, document_id: script.entryOf(source), version: 1,
          document_date: decisionValue(source, "B").date_quote,
        })),
      }));
      const judgment = judgmentOf("xt-c1");
      const prompts = new Map<string, string>();
      const common = {
        methodology: "mindcore-perspective-v2", perspective: profileInput("B"), source_note: null,
      };
      for (const { request, payload } of script.callsWithPayload) {
        const documentId = script.documentOfEntry(request.documentId ?? null);
        const leg = request.role === "access" ? "access" : documentId ? "documents" : "judgments";
        const key = `${leg}:${request.role}`;
        const previous = prompts.get(key);
        if (previous) expect(request.systemPrompt).toBe(previous);
        prompts.set(key, request.systemPrompt);
        for (const source of BASELINE.documents) expect(request.systemPrompt).not.toContain(source.text);
        expect(request.systemPrompt).not.toContain(viewOf("B").name);

        if (documentId !== null) {
          const document = documentOf(documentId);
          if (request.role === "access") {
            expect(request.systemPrompt).toContain("Never infer access from a name");
            expect(request.systemPrompt).toContain("document_head");
            expect(payload).toEqual({ ...common, leg, document_head: document.text, document_tail: "" });
            continue;
          }
          const cited = items.filter(({ source }) =>
            source === "D2" || ids.indexOf(source) < ids.indexOf(documentId),
          ).map(({ value }) => value);
          expect(payload.cited_items).toHaveLength(cited.length);
          for (const item of cited) expect(payload.cited_items).toContainEqual(item);
          expect(request.systemPrompt).toContain("cited_items");
          expect(request.systemPrompt).toContain("chunk_text");
          expect(payload).toEqual({
            ...common, leg,
            document: {
              path: document.path, id: request.documentId, version: 1,
              ...decisionValue(documentId, "B"),
            },
            chunk_text: document.text, cited_items: payload.cited_items,
            ...(request.role === "reviewer" ? {
              claims: claimsFor("B", documentId, document.text).map((claim, index) => ({ index, ...claim })),
            } : {}),
          });
        } else {
          expect(request.documentId ?? null).toBeNull();
          expect(request.systemPrompt).toContain("batch_items");
          expect(request.systemPrompt).toContain("current_judgments");
          expect(payload.batch_items).toHaveLength(batch.length);
          for (const item of batch) expect(payload.batch_items).toContainEqual(item);
          expect(payload).toEqual({
            ...common, leg, batch_items: payload.batch_items, current_judgments: [],
            ...(request.role === "reviewer" ? {
              judgments: [{
                index: 0, target: targetOf(judgment.id), statement: judgment.text, as_of: judgment.date,
                supersedes: null, evidence: judgment.evidence.map((id) => script.items.get(id)),
              }],
            } : {}),
          });
        }
        if (request.role === "reviewer") expect(request.systemPrompt).toContain("decisions");
      }
      expect([...prompts.keys()].sort()).toEqual([
        "access:access", "documents:extractor", "documents:reviewer", "judgments:reviewer", "judgments:synthesis",
      ]);
      expect(new Set(prompts.values()).size).toBe(prompts.size);
      b.close();
    } finally {
      await client.close();
    }
  },
  180_000,
);

test("client open mode, accessMode, READ_ONLY_SECONDARY refusal, and tryPromoteWriter", async () => {
  const options = ownerOptions();

  // Invalid mode literals are rejected by the OpenModeKind PropEnum at runtime (and by TS at compile time).
  let badModeErr: unknown;
  try {
    await MindcoreClient.open({ ...options, mode: "readonly" as never });
  } catch (error) {
    badModeErr = error;
  }
  expect(badModeErr).toBeDefined();

  // read_only against a missing root refuses cleanly without creating anything.
  const missingRoot = await refused(MindcoreClient.open({ ...options, mode: "read_only" }));
  expect(missingRoot.code).toBe("INTERNAL_ERROR");
  expect(missingRoot.details).toEqual({
    reason: "STORE_NOT_INITIALIZED",
    retry_class: "terminal",
  });

  // Seed one Mind as the default read_write owner, then close.
  const seed = await MindcoreClient.open(options);
  try {
    expect(seed.accessMode()).toBe("read_write");
    await seed.createMind({ mindId: "mind_mode_seed", displayName: "Seed" });
  } finally {
    await seed.close();
  }

  // Open strictly read_only: reads work, writes refuse READ_ONLY_SECONDARY, promotion upgrades in place.
  const client = await MindcoreClient.open({ ...options, mode: "read_only" });
  try {
    expect(client.accessMode()).toBe("read_only");
    const listed = await client.listMinds();
    expect(listed.map((row) => row.id)).toEqual(["mind_mode_seed"]);

    const denied = await refused(client.createMind({ mindId: "mind_denied" }));
    expect(denied.code).toBe("INTERNAL_ERROR");
    expect(denied.details).toEqual({
      reason: "READ_ONLY_SECONDARY",
      retry_class: "retryable",
    });

    const promoted = await client.tryPromoteWriter();
    expect(promoted).toBe("read_write");
    expect(client.accessMode()).toBe("read_write");

    const created = await client.createMind({ mindId: "mind_after_promote" });
    expect(created.id).toBe("mind_after_promote");
  } finally {
    await client.close();
  }

  // accessMode() refuses after close.
  let afterClose: unknown;
  try {
    client.accessMode();
  } catch (error) {
    afterClose = error;
  }
  expect(refusalOf(afterClose).details).toEqual({
    reason: "HANDLE_CLOSED",
    retry_class: "terminal",
  });

  // Default mode when omitted is read_write; auto on uncontended root opens read_write.
  const autoClient = await MindcoreClient.open({ ...options, mode: "auto" });
  try {
    expect(autoClient.accessMode()).toBe("read_write");
    const listed = await autoClient.listMinds();
    expect(listed.map((row) => row.id).sort()).toEqual(["mind_after_promote", "mind_mode_seed"]);
  } finally {
    await autoClient.close();
  }
});

test("listCandidates and assembleMindFrame work end-to-end and in read_only mode", async () => {
  const options = ownerOptions();
  const client = await MindcoreClient.open(options);
  let mindId: string;
  let recordId: string;
  let capturedIds: string[];
  try {
    const mind = await client.createMind({ mindId: "mind_candidates_frame", displayName: "CF" });
    mindId = mind.id;
    const handle = await client.openMind(mindId);
    try {
      await handle.ensureSubject({ subjectId: "subject_one" });
      const cap1 = await handle.capture(captureBody("cap-cf-1", "frame provenance rule one"));
      const cap2 = await handle.capture(captureBody("cap-cf-2", "frame provenance rule two"));
      capturedIds = [cap1.candidateIds[0], cap2.candidateIds[0]];

      const pendingPage1 = await handle.listCandidates({
        subjectId: "subject_one",
        status: "pending",
        limit: 1,
      });
      expect(pendingPage1.candidates).toHaveLength(1);
      expect(pendingPage1.candidates[0].status).toBe("pending");
      expect(pendingPage1.nextCursor).toBeDefined();

      const pendingPage2 = await handle.listCandidates({
        subjectId: "subject_one",
        status: "pending",
        limit: 1,
        cursor: pendingPage1.nextCursor,
      });
      expect(pendingPage2.candidates).toHaveLength(1);
      expect(pendingPage2.nextCursor ?? null).toBeNull();
      expect(
        [pendingPage1.candidates[0].candidateId, pendingPage2.candidates[0].candidateId].sort(),
      ).toEqual([...capturedIds].sort());

      const reviewed = await handle.review({
        idempotencyKey: "rev-cf-1",
        candidateId: capturedIds[0],
        decision: { action: "promote" },
      });
      recordId = reviewed.recordIds[0];

      // Seed one current-view cognition record and one ordinary Knowledge entry so the frame
      // exposes cognition, facts and lexical retrieval readiness beside its m2 items.
      const carrier = await handle.knowledgeGet(handle.carrierEntryId);
      const carrierModules = objectOf(carrier.modules) ?? {};
      const carrierCognition = objectOf(carrierModules.cognition) ?? {};
      const carrierRecords = Array.isArray(carrierCognition.records) ? carrierCognition.records : [];
      await handle.knowledgePutCarrier({
        idempotencyKey: "kp-cf-carrier",
        expectedBaseRevision: carrier.revision ?? null,
        entry: {
          schema_version: 1,
          entry_id: carrier.entryId,
          entry_type: carrier.entryType,
          canonical_name: carrier.canonicalName,
          status: carrier.status,
          body: carrier.body ?? {},
          modules: {
            ...carrierModules,
            cognition: {
              ...carrierCognition,
              records: [...carrierRecords, beliefRecord(carrier.entryId, mindId, "cog_cf_1")],
              world_facts: Array.isArray(carrierCognition.world_facts)
                ? carrierCognition.world_facts
                : [],
              extensions: objectOf(carrierCognition.extensions) ?? {},
            },
          },
          extensions: carrier.extensions ?? {},
        },
      });
      await handle.knowledgePut({
        idempotencyKey: "kp-cf-fact",
        entry: knowledgeEntry("ke_cf_fact", "frame fact entry"),
      });

      const consumed = await handle.listCandidates({
        subjectId: "subject_one",
        status: "consumed",
        limit: 10,
      });
      expect(consumed.candidates).toHaveLength(1);
      expect(consumed.candidates[0].candidateId).toBe(capturedIds[0]);
      expect(consumed.candidates[0].consumedBy).toBeDefined();

      const frame = await handle.assembleMindFrame({
        recall: {
          subject: "subject_one",
          selection: { mode: "subject_all" },
          maxItems: 10,
        },
        counterpartyId: "cp_one",
        sceneCtx: "scene one",
        retrieval: {
          text: "Visible frame note for provenance",
          k: 10,
          perDocumentCap: 5,
        },
        budget: 4096,
        minReserve: 128,
        now: "2026-12-26T12:00:00Z",
        hostExt: { correlation_id: "corr-cf-1" },
      });
      const frameAgain = await handle.assembleMindFrame({
        recall: {
          subject: "subject_one",
          selection: { mode: "subject_all" },
          maxItems: 10,
        },
        counterpartyId: "cp_one",
        sceneCtx: "scene one",
        retrieval: {
          text: "Visible frame note for provenance",
          k: 10,
          perDocumentCap: 5,
        },
        budget: 4096,
        minReserve: 128,
        now: "2026-12-26T12:00:00Z",
        hostExt: { correlation_id: "corr-cf-1" },
      });
      expect(frame.mDelta).toBe("scene one");
      expect(frame.hostExtKeys).toEqual(["correlation_id"]);
      expect(frame.completenessFlags.tokenMeter.total).toBe(4096);
      expect(frame.completenessFlags.tokenMeter.minReserve).toBe(128);
      expect(frame.completenessFlags.unanchored).toContain(recordId);
      expect(frame.watermark).toEqual(frameAgain.watermark);
      expect(frame.m0).toBe(frameAgain.m0);
      expect(frame.m2).toEqual(frameAgain.m2);
      expect(memberText(frame.cognition, "holder_entry_id")).toBe(handle.carrierEntryId);
      expect(memberText(frame.cognition, "mind_state_id")).toBe(mindId);
      expect(frame.facts).toHaveLength(1);
      expect(memberText(frame.facts[0], "entry_id")).toBe("ke_cf_fact");
      const readiness = frame.completenessFlags.retrievalReadiness;
      expect(readiness).toBeDefined();
      expect(readiness?.lexical).toBe("served");
      expect(readiness?.vector).toBe("unavailable");
      expect(typeof readiness?.truncated).toBe("number");

      // Matching watermark succeeds.
      const replayed = await handle.assembleMindFrame({
        recall: {
          subject: "subject_one",
          selection: { mode: "subject_all" },
          maxItems: 10,
        },
        counterpartyId: "cp_one",
        sceneCtx: "scene one",
        retrieval: {
          text: "Visible frame note for provenance",
          k: 10,
          perDocumentCap: 5,
        },
        budget: 4096,
        minReserve: 128,
        now: "2026-12-26T12:00:00Z",
        watermark: frame.watermark,
      });
      expect(replayed.watermark).toEqual(frame.watermark);

      const badExt = await refused(
        handle.assembleMindFrame({
          recall: {
            subject: "subject_one",
            selection: { mode: "subject_all" },
            maxItems: 10,
          },
          counterpartyId: "cp_one",
          sceneCtx: "scene one",
          retrieval: { text: "provenance", k: 10, perDocumentCap: 5 },
          budget: 4096,
          now: "2026-12-26T12:00:00Z",
          hostExt: { policy_override: true },
        }),
      );
      expect(badExt.code).toBe("INVALID_INPUT");
    } finally {
      handle.close();
    }
  } finally {
    await client.close();
  }

  // Both listCandidates and assembleMindFrame stay available in read_only mode.
  const ro = await MindcoreClient.open({ ...options, mode: "read_only" });
  try {
    const handle = await ro.openMind(mindId);
    try {
      const pending = await handle.listCandidates({
        subjectId: "subject_one",
        status: "pending",
        limit: 10,
      });
      expect(pending.candidates).toHaveLength(1);
      expect(pending.candidates[0].candidateId).toBe(capturedIds[1]);

      const frame = await handle.assembleMindFrame({
        recall: {
          subject: "subject_one",
          selection: { mode: "subject_all" },
          maxItems: 10,
        },
        counterpartyId: "cp_one",
        sceneCtx: "read only scene",
        retrieval: { text: "provenance", k: 10, perDocumentCap: 5 },
        budget: 4096,
        minReserve: 64,
        now: "2026-12-26T12:00:00Z",
      });
      expect(frame.mDelta).toBe("read only scene");
      expect(frame.completenessFlags.tokenMeter.minReserve).toBe(64);
      expect(memberText(frame.cognition, "holder_entry_id")).toBe(handle.carrierEntryId);
      expect(frame.facts).toHaveLength(1);
      expect(frame.completenessFlags.retrievalReadiness?.lexical).toBe("served");
    } finally {
      handle.close();
    }
  } finally {
    await ro.close();
  }
});

test("supersedeKnowledge and revokeKnowledge retire entries and keep receipts", async () => {
  const options = ownerOptions();
  const client = await MindcoreClient.open(options);
  try {
    const mind = await client.createMind({ mindId: "mind_retire_ts", displayName: "Retire" });
    const handle = await client.openMind(mind.id);
    try {
      await handle.ensureSubject({ subjectId: "subject_one" });
      const old = await handle.knowledgePut({
        idempotencyKey: "kp-ts-old",
        entry: knowledgeEntry("ke_ts_old", "alpha old entry"),
      });
      await handle.knowledgePut({
        idempotencyKey: "kp-ts-new",
        entry: knowledgeEntry("ke_ts_new", "beta successor entry"),
      });
      const rvkTarget = await handle.knowledgePut({
        idempotencyKey: "kp-ts-rvk",
        entry: knowledgeEntry("ke_ts_rvk", "gamma revoked entry"),
      });

      const oldRev = old.entry.revision ?? 1;
      const rvkRev = rvkTarget.entry.revision ?? 1;

      const sup = await handle.supersedeKnowledge({
        idempotencyKey: "sup-ts-1",
        entryId: "ke_ts_old",
        expectedBaseRevision: oldRev,
        supersedingEntryId: "ke_ts_new",
      });
      expect(sup.entryId).toBe("ke_ts_old");
      expect(sup.revision).toBe(oldRev + 1);
      expect(sup.supersededBy).toBe("ke_ts_new");
      expect(sup.replayed).toBe(false);
      expect(sup.receipt.provenance.operation).toBe("knowledge.supersede");
      expect(sup.receipt.provenance.artifactIds).toEqual(["ke_ts_old"]);

      const supReplay = await handle.supersedeKnowledge({
        idempotencyKey: "sup-ts-1",
        entryId: "ke_ts_old",
        expectedBaseRevision: oldRev,
        supersedingEntryId: "ke_ts_new",
      });
      expect(supReplay.replayed).toBe(true);
      expect(supReplay.receipt.receiptId).toBe(sup.receipt.receiptId);

      const stale = await refused(
        handle.revokeKnowledge({
          idempotencyKey: "rvk-ts-stale",
          entryId: "ke_ts_rvk",
          expectedBaseRevision: rvkRev + 5,
        }),
      );
      expect(stale.code).toBe("STORED_REVISION_STALE");

      const rvk = await handle.revokeKnowledge({
        idempotencyKey: "rvk-ts-1",
        entryId: "ke_ts_rvk",
        expectedBaseRevision: rvkRev,
      });
      expect(rvk.entryId).toBe("ke_ts_rvk");
      expect(rvk.revision).toBe(rvkRev + 1);
      expect(rvk.supersededBy ?? null).toBeNull();
      expect(rvk.replayed).toBe(false);
      expect(rvk.receipt.provenance.operation).toBe("knowledge.revoke");

      const page = await handle.knowledgeListPage({ limit: 50 });
      const ids = page.entries.map((entry) => entry.entryId);
      expect(ids).toContain("ke_ts_new");
      expect(ids).not.toContain("ke_ts_old");
      expect(ids).not.toContain("ke_ts_rvk");

      const packed = await handle.recallContext({
        recall: {
          subject: "subject_one",
          selection: { mode: "subject_all" },
          maxItems: 10,
        },
        maxTokens: 4096,
      });
      const packedIds = packed.knowledge.map((entry) => entry.entryId);
      expect(packedIds).toContain("ke_ts_new");
      expect(packedIds).not.toContain("ke_ts_old");
      expect(packedIds).not.toContain("ke_ts_rvk");

      const frame = await handle.assembleMindFrame({
        recall: {
          subject: "subject_one",
          selection: { mode: "subject_all" },
          maxItems: 10,
        },
        counterpartyId: "cp_ret",
        sceneCtx: "retire ts check",
        retrieval: {
          text: "alpha beta gamma entry",
          k: 10,
          perDocumentCap: 5,
        },
        budget: 4096,
        now: "2026-12-26T12:00:00Z",
      });
      const m2Text = JSON.stringify(frame.m2);
      expect(m2Text).not.toContain("ke_ts_old");
      expect(m2Text).not.toContain("ke_ts_rvk");
      const m1Text = JSON.stringify(frame.m1);
      expect(m1Text).not.toContain("ke_ts_old");
      expect(m1Text).not.toContain("ke_ts_rvk");
      const wmText = JSON.stringify(frame.watermark);
      expect(wmText).not.toContain("ke_ts_old");
      expect(wmText).not.toContain("ke_ts_rvk");
      expect(frame.completenessFlags.suppressed.some((id) => id === "ke_ts_new")).toBe(false);
      expect(frame.completenessFlags.suppressed.some((id) => id.includes("ke_ts_old"))).toBe(true);
      expect(frame.completenessFlags.suppressed.some((id) => id.includes("ke_ts_rvk"))).toBe(true);

      const supReceipt = await handle.writeReceipt({
        operation: "knowledge.supersede",
        idempotencyKey: "sup-ts-1",
      });
      expect(supReceipt.state).toBe("committed");
      expect(supReceipt.provenance.artifactIds).toEqual(["ke_ts_old"]);

      const rvkReceipt = await handle.writeReceipt({
        operation: "knowledge.revoke",
        idempotencyKey: "rvk-ts-1",
      });
      expect(rvkReceipt.state).toBe("committed");
      expect(rvkReceipt.provenance.artifactIds).toEqual(["ke_ts_rvk"]);

      // The retired page lists both retired entries in entry-id order and paginates by cursor.
      const retiredFirst = await handle.listRetiredKnowledge(1);
      expect(retiredFirst.entries).toHaveLength(1);
      expect(retiredFirst.entries[0].entryId).toBe("ke_ts_old");
      expect(retiredFirst.entries[0].revision).toBe(oldRev + 1);
      expect(retiredFirst.entries[0].supersededBy).toBe("ke_ts_new");
      expect(retiredFirst.entries[0].revokedAt ?? null).toBeNull();
      expect(retiredFirst.entries[0].entry.entryId).toBe("ke_ts_old");
      expect(retiredFirst.entries[0].entry.revision).toBe(oldRev + 1);
      expect(retiredFirst.nextCursor).toBeDefined();
      const retiredSecond = await handle.listRetiredKnowledge(1, retiredFirst.nextCursor);
      expect(retiredSecond.entries).toHaveLength(1);
      expect(retiredSecond.entries[0].entryId).toBe("ke_ts_rvk");
      expect(retiredSecond.entries[0].supersededBy ?? null).toBeNull();
      expect(retiredSecond.entries[0].revokedAt).toBeDefined();
      expect(retiredSecond.nextCursor ?? null).toBeNull();

      const badLimit = await refused(handle.listRetiredKnowledge(513));
      expect(badLimit.code).toBe("INVALID_INPUT");
      expect(badLimit.message).toContain("512");
      const badCursor = await refused(handle.listRetiredKnowledge(10, "kr1.not-json"));
      expect(badCursor.code).toBe("CURSOR_INVALID");

      // Supersession history walks the lineage oldest predecessor first.
      const history = await handle.knowledgeHistory("ke_ts_old");
      expect(history.entryId).toBe("ke_ts_old");
      expect(history.cycle).toBe(false);
      expect(history.truncated).toBe(false);
      expect(history.nodes.map((node) => node.entryId)).toEqual(["ke_ts_old", "ke_ts_new"]);
      expect(history.nodes[0].revision).toBe(oldRev + 1);
      expect(history.nodes[0].supersededBy).toBe("ke_ts_new");
      expect(history.nodes[0].revokedAt ?? null).toBeNull();
      expect(history.nodes[0].entry.entryId).toBe("ke_ts_old");
      expect(history.nodes[0].revisions).toContain(oldRev + 1);
      expect(history.nodes[1].entry.entryId).toBe("ke_ts_new");
      expect(history.nodes[1].revisions).toContain(1);

      const revokedHistory = await handle.knowledgeHistory("ke_ts_rvk");
      expect(revokedHistory.nodes).toHaveLength(1);
      expect(revokedHistory.nodes[0].entryId).toBe("ke_ts_rvk");
      expect(revokedHistory.nodes[0].revokedAt).toBeDefined();
      const missingHistory = await refused(handle.knowledgeHistory("ke_ts_missing"));
      expect(missingHistory.code).toBe("KNOWLEDGE_ENTRY_NOT_FOUND");
    } finally {
      handle.close();
    }
  } finally {
    await client.close();
  }
});

test("updateRecord and deleteRecord settle under pure-SQLite and refuse read_only", async () => {
  const options = ownerOptions();
  const client = await MindcoreClient.open({
    authorityRoot: options.authorityRoot,
    tenant: options.tenant,
    principalId: options.principalId,
  });
  let mindId: string;
  let recordId: string;
  try {
    const mind = await client.createMind({ mindId: "mind_record_ts", displayName: "Record" });
    mindId = mind.id;
    const handle = await client.openMind(mindId);
    try {
      await handle.ensureSubject({ subjectId: "subject_one" });
      const captured = await handle.capture(captureBody("cap-rec-ts", "record before update"));
      const reviewed = await handle.review({
        idempotencyKey: "rev-rec-ts",
        candidateId: captured.candidateIds[0],
        decision: { action: "promote" },
      });
      recordId = reviewed.recordIds[0];

      const emptyKey = await refused(
        handle.updateRecord({
          idempotencyKey: "",
          recordId,
          expectedRevision: 1,
          content: { text: "never" },
        }),
      );
      expect(emptyKey.code).toBe("INVALID_INPUT");
      expect(emptyKey.details).toEqual({
        reason: "IDEMPOTENCY_KEY_INVALID",
        retry_class: "terminal",
      });
      const emptyId = await refused(
        handle.deleteRecord({
          idempotencyKey: "del-rec-empty-id-ts",
          recordId: "",
          expectedRevision: 1,
        }),
      );
      expect(emptyId.code).toBe("INVALID_INPUT");
      expect(emptyId.details).toEqual({
        reason: "RECORD_ID_INVALID",
        retry_class: "terminal",
      });

      const updated = await handle.updateRecord({
        idempotencyKey: "upd-rec-ts",
        recordId,
        expectedRevision: 1,
        content: { text: "record after update" },
      });
      expect(updated.recordId).toBe(recordId);
      expect(updated.revision).toBe(2);
      expect(updated.receipt.idempotencyKey).toBe("upd-rec-ts");
      expect(updated.receipt.operation).toBe("memory.records.update");
      expect(updated.receipt.state).toBe("committed");
      expect(updated.receipt.principalId).toBe("caller_one");
      expect(updated.receipt.mindId).toBe(mindId);
      expect(updated.receipt.requestDigest.length).toBe(64);

      const updatedReplay = await handle.updateRecord({
        idempotencyKey: "upd-rec-ts",
        recordId,
        expectedRevision: 1,
        content: { text: "record after update" },
      });
      expect(updatedReplay.revision).toBe(2);
      expect(updatedReplay.receipt.receiptId).toBe(updated.receipt.receiptId);

      const stale = await refused(
        handle.updateRecord({
          idempotencyKey: "upd-rec-stale-ts",
          recordId,
          expectedRevision: 99,
          content: { text: "stale" },
        }),
      );
      expect(stale.code).toBe("REVISION_CONFLICT");

      const conflict = await refused(
        handle.updateRecord({
          idempotencyKey: "upd-rec-ts",
          recordId,
          expectedRevision: 1,
          content: { text: "changed payload" },
        }),
      );
      expect(conflict.code).toBe("IDEMPOTENCY_CONFLICT");

      const deleted = await handle.deleteRecord({
        idempotencyKey: "del-rec-ts",
        recordId,
        expectedRevision: 2,
        reason: "superseded by a later capture",
      });
      expect(deleted.recordId).toBe(recordId);
      expect(deleted.tombstoned).toBe(true);
      expect(deleted.receipt.operation).toBe("memory.records.delete");
      expect(deleted.receipt.state).toBe("committed");

      const deletedReplay = await handle.deleteRecord({
        idempotencyKey: "del-rec-ts",
        recordId,
        expectedRevision: 2,
        reason: "superseded by a later capture",
      });
      expect(deletedReplay.receipt.receiptId).toBe(deleted.receipt.receiptId);
    } finally {
      handle.close();
    }
  } finally {
    await client.close();
  }

  const ro = await MindcoreClient.open({
    authorityRoot: options.authorityRoot,
    tenant: options.tenant,
    principalId: options.principalId,
    mode: "read_only",
  });
  try {
    const handle = await ro.openMind(mindId);
    try {
      const updateDenied = await refused(
        handle.updateRecord({
          idempotencyKey: "upd-rec-ro-ts",
          recordId,
          expectedRevision: 1,
          content: { text: "must not write" },
        }),
      );
      expect(updateDenied.code).toBe("INTERNAL_ERROR");
      expect(updateDenied.details).toEqual({
        reason: "READ_ONLY_SECONDARY",
        retry_class: "retryable",
      });
      const deleteDenied = await refused(
        handle.deleteRecord({
          idempotencyKey: "del-rec-ro-ts",
          recordId,
          expectedRevision: 1,
        }),
      );
      expect(deleteDenied.code).toBe("INTERNAL_ERROR");
      expect(deleteDenied.details).toEqual({
        reason: "READ_ONLY_SECONDARY",
        retry_class: "retryable",
      });
    } finally {
      handle.close();
    }
  } finally {
    await ro.close();
  }
});

test("pure-SQLite review works without journalDir and refuses read_only", async () => {
  const options = ownerOptions();
  const client = await MindcoreClient.open({
    authorityRoot: options.authorityRoot,
    tenant: options.tenant,
    principalId: options.principalId,
  });
  let mindId: string;
  try {
    const mind = await client.createMind({ mindId: "mind_opt2a_ts", displayName: "Opt2a" });
    mindId = mind.id;
    const handle = await client.openMind(mindId);
    try {
      await handle.ensureSubject({ subjectId: "subject_one" });
      const captured = await handle.capture(captureBody("cap-opt2a-ts", "no journal review"));
      const reviewed = await handle.review({
        idempotencyKey: "rev-opt2a-ts",
        candidateId: captured.candidateIds[0],
        decision: { action: "promote" },
      });
      expect(reviewed.outcome).toBe("promoted");
      expect(reviewed.recordIds.length).toBeGreaterThan(0);
    } finally {
      handle.close();
    }
  } finally {
    await client.close();
  }

  const ro = await MindcoreClient.open({
    authorityRoot: options.authorityRoot,
    tenant: options.tenant,
    principalId: options.principalId,
    mode: "read_only",
  });
  try {
    const handle = await ro.openMind(mindId);
    try {
      const denied = await refused(
        handle.review({
          idempotencyKey: "rev-opt2a-ro-ts",
          candidateId: "cand_any",
          decision: { action: "promote" },
        }),
      );
      expect(denied.code).toBe("INTERNAL_ERROR");
      expect(denied.details).toEqual({
        reason: "READ_ONLY_SECONDARY",
        retry_class: "retryable",
      });

      const supDenied = await refused(
        handle.supersedeKnowledge({
          idempotencyKey: "sup-ro-ts",
          entryId: "ke_any",
          expectedBaseRevision: 1,
          supersedingEntryId: "ke_next",
        }),
      );
      expect(supDenied.details).toEqual({
        reason: "READ_ONLY_SECONDARY",
        retry_class: "retryable",
      });

      const rvkDenied = await refused(
        handle.revokeKnowledge({
          idempotencyKey: "rvk-ro-ts",
          entryId: "ke_any",
        }),
      );
      expect(rvkDenied.details).toEqual({
        reason: "READ_ONLY_SECONDARY",
        retry_class: "retryable",
      });
    } finally {
      handle.close();
    }
  } finally {
    await ro.close();
  }
});

test("settlementPolicy defaults to bounded_auto and human_review holds candidates pending", async () => {
  const auto = await openPromotionClient();
  try {
    const step = await auto.handle.absorbStep(captureBody("policy-auto-1", "silver birch"));
    expect(step.kind).toBe("needs");
    const request = step.request;
    if (!request) throw new Error("expected a reasoner request");
    expect(request.taskKind).toBe("absorb");
    const finished = await auto.handle.absorbAnswer({
      callId: request.callId,
      verdict: { action: "promote", evidence_ids: [] },
    });
    expect(finished.kind).toBe("finished");
    expect(finished.result?.outcomes[0]?.state).toBe("settled");
    auto.handle.close();
  } finally {
    await auto.client.close();
  }

  const review = await openPromotionClient({ settlementPolicy: "human_review" });
  try {
    const step = await review.handle.absorbStep(captureBody("policy-human-1", "oak"));
    expect(step.kind).toBe("needs");
    const request = step.request;
    if (!request) throw new Error("expected a reasoner request");
    const finished = await review.handle.absorbAnswer({
      callId: request.callId,
      verdict: { action: "promote", evidence_ids: [] },
    });
    expect(finished.kind).toBe("finished");
    expect(finished.result?.outcomes[0]?.state).toBe("pending");
    expect(finished.result?.outcomes[0]?.recordIds).toEqual([]);
    review.handle.close();
  } finally {
    await review.client.close();
  }
});

test("promptExtensions reach bridged absorb prompts and invalid ones refuse at open", async () => {
  const host = await openPromotionClient({
    promptExtensions: [
      {
        id: "acme.guide",
        title: "Acme guide",
        content: "FIXTURE_EXTENSION_MARKER",
        taskKinds: ["absorb"],
      },
    ],
  });
  try {
    const step = await host.handle.absorbStep(captureBody("ext-fixture-1", "cedar"));
    expect(step.kind).toBe("needs");
    const request = step.request;
    if (!request) throw new Error("expected a reasoner request");
    expect(request.systemPrompt).toContain("[acme.guide]");
    expect(request.systemPrompt).toContain("FIXTURE_EXTENSION_MARKER");
    const finished = await host.handle.absorbAnswer({
      callId: request.callId,
      verdict: { action: "promote", evidence_ids: [] },
    });
    expect(finished.kind).toBe("finished");
    host.handle.close();
  } finally {
    await host.client.close();
  }

  // The root's parent is a file: an invalid option must refuse before any filesystem attempt.
  const invalidCases = [
    {
      extensions: [{ id: " ", title: "Blank", content: "x" }],
      message: "id must not be empty",
    },
    {
      extensions: [{ id: "MindCore.reserved", title: "Reserved", content: "x" }],
      message: "reserved prefix",
    },
    {
      extensions: [{ id: "acme.title", title: " ", content: "x" }],
      message: "title must not be empty",
    },
    {
      extensions: [{ id: "acme.empty", title: "Empty", content: " " }],
      message: "content must not be empty",
    },
    {
      extensions: [
        { id: "acme.dup", title: "One", content: "first" },
        { id: "acme.dup", title: "Two", content: "second" },
      ],
      message: "duplicate prompt extension id",
    },
  ];
  for (const invalid of invalidCases) {
    let thrown: unknown;
    try {
      await MindcoreClient.open({
        authorityRoot: "nsh.json/authority",
        tenant: TENANT,
        principalId: "caller_one",
        promptExtensions: invalid.extensions,
      });
    } catch (error) {
      thrown = error;
    }
    const refusal = refusalOf(thrown);
    expect(refusal.code).toBe("INVALID_INPUT");
    expect(refusal.message).toContain(invalid.message);
    expect(refusal.details).toEqual({
      reason: "PROMPT_EXTENSION_INVALID",
      retry_class: "terminal",
    });
  }
});

test("absorbPendingStep and absorbPendingAnswer sweep pending candidates with escalation", async () => {
  const host = await openPromotionClient();
  try {
    const first = await host.handle.absorb(captureBody("pending-fixture-1", "hazel"));
    const second = await host.handle.absorb(captureBody("pending-fixture-2", "rowan"));
    expect(first.outcomes[0]?.state).toBe("pending");
    expect(second.outcomes[0]?.state).toBe("pending");
    const pending = new Set([
      first.outcomes[0]?.candidateId ?? "",
      second.outcomes[0]?.candidateId ?? "",
    ]);

    const firstStep = await host.handle.absorbPendingStep({
      idempotencyKey: "sweep-fixture-1",
      subject: "subject_one",
      maxCandidates: 1,
    });
    expect(firstStep.kind).toBe("needs");
    const firstRequest = firstStep.request;
    if (!firstRequest) throw new Error("expected a reasoner request");
    expect(firstRequest.taskKind).toBe("absorb");
    const firstFinished = await host.handle.absorbPendingAnswer({
      callId: firstRequest.callId,
      verdict: { action: "promote", evidence_ids: [] },
    });
    expect(firstFinished.kind).toBe("finished");
    const firstReport = firstFinished.result;
    if (!firstReport) throw new Error("expected a pending sweep report");
    expect(firstReport.hasMore).toBe(true);
    expect(firstReport.items.length).toBe(1);
    const settled = firstReport.items[0];
    expect(pending.has(settled.candidateId)).toBe(true);
    expect(settled.outcome.state).toBe("settled");
    expect(settled.outcome.recordIds.length).toBe(1);
    expect(settled.escalation ?? null).toBeNull();
    const citedId = settled.outcome.recordIds[0];
    pending.delete(settled.candidateId);

    const secondStep = await host.handle.absorbPendingStep({
      idempotencyKey: "sweep-fixture-2",
      subject: "subject_one",
    });
    expect(secondStep.kind).toBe("needs");
    const secondRequest = secondStep.request;
    if (!secondRequest) throw new Error("expected a reasoner request");
    const secondFinished = await host.handle.absorbPendingAnswer({
      callId: secondRequest.callId,
      verdict: {
        action: "escalate",
        rationale: "needs a human decision",
        evidence_ids: [citedId],
      },
    });
    expect(secondFinished.kind).toBe("finished");
    const secondReport = secondFinished.result;
    if (!secondReport) throw new Error("expected a pending sweep report");
    expect(secondReport.hasMore).toBe(false);
    expect(secondReport.items.length).toBe(1);
    const escalated = secondReport.items[0];
    expect([...pending]).toEqual([escalated.candidateId]);
    expect(escalated.outcome.state).toBe("pending");
    const escalation = escalated.escalation;
    if (!escalation) throw new Error("expected an escalation view");
    expect(escalation.candidateId).toBe(escalated.candidateId);
    expect(escalation.rationale).toBe("needs a human decision");
    expect(escalation.citedRecordIds).toEqual([citedId]);

    const directRefusal = await refused(
      host.handle.absorbPending({
        idempotencyKey: "direct-fixture",
        subject: "subject_one",
      }),
    );
    expect(directRefusal.code).toBe("INTERNAL_ERROR");
    expect(directRefusal.details).toEqual({ kind: "reasoner_unavailable" });
    host.handle.close();
  } finally {
    await host.client.close();
  }
});

test("mismatched answer methods refuse without consuming the pending reasoner call", async () => {
  const host = await openPromotionClient();
  try {
    // An active absorbPending run rejects absorbAnswer, then absorbPendingAnswer finishes it.
    const first = await host.handle.absorb(captureBody("mismatch-pending-1", "hazel"));
    expect(first.outcomes[0]?.state).toBe("pending");
    const pendingStep = await host.handle.absorbPendingStep({
      idempotencyKey: "mismatch-sweep-1",
      subject: "subject_one",
      maxCandidates: 1,
    });
    expect(pendingStep.kind).toBe("needs");
    const pendingRequest = pendingStep.request;
    if (!pendingRequest) throw new Error("expected a reasoner request");
    const wrongAbsorb = await refused(
      host.handle.absorbAnswer({
        callId: pendingRequest.callId,
        verdict: { action: "promote", evidence_ids: [] },
      }),
    );
    expect(wrongAbsorb.code).toBe("INVALID_INPUT");
    expect(refusalReason(wrongAbsorb)).toBe("REASONER_RUN_MISMATCH");
    const finishedPending = await host.handle.absorbPendingAnswer({
      callId: pendingRequest.callId,
      verdict: { action: "promote", evidence_ids: [] },
    });
    expect(finishedPending.kind).toBe("finished");
    expect(finishedPending.error ?? null).toBeNull();
    expect(finishedPending.result?.items.length).toBe(1);
    expect(finishedPending.result?.items[0]?.outcome.state).toBe("settled");

    // An active absorb run rejects absorbPendingAnswer, then absorbAnswer finishes it.
    const absorbStep = await host.handle.absorbStep(captureBody("mismatch-absorb-1", "rowan"));
    expect(absorbStep.kind).toBe("needs");
    const absorbRequest = absorbStep.request;
    if (!absorbRequest) throw new Error("expected a reasoner request");
    const wrongPending = await refused(
      host.handle.absorbPendingAnswer({
        callId: absorbRequest.callId,
        verdict: { action: "promote", evidence_ids: [] },
      }),
    );
    expect(wrongPending.code).toBe("INVALID_INPUT");
    expect(refusalReason(wrongPending)).toBe("REASONER_RUN_MISMATCH");
    const finishedAbsorb = await host.handle.absorbAnswer({
      callId: absorbRequest.callId,
      verdict: { action: "promote", evidence_ids: [] },
    });
    expect(finishedAbsorb.kind).toBe("finished");
    expect(finishedAbsorb.error ?? null).toBeNull();
    expect(finishedAbsorb.result?.outcomes[0]?.state).toBe("settled");
    host.handle.close();
  } finally {
    await host.client.close();
  }
});

function distillVerdict(recordId: string) {
  return {
    items: [
      {
        action: "distill_knowledge",
        canonical_name: "Silver birch",
        summary: "silver birch bark is medicinal",
        entry_type: "fact",
        cited_record_ids: [recordId],
      },
    ],
  };
}

async function seedMemoryRecord(handle: MindHandle, key: string, text: string): Promise<string> {
  const captured = await handle.capture(captureBody(key, text));
  const candidateId = captured.candidateIds[0];
  if (!candidateId) throw new Error("expected a captured candidate");
  const reviewed = await handle.review({
    idempotencyKey: `review-${key}`,
    candidateId,
    decision: { action: "promote" },
  });
  const recordId = reviewed.recordIds[0];
  if (!recordId) throw new Error("expected a promoted record");
  return recordId;
}

test("consolidateStep and consolidateAnswer settle and replay same-key reports", async () => {
  const host = await openPromotionClient();
  try {
    const recordId = await seedMemoryRecord(host.handle, "consolidate-seed-1", "silver birch bark");
    const input = {
      idempotencyKey: "consolidate-step-1",
      subject: "subject_one",
      maxRecords: 32,
      target: "both" as const,
    };
    const step = await host.handle.consolidateStep(input);
    expect(step.kind).toBe("needs");
    const request = step.request;
    if (!request) throw new Error("expected a reasoner request");
    expect(request.taskKind).toBe("consolidate");

    const wrong = await refused(
      host.handle.absorbAnswer({
        callId: request.callId,
        verdict: { action: "promote", evidence_ids: [] },
      }),
    );
    expect(wrong.code).toBe("INVALID_INPUT");
    expect(refusalReason(wrong)).toBe("REASONER_RUN_MISMATCH");

    const finished = await host.handle.consolidateAnswer({
      callId: request.callId,
      verdict: distillVerdict(recordId),
    });
    expect(finished.kind).toBe("finished");
    expect(finished.error ?? null).toBeNull();
    const report = finished.result;
    if (!report) throw new Error("expected a consolidation report");
    expect(report.replayed).toBe(false);
    expect(report.hasMore).toBe(false);
    expect(report.nextCursor ?? null).toBeNull();
    expect(report.settledKnowledgeIds.length).toBe(1);
    expect(report.supersededKnowledgeIds).toEqual([]);
    expect(report.settledCognitionIds).toEqual([]);
    expect(report.escalations).toEqual([]);
    expect(report.items.length).toBe(1);
    expect(report.items[0]?.kind).toBe("knowledge_distilled");
    expect(report.items[0]?.citedRecordIds).toEqual([recordId]);
    expect(report.settledKnowledgeIds[0]).toBe(report.items[0]?.entryId ?? null);

    const replay = await host.handle.consolidateStep(input);
    expect(replay.kind).toBe("finished");
    expect(replay.request ?? null).toBeNull();
    const replayed = replay.result;
    if (!replayed) throw new Error("expected a replayed report");
    expect(replayed.replayed).toBe(true);
    expect(replayed.settledKnowledgeIds).toEqual(report.settledKnowledgeIds);
    host.handle.close();
  } finally {
    await host.client.close();
  }
});

test("absorbPending carries cursor and skipEscalated and lists escalations", async () => {
  const host = await openPromotionClient();
  try {
    const firstPending = await host.handle.absorb(captureBody("pending-cursor-1", "hazel"));
    const secondPending = await host.handle.absorb(captureBody("pending-cursor-2", "rowan"));
    expect(firstPending.outcomes[0]?.state).toBe("pending");
    expect(secondPending.outcomes[0]?.state).toBe("pending");
    const candidates = new Set([
      firstPending.outcomes[0]?.candidateId ?? "",
      secondPending.outcomes[0]?.candidateId ?? "",
    ]);

    const firstStep = await host.handle.absorbPendingStep({
      idempotencyKey: "sweep-cursor-1",
      subject: "subject_one",
      maxCandidates: 1,
      skipEscalated: false,
    });
    expect(firstStep.kind).toBe("needs");
    const firstRequest = firstStep.request;
    if (!firstRequest) throw new Error("expected a reasoner request");
    const firstFinished = await host.handle.absorbPendingAnswer({
      callId: firstRequest.callId,
      verdict: { action: "escalate", rationale: "needs a human decision", evidence_ids: [] },
    });
    expect(firstFinished.kind).toBe("finished");
    const firstReport = firstFinished.result;
    if (!firstReport) throw new Error("expected a pending sweep report");
    expect(firstReport.hasMore).toBe(true);
    const cursor = firstReport.nextCursor;
    if (!cursor) throw new Error("expected a continuation cursor");
    expect(firstReport.items.length).toBe(1);
    const escalated = firstReport.items[0];
    if (!escalated) throw new Error("expected an escalated item");
    expect(candidates.has(escalated.candidateId)).toBe(true);
    expect(escalated.outcome.state).toBe("pending");
    expect(escalated.escalation?.rationale).toBe("needs a human decision");
    candidates.delete(escalated.candidateId);

    const listed = await host.handle.listEscalations();
    const found = listed.find((item) => item.candidateId === escalated.candidateId);
    if (!found) throw new Error("expected the escalated candidate in the list");
    expect(found.kind).toBe("absorb");
    expect(found.subjectId).toBe("subject_one");
    expect(found.rationale).toBe("needs a human decision");
    expect(found.citedIds).toEqual([]);
    expect(found.proposedDraft ?? null).toBeNull();
    expect(found.candidateRevision ?? null).not.toBeNull();
    const dismissed = await host.handle.dismissEscalation(found.escalationId);
    expect(dismissed.escalationId).toBe(found.escalationId);
    const afterDismiss = await host.handle.listEscalations();
    expect(afterDismiss.some((item) => item.escalationId === found.escalationId)).toBe(false);

    const secondStep = await host.handle.absorbPendingStep({
      idempotencyKey: "sweep-cursor-2",
      subject: "subject_one",
      maxCandidates: 2,
      cursor,
      skipEscalated: true,
    });
    expect(secondStep.kind).toBe("needs");
    const secondRequest = secondStep.request;
    if (!secondRequest) throw new Error("expected a reasoner request");
    const secondFinished = await host.handle.absorbPendingAnswer({
      callId: secondRequest.callId,
      verdict: { action: "promote", evidence_ids: [] },
    });
    expect(secondFinished.kind).toBe("finished");
    const secondReport = secondFinished.result;
    if (!secondReport) throw new Error("expected a pending sweep report");
    expect(secondReport.hasMore).toBe(false);
    expect("nextCursor" in secondReport).toBe(false);
    expect(secondReport.items.length).toBe(1);
    const settled = secondReport.items[0];
    if (!settled) throw new Error("expected a settled item");
    expect(candidates.has(settled.candidateId)).toBe(true);
    expect(settled.outcome.state).toBe("settled");
    host.handle.close();
  } finally {
    await host.client.close();
  }
});

test("consolidate holds escalation under human_review and listing dismisses it", async () => {
  const host = await openPromotionClient({ settlementPolicy: "human_review" });
  try {
    const recordId = await seedMemoryRecord(host.handle, "consolidate-held-seed", "silver birch bark");
    const step = await host.handle.consolidateStep({
      idempotencyKey: "consolidate-held-1",
      subject: "subject_one",
      maxRecords: 32,
      target: "both",
    });
    expect(step.kind).toBe("needs");
    const request = step.request;
    if (!request) throw new Error("expected a reasoner request");
    const finished = await host.handle.consolidateAnswer({
      callId: request.callId,
      verdict: distillVerdict(recordId),
    });
    expect(finished.kind).toBe("finished");
    const report = finished.result;
    if (!report) throw new Error("expected a consolidation report");
    expect(report.settledKnowledgeIds).toEqual([]);
    expect(report.items.length).toBe(1);
    expect(report.items[0]?.kind).toBe("escalated");
    expect(report.escalations.length).toBe(1);
    const escalation = report.escalations[0];
    if (!escalation) throw new Error("expected a consolidation escalation");
    expect(escalation.citedIds).toEqual([recordId]);
    expect(escalation.proposedAction).toBe("distill_knowledge");
    expect(escalation.proposedDraft ?? null).not.toBeNull();

    const listed = await host.handle.listEscalations();
    const found = listed.find(
      (item) => item.kind === "consolidate" && item.rationale === escalation.rationale,
    );
    if (!found) throw new Error("expected the consolidate escalation in the list");
    expect(found.subjectId).toBe("subject_one");
    expect(found.candidateId ?? null).toBeNull();
    expect(found.candidateRevision ?? null).toBeNull();
    expect(found.citedIds).toEqual([recordId]);
    expect(found.proposedDraft ?? null).not.toBeNull();
    const dismissed = await host.handle.dismissEscalation(found.escalationId);
    expect(dismissed.escalationId).toBe(found.escalationId);
    expect(dismissed.proposedDraft ?? null).not.toBeNull();
    const after = await host.handle.listEscalations();
    expect(after.some((item) => item.escalationId === found.escalationId)).toBe(false);
    host.handle.close();
  } finally {
    await host.client.close();
  }
});

test("consolidate prompt extensions reach bridged prompts and direct consolidate needs a reasoner", async () => {
  const host = await openPromotionClient({
    promptExtensions: [
      {
        id: "acme.consolidate",
        title: "Acme consolidate",
        content: "CONSOLIDATE_EXTENSION_MARKER",
        taskKinds: ["consolidate"],
      },
    ],
  });
  try {
    const recordId = await seedMemoryRecord(host.handle, "consolidate-ext-seed", "silver birch bark");
    const step = await host.handle.consolidateStep({
      idempotencyKey: "consolidate-ext-1",
      subject: "subject_one",
      maxRecords: 32,
      target: "both",
    });
    expect(step.kind).toBe("needs");
    const request = step.request;
    if (!request) throw new Error("expected a reasoner request");
    expect(request.taskKind).toBe("consolidate");
    expect(request.systemPrompt).toContain("[acme.consolidate]");
    expect(request.systemPrompt).toContain("CONSOLIDATE_EXTENSION_MARKER");
    const finished = await host.handle.consolidateAnswer({
      callId: request.callId,
      verdict: distillVerdict(recordId),
    });
    expect(finished.kind).toBe("finished");

    const direct = await refused(
      host.handle.consolidate({
        idempotencyKey: "consolidate-direct-1",
        subject: "subject_one",
        target: "both",
      }),
    );
    expect(direct.code).toBe("INTERNAL_ERROR");
    expect(direct.details).toEqual({ kind: "reasoner_unavailable" });
    host.handle.close();
  } finally {
    await host.client.close();
  }
});

test("dismissEscalation requires unrestricted review or admin and refuses read_only", async () => {
  const mindId = "mind_reg5_escalation_guard";
  const options = { ...ownerOptions(), settlementPolicy: "human_review" as const };
  const client = await MindcoreClient.open(options);
  let ownerOpen = true;
  let handle: MindHandle | undefined;
  const runAs = async (principalId: string, body: (handle: MindHandle) => Promise<void>) => {
    const principalClient = await MindcoreClient.open({ ...options, principalId });
    try {
      const principalHandle = await principalClient.openMindAs(mindId, principalId);
      try {
        await body(principalHandle);
      } finally {
        principalHandle.close();
      }
    } finally {
      await principalClient.close();
    }
  };
  const ownerHasEscalation = async (escalationId: string) => {
    let listed = false;
    const ownerClient = await MindcoreClient.open(options);
    try {
      const ownerHandle = await ownerClient.openMindAs(mindId, "caller_one");
      try {
        listed = (await ownerHandle.listEscalations()).some(
          (item) => item.escalationId === escalationId,
        );
      } finally {
        ownerHandle.close();
      }
    } finally {
      await ownerClient.close();
    }
    return listed;
  };
  try {
    await client.createMind({ mindId, displayName: "Escalation Guard" });
    handle = await client.openMind(mindId);
    await handle.ensureSubject({ subjectId: "subject_one" });
    const recordId = await seedMemoryRecord(handle, "reg5-seed", "silver birch bark");
    for (let index = 0; index < 5; index += 1) {
      const step = await handle.consolidateStep({
        idempotencyKey: `reg5-consolidate-${index}`,
        subject: "subject_one",
        maxRecords: 32,
        target: "knowledge",
      });
      expect(step.kind).toBe("needs");
      const request = step.request;
      if (!request) throw new Error("expected a reasoner request");
      const finished = await handle.consolidateAnswer({
        callId: request.callId,
        verdict: distillVerdict(recordId),
      });
      expect(finished.kind).toBe("finished");
    }
    const listed = await handle.listEscalations();
    const ids = listed
      .filter((item) => item.kind === "consolidate")
      .map((item) => item.escalationId);
    expect(ids.length).toBe(5);
    const [recallId, contextId, reviewId, adminId, readOnlyId] = ids;
    if (!recallId || !contextId || !reviewId || !adminId || !readOnlyId) {
      throw new Error("expected five consolidate escalations");
    }

    await handle.issueGrant({
      principalId: "cell_reg5_recall",
      capabilities: ["recall"],
      idempotencyKey: "reg5-g-recall",
    });
    await handle.issueGrant({
      principalId: "cell_reg5_context",
      capabilities: ["recall", "review"],
      contextIds: ["ctx-a"],
      sharedAccess: false,
      idempotencyKey: "reg5-g-context",
    });
    await handle.issueGrant({
      principalId: "cell_reg5_review",
      capabilities: ["review"],
      idempotencyKey: "reg5-g-review",
    });
    await handle.issueGrant({
      principalId: "cell_reg5_admin",
      capabilities: ["admin"],
      idempotencyKey: "reg5-g-admin",
    });
    handle.close();
    await client.close();
    ownerOpen = false;

    await runAs("cell_reg5_recall", async (recallHandle) => {
      expect((await refused(recallHandle.dismissEscalation(recallId))).code).toBe("NOT_AUTHORIZED");
    });
    expect(await ownerHasEscalation(recallId)).toBe(true);

    await runAs("cell_reg5_context", async (contextHandle) => {
      expect((await refused(contextHandle.dismissEscalation(contextId))).code).toBe("NOT_AUTHORIZED");
    });
    expect(await ownerHasEscalation(contextId)).toBe(true);

    await runAs("cell_reg5_review", async (reviewHandle) => {
      const dismissed = await reviewHandle.dismissEscalation(reviewId);
      expect(dismissed.escalationId).toBe(reviewId);
    });

    await runAs("cell_reg5_admin", async (adminHandle) => {
      const dismissed = await adminHandle.dismissEscalation(adminId);
      expect(dismissed.escalationId).toBe(adminId);
    });

    const readOnlyClient = await MindcoreClient.open({ ...options, mode: "read_only" });
    try {
      const readOnlyHandle = await readOnlyClient.openMindAs(mindId, "caller_one");
      try {
        const refusal = await refused(readOnlyHandle.dismissEscalation(readOnlyId));
        expect(refusal.code).toBe("INTERNAL_ERROR");
        expect(refusal.details).toEqual({
          reason: "READ_ONLY_SECONDARY",
          retry_class: "retryable",
        });
      } finally {
        readOnlyHandle.close();
      }
    } finally {
      await readOnlyClient.close();
    }
  } finally {
    if (ownerOpen) {
      handle?.close();
      await client.close();
    }
  }
}, 180_000);
