// Integration tests for the Mind Viewer workbench state layer against real `MindcoreClient`
// authorities: EN/ZH search, deterministic Agent Context Preview, pending candidate review (with
// Option 2a pure-SQLite review in `shared_sqlite`), and Knowledge supersede/revoke with CAS fencing.
import { expect, test } from "nsh/test";
import { Storage } from "nsh";
import { MindcoreClient } from "mindcore";
import type {
  AdmittedDocument,
  DocumentImportResult,
  MindHandle,
  RoleReply,
  RoleRequest,
} from "mindcore";
import {
  createSession,
  isReadOnlySecondary,
  openClient,
  runCandidateReview,
} from "./minds";
import {
  countCrossTabHits,
  filterReadingItems,
  loadFamily,
  matchesReadingQuery,
  type FamilyKind,
  type ReadingItem,
} from "./reading";
import {
  isRevisionConflict,
  ledgerNamespaceFor,
  loadContextPreview,
  loadPendingCandidates,
  loadWithdrawnKnowledge,
  recordWithdrawnKnowledge,
  reviewCandidate,
  revokeKnowledgeItem,
  supersedeKnowledgeItem,
} from "./workbench";

const TENANT = "local";
const PRINCIPAL = "local_viewer";
const STATION = "白湖科考站";
const DOC_FACT = "白湖站决定夜间由两人轮守。";
const DOC_KNOWLEDGE = "许师傅记录了北坡的鼠类数量。";
const DOC_TEXT = [
  "白湖科考站站务记录",
  "",
  "10 月 22 日，",
  DOC_FACT,
  DOC_KNOWLEDGE,
].join("\n");
const MEMORY_TEXT = "白湖站决定夜间由两人轮守。";
const KNOWLEDGE_TEXT = "许师傅记录了北坡的鼠类数量。";
const KNOWLEDGE_UPDATED = "许师傅确认北坡鼠类数量比九月下降。";
const CANDIDATE_ADOPT_TEXT = "Station generator fuel checked at dawn.";
const CANDIDATE_DISMISS_TEXT = "Temporary unverified wind rumour.";

function testRoot(): string {
  return `.nsh/mind-viewer-workbench-test-${Date.now()}-${crypto.randomUUID()}`;
}

function output(value: unknown): RoleReply {
  return { kind: "output", value };
}

function replyFor(request: RoleRequest): RoleReply {
  const payload = JSON.parse(request.payload) as Record<string, unknown>;
  switch (request.role) {
    case "access":
      return output({
        access: "experienced",
        anchors: [DOC_FACT],
        date_quote: "10 月 22 日",
      });
    case "extractor":
      return output({
        claims: [
          {
            family: "memory",
            kind: "decision",
            text: MEMORY_TEXT,
            as_of: "10 月 22 日",
            facts: [DOC_FACT],
            prior: [],
          },
          {
            family: "knowledge",
            kind: "observation",
            text: KNOWLEDGE_TEXT,
            as_of: "10 月 22 日",
            facts: [DOC_KNOWLEDGE],
            prior: [],
          },
        ],
      });
    case "reviewer": {
      if (Array.isArray(payload["claims"])) {
        return output({
          decisions: [
            { index: 0, action: "accept", reason: "quoted from document" },
            { index: 1, action: "accept", reason: "quoted from document" },
          ],
        });
      }
      const judgments = Array.isArray(payload["judgments"]) ? payload["judgments"] : [];
      return output({
        decisions: judgments.map((_item, index) => ({
          index,
          action: "accept",
          reason: "cited by settled items",
        })),
      });
    }
    case "synthesis": {
      const items = Array.isArray(payload["batch_items"]) ? (payload["batch_items"] as { id?: string }[]) : [];
      return output({
        judgments: [
          {
            target: "夜间值守",
            statement: "夜间由两人轮守。",
            as_of: "10 月 22 日",
            supersedes: null,
            evidence: items.map((item) => item.id),
          },
        ],
      });
    }
  }
  throw new Error(`no scripted answer for the ${request.role} role`);
}

