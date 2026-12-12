// The Q05 lifecycle the `mindcore` nshm promises, driven through the declarations `nsh check`
// generates: no internal crate, no hand-written `.d.ts`, no window and no network.
import { expect, test } from "nsh/test";
import { MindcoreClient } from "mindcore";

/** A root of this run's own: the owner token is per physical database, so runs must not share. */
function freshRoot(): string {
  return `q05-authority-${Date.now()}-${Math.random().toString(36).slice(2)}`;
}

/** The structured refusal a call threw, or a failure naming what it threw instead. */
function refusalOf(error: unknown) {
  const refusal = MindcoreClient.parseRefusal(error);
  if (!refusal) {
    throw new Error(`not a Mindcore refusal: ${String(error)}`);
  }
  return refusal;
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

test("paged reads and the context pack reach past the collection bound", async () => {
  const client = await MindcoreClient.open({
    authorityRoot: freshRoot(),
    tenant: "tenant_one",
    principalId: "caller_one",
  });
  const mind = await client.createMind({ mindId: "mind_paged" });
  const handle = await client.openMind("mind_paged");

  // A page enumerates the Mind's live rows: its carrier is one of them.
  const page = await handle.knowledgeListPage({ limit: 512 });
  expect(page.entries.map((entry) => entry.entryId)).toEqual([mind.carrierEntryId]);
  expect(page.nextCursor ?? null).toBeNull();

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

  // The context pack streams the same admitted rows into its Knowledge slot.
  const recall = { subject: "subject_one", selection: { mode: "subject_all" }, maxItems: 2 };
  const pack = await handle.recallContext({ recall, maxTokens: 4096 });
  expect(pack.knowledge.map((entry) => entry.entryId)).toEqual([mind.carrierEntryId]);
  expect(pack.records).toEqual([]);
  expect(pack.tokensUsed).toBeGreaterThan(0);

  // The same refusals cross the pack's bounded plan.
  let cursor: unknown;
  try {
    await handle.recallContext({
      recall,
      maxTokens: 4096,
      knowledge: { pageSize: 2, cursor: "kp1.not-json" },
    });
  } catch (error) {
    cursor = error;
  }
  expect(refusalOf(cursor).code).toBe("CURSOR_INVALID");

  let over: unknown;
  try {
    await handle.recallContext({ recall, maxTokens: 4096, knowledge: { pageSize: 513 } });
  } catch (error) {
    over = error;
  }
  const refusal = refusalOf(over);
  expect(refusal.code).toBe("INVALID_INPUT");
  expect(refusal.message).toContain("512");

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
