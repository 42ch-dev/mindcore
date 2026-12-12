// The Q05–Q07 lifecycle the `mindcore` nshm promises, driven through the declarations `nsh check`
// generates: no internal crate, no hand-written `.d.ts`, no window, no network, no provider.
import { expect, test } from "nsh/test";
import { MindcoreClient } from "mindcore";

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

/** The structured refusal a call threw, or a failure naming what it threw instead. */
function refusalOf(error: unknown) {
  const refusal = MindcoreClient.parseRefusal(error);
  if (!refusal) {
    throw new Error(`not a Mindcore refusal: ${String(error)}`);
  }
  return refusal;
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

  // The context pack streams the same admitted rows into its Knowledge slot, page by page.
  const pack = await handle.recallContext({
    recall: recallInput,
    maxTokens: 2_000_000,
    knowledge: { pageSize: 512 },
  });
  expect(pack.knowledge.map((row) => row.entryId)).toEqual(listed);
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