async function seedStation(root: string): Promise<{ mindId: string; document: AdmittedDocument }> {
  const client = await openClient(root);
  try {
    const mind = await client.createMind({ displayName: STATION });
    await client.saveProfile(mind.id, {
      name: STATION,
      tags: ["科考站"],
      description: "工作台集成测试站点。",
      aliases: ["白湖站"],
    });
    const handle: MindHandle = await client.openMind(mind.id);
    try {
      const imported: DocumentImportResult = await handle.importDocuments({
        batchId: "workbench-october",
        documents: [{ bytes: DOC_TEXT, path: "logs/october-station.md" }],
      });
      let step = await handle.startIngest({ runId: "workbench-run-1", import: imported });
      while (step.kind === "needs") {
        const request = step.request;
        if (!request) throw new Error("a needs step carries no request");
        step = await handle.ingestAnswer({
          runId: "workbench-run-1",
          callId: request.callId,
          reply: replyFor(request),
        });
      }
      if (step.status?.state !== "completed") {
        throw new Error(`Seed run did not complete: ${JSON.stringify(step.status)}`);
      }
      return { mindId: mind.id, document: imported.documents[0] };
    } finally {
      handle.close();
    }
  } finally {
    await client.close();
  }
}

async function captureCandidate(
  root: string,
  mindId: string,
  key: string,
  text: string,
): Promise<string> {
  const client = await openClient(root);
  try {
    const handle = await client.openMind(mindId);
    try {
      const subject = `subj_${mindId}`;
      await handle.ensureSubject({ subjectId: subject });
      const captured = await handle.capture({
        idempotencyKey: key,
        subject,
        text,
        extensions: {
          mindcore: {
            source_id: `docs/${key}`,
            quote_span: {
              start: 0,
              end: new TextEncoder().encode(text).length,
            },
          },
        },
      });
      return captured.candidateIds[0];
    } finally {
      handle.close();
    }
  } finally {
    await client.close();
  }
}

function makeItem(partial: Partial<ReadingItem> & Pick<ReadingItem, "id" | "text">): ReadingItem {
  return {
    date: null,
    path: null,
    evidence: [],
    tag: null,
    prior: null,
    ...partial,
  };
}

test("EN/ZH search helpers match tokens across text, path, and date and count cross-tab hits", () => {
  const mem1 = makeItem({
    id: "m1",
    text: "白湖站决定夜间由两人轮守。",
    path: "logs/october-station.md",
    date: "10 月 22 日",
  });
  const mem2 = makeItem({
    id: "m2",
    text: "Generator fuel checked at dawn.",
    path: "logs/equipment.md",
    date: "2026-10-25",
  });
  const know1 = makeItem({
    id: "k1",
    text: "许师傅记录了北坡的鼠类数量。",
    path: "logs/north-slope.md",
    date: "10 月 22 日",
  });
  const cog1 = makeItem({
    id: "c1",
    text: "夜间值守需要两人配合。",
    path: "logs/october-station.md",
    date: "10 月 22 日",
  });

  // Single and multi-token CJK + English AND matching.
  expect(matchesReadingQuery(mem1, "   ")).toBe(true);
  expect(matchesReadingQuery(mem1, "两人 10 月")).toBe(true);
  expect(matchesReadingQuery(mem1, "两人 北坡")).toBe(false);
  expect(matchesReadingQuery(mem2, "GENERATOR logs/equipment")).toBe(true);
  expect(matchesReadingQuery(mem2, "generator 2026-10-25")).toBe(true);
  expect(matchesReadingQuery(mem2, "generator 2027")).toBe(false);

  expect(filterReadingItems([mem1, mem2], "fuel").map((item) => item.id)).toEqual(["m2"]);
  expect(filterReadingItems([mem1, mem2], "").map((item) => item.id)).toEqual(["m1", "m2"]);

  const byFamily: Record<FamilyKind, ReadingItem[]> = {
    memory: [mem1, mem2],
    knowledge: [know1],
    cognition: [cog1],
  };
  expect(countCrossTabHits(byFamily, "knowledge", "夜间")).toEqual([
    { family: "memory", label: "记忆", count: 1 },
    { family: "cognition", label: "认知", count: 1 },
  ]);
  expect(countCrossTabHits(byFamily, "memory", "   ")).toEqual([]);
});

test("workbench end-to-end: context preview, candidate review, supersede/revoke, and conflict detection", async () => {
  const root = testRoot();
  const { mindId } = await seedStation(root);

  // Capture two pending candidates: one to adopt, one to dismiss.
  const adoptId = await captureCandidate(root, mindId, "cap-adopt-1", CANDIDATE_ADOPT_TEXT);
  const dismissId = await captureCandidate(root, mindId, "cap-dismiss-1", CANDIDATE_DISMISS_TEXT);

  const client = await openClient(root);
  try {
    // 1. Agent Context Preview (compact vs standard) on real assembleMindFrame + recallContext.
    const compact = await loadContextPreview(mindId, "白湖", "compact", { client });
    const standard = await loadContextPreview(mindId, "白湖", "standard", { client });
    expect(compact.preset).toBe("compact");
    expect(standard.preset).toBe("standard");
    expect(standard.empty).toBe(false);
    expect(standard.budgetedHits.some((item) => item.text.includes(KNOWLEDGE_TEXT))).toBe(true);
    expect(standard.budgetedHits.some((item) => item.text.includes(MEMORY_TEXT))).toBe(true);
    expect(standard.budgetedHits.length).toBeGreaterThanOrEqual(compact.budgetedHits.length);

    // 2. Pending candidates list + adopt + dismiss.
    const pendingBefore = await loadPendingCandidates(mindId, { client });
    expect(pendingBefore.restricted).toBe(false);
    expect(pendingBefore.items.map((item) => item.id).sort()).toEqual([adoptId, dismissId].sort());

    const toAdopt = pendingBefore.items.find((item) => item.id === adoptId)!;
    const toDismiss = pendingBefore.items.find((item) => item.id === dismissId)!;
    expect(toAdopt.text).toBe(CANDIDATE_ADOPT_TEXT);

    const adopted = await reviewCandidate(mindId, toAdopt, "adopt", { client });
    expect(adopted.outcome).toBe("promoted");
    expect(adopted.recordIds.length).toBe(1);

    const dismissed = await reviewCandidate(mindId, toDismiss, "dismiss", { client });
    expect(dismissed.outcome).toBe("dropped");

    const pendingAfter = await loadPendingCandidates(mindId, { client });
    expect(pendingAfter.items).toEqual([]);

    const memoryAfterAdopt = await loadFamily(mindId, "memory", null, { client });
    expect(memoryAfterAdopt.items.some((item) => item.text === CANDIDATE_ADOPT_TEXT)).toBe(true);
    const previewAfterAdopt = await loadContextPreview(mindId, "generator", "standard", { client });
    expect(previewAfterAdopt.budgetedHits.some((item) => item.text === CANDIDATE_ADOPT_TEXT)).toBe(true);

    // 3. Supersede Knowledge fact: replacement carries priorVersions; old fact disappears everywhere.
    const knowledgeBefore = await loadFamily(mindId, "knowledge", null, { client });
    expect(knowledgeBefore.items.length).toBe(1);
    const original = knowledgeBefore.items[0];
    expect(original.text).toBe(KNOWLEDGE_TEXT);
    expect(typeof original.revision).toBe("number");

    // 4. Stale revision conflict is detected by isRevisionConflict without mutating target.
    let staleError: unknown = null;
    try {
      await supersedeKnowledgeItem(
        mindId,
        { ...original, revision: (original.revision ?? 1) + 99 },
        "应被乐观锁拒绝的修改。",
        { client },
      );
    } catch (error) {
      staleError = error;
    }
    expect(isRevisionConflict(staleError)).toBe(true);

    const stillOriginal = await loadFamily(mindId, "knowledge", null, { client });
    expect(stillOriginal.items.map((item) => item.text)).toEqual([KNOWLEDGE_TEXT]);

    // Real supersede succeeds cleanly.
    const superseded = await supersedeKnowledgeItem(mindId, original, KNOWLEDGE_UPDATED, { client });
    expect(superseded.priorVersions.length).toBe(1);
    expect(superseded.priorVersions[0].text).toBe(KNOWLEDGE_TEXT);

    const knowledgeAfterSupersede = await loadFamily(mindId, "knowledge", null, { client });
    expect(knowledgeAfterSupersede.items.map((item) => item.text)).toEqual([KNOWLEDGE_UPDATED]);
    const replacement = knowledgeAfterSupersede.items[0];
    expect(replacement.priorVersions?.[0]?.text).toBe(KNOWLEDGE_TEXT);

    const previewAfterSupersede = await loadContextPreview(mindId, "北坡", "standard", { client });
    expect(previewAfterSupersede.budgetedHits.some((item) => item.text === KNOWLEDGE_UPDATED)).toBe(true);
    expect(previewAfterSupersede.budgetedHits.some((item) => item.text === KNOWLEDGE_TEXT)).toBe(false);

    // 5. Revoke Knowledge fact: hidden from knowledge/search/context preview & persisted in ledger.
    let revokeStaleError: unknown = null;
    try {
      await revokeKnowledgeItem(
        mindId,
        { ...replacement, revision: (replacement.revision ?? 1) + 99 },
        { client },
        "workbench-test",
      );
    } catch (error) {
      revokeStaleError = error;
    }
    expect(isRevisionConflict(revokeStaleError)).toBe(true);

    const revoked = await revokeKnowledgeItem(mindId, replacement, { client }, "workbench-test");
    expect(revoked.entryId).toBe(replacement.id);
    expect(revoked.withdrawn.text).toBe(KNOWLEDGE_UPDATED);

    const knowledgeAfterRevoke = await loadFamily(mindId, "knowledge", null, { client });
    expect(knowledgeAfterRevoke.items).toEqual([]);
    const previewAfterRevoke = await loadContextPreview(mindId, "北坡", "standard", { client });
    expect(previewAfterRevoke.budgetedHits.some((item) => item.text === KNOWLEDGE_UPDATED)).toBe(false);

    const ledger = await loadWithdrawnKnowledge(mindId, "workbench-test");
    expect(ledger.length).toBe(1);
    expect(ledger[0].entryId).toBe(replacement.id);
    expect(ledger[0].text).toBe(KNOWLEDGE_UPDATED);
  } finally {
    await client.close();
  }
}, 90_000);

test("Option 2a: pure-SQLite review succeeds without journalDir while journaled secondary refuses", async () => {
  const root = testRoot();
  const { mindId } = await seedStation(root);
  const candidateId = await captureCandidate(root, mindId, "cap-opt2a-1", "Pure SQLite review check.");

  // Verify runCandidateReview opens with journal omitted and works cleanly on the authority.
  const reviewed = await runCandidateReview(root, async (client) => {
    const handle = await client.openMind(mindId);
    try {
      return await handle.review({
        idempotencyKey: `opt2a-${crypto.randomUUID()}`,
        candidateId,
        decision: { action: "promote" },
      });
    } finally {
      handle.close();
    }
  });
  expect(reviewed.outcome).toBe("promoted");

  // Also verify a journal-attached read_only secondary refuses review with READ_ONLY_SECONDARY
  // (cross-process shared_sqlite lock contention is covered in crates/mindcore-nshm/tests/multiprocess_rw.rs;
  // in-process second open on the same DB is refused STORE_ALREADY_OPEN).
  const ro = await MindcoreClient.open({
    authorityRoot: root,
    tenant: TENANT,
    principalId: PRINCIPAL,
    journalDir: `${root}/tenants/${TENANT}`,
    mode: "read_only",
  });
  try {
    const handle = await ro.openMind(mindId);
    try {
      let caught: unknown = null;
      try {
        await handle.review({
          idempotencyKey: `opt2a-refused-${crypto.randomUUID()}`,
          candidateId,
          decision: { action: "drop" },
        });
      } catch (error) {
        caught = error;
      }
      expect(isReadOnlySecondary(caught)).toBe(true);
    } finally {
      handle.close();
    }
  } finally {
    await ro.close();
  }
}, 60_000);

test("createSession never deadlocks when client.close() rejects in runWithJournal or runReview", async () => {
  let journalCloseAttempts = 0;
  let reviewCloseAttempts = 0;
  const fakeOpen: typeof openClient = async (_root, options) => {
    const withJournal = options?.withJournal !== false;
    return {
      async close() {
        if (withJournal) {
          journalCloseAttempts++;
          if (journalCloseAttempts === 1) {
            throw new Error("simulated journal close failure");
          }
          return;
        }
        reviewCloseAttempts++;
        if (reviewCloseAttempts === 1) {
          throw new Error("simulated review close failure");
        }
      },
    } as unknown as MindcoreClient;
  };

  const session = createSession("fake-root", fakeOpen);
  const releaseJournal = Promise.withResolvers<void>();
  const journalStarted = Promise.withResolvers<void>();

  // 1. Start a journaled call and queue a review call behind it; fail the journal client.close().
  const firstJournal = session(async () => {
    journalStarted.resolve();
    await releaseJournal.promise;
    return "first-ok";
  });
  await journalStarted.promise;
  const firstReview = session.review!(async () => "review-ok");
  releaseJournal.resolve();

  let journalError: unknown = null;
  try {
    await firstJournal;
  } catch (error) {
    journalError = error;
  }
  expect(journalError instanceof Error).toBe(true);
  expect((journalError as Error).message).toContain("simulated journal close failure");

  // Queued review must wake up from waitForIdle() and run even though journal close threw;
  // then fail review client.close() and confirm a subsequent journaled call is never deadlocked!
  const waitingJournal = session(async () => "after-review-ok");
  let reviewError: unknown = null;
  try {
    await firstReview;
  } catch (error) {
    reviewError = error;
  }
  expect(reviewError instanceof Error).toBe(true);
  expect((reviewError as Error).message).toContain("simulated review close failure");

  expect(await waitingJournal).toBe("after-review-ok");
  expect(await session.review!(async () => "second-review-ok")).toBe("second-review-ok");
});

test("withdrawn ledger clears stale cache on null and isolates distinct authority namespaces", async () => {
  const mindId = `mind_${crypto.randomUUID()}`;
  const nsA = ledgerNamespaceFor("/tmp/authority-a/mindcore");
  const nsB = ledgerNamespaceFor("/tmp/authority-b/mindcore");
  expect(nsA).not.toBe(nsB);
  expect(nsA).not.toContain("/tmp/authority-a");

  await recordWithdrawnKnowledge(
    mindId,
    {
      entryId: "ke_a",
      text: "Authority A revoked fact",
      date: "2026-12-26",
      path: "a.md",
      withdrawnAt: "2026-12-26T00:00:00.000Z",
      revision: 2,
      evidence: [],
    },
    nsA,
  );
  await recordWithdrawnKnowledge(
    mindId,
    {
      entryId: "ke_b",
      text: "Authority B revoked fact",
      date: "2026-12-26",
      path: "b.md",
      withdrawnAt: "2026-12-26T00:00:00.000Z",
      revision: 3,
      evidence: [],
    },
    nsB,
  );

  expect((await loadWithdrawnKnowledge(mindId, nsA)).map((item) => item.entryId)).toEqual(["ke_a"]);
  expect((await loadWithdrawnKnowledge(mindId, nsB)).map((item) => item.entryId)).toEqual(["ke_b"]);

  // Removing the persisted Storage key returns null and must clear the in-memory mirror.
  await Storage.removeItem(`withdrawnKnowledge:${nsA}:${mindId}`);
  expect(await loadWithdrawnKnowledge(mindId, nsA)).toEqual([]);
  expect((await loadWithdrawnKnowledge(mindId, nsB)).map((item) => item.entryId)).toEqual(["ke_b"]);
  await Storage.removeItem(`withdrawnKnowledge:${nsB}:${mindId}`);
});

test("loadPendingCandidates handles NOT_AUTHORIZED as restricted and rethrows unexpected fallback errors", async () => {
  const notAuthorizedError = () => {
    const err = new Error("forbidden") as Error & { code: string };
    err.code = "NOT_AUTHORIZED";
    return err;
  };
  const fakeClient = (onList: (scope: { profileSubject?: boolean }) => Promise<unknown>) =>
    ({
      async openMind() {
        return {
          listCandidates: onList,
          close() {},
        };
      },
    }) as unknown as MindcoreClient;

  // Profile query throws NOT_AUTHORIZED -> restricted: true, items: [].
  const restricted = await loadPendingCandidates("mind_restricted", {
    client: fakeClient(async () => {
      throw notAuthorizedError();
    }),
  });
  expect(restricted).toEqual({ items: [], restricted: true });

  // Profile succeeds, fallback default-subject query throws NOT_AUTHORIZED -> suppressed.
  const partial = await loadPendingCandidates("mind_partial", {
    client: fakeClient(async (scope) => {
      if (scope.profileSubject) {
        return { candidates: [], nextCursor: null };
      }
      throw notAuthorizedError();
    }),
  });
  expect(partial).toEqual({ items: [], restricted: false });

  // Profile succeeds, fallback throws unexpected error -> rethrown (not swallowed).
  let unexpected: unknown = null;
  try {
    await loadPendingCandidates("mind_boom", {
      client: fakeClient(async (scope) => {
        if (scope.profileSubject) {
          return { candidates: [], nextCursor: null };
        }
        throw new Error("unexpected storage failure");
      }),
    });
  } catch (error) {
    unexpected = error;
  }
  expect(unexpected instanceof Error).toBe(true);
  expect((unexpected as Error).message).toContain("unexpected storage failure");
});
