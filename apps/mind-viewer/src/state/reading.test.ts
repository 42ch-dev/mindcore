// The reader against the real generated module and one synthetic authority: the three families,
// their exact passages, the judgment history, paging past the page bound, tags and scopes from two
// real runs, one Mind never showing another's items, and the mounted column's keyboard disclosure.
//
// One test, because `nsh test` runs one file's tests together and they would share one authority.
import { expect, open, test } from "nsh/test";
import type { App } from "nsh/test";
import { MindcoreClient } from "mindcore";
import type {
  AdmittedDocument,
  DocumentImportResult,
  EvidenceRef,
  MindHandle,
  RoleReply,
  RoleRequest,
} from "mindcore";
import { createSession } from "./minds";
import {
  belongsToLatestRun,
  evidenceCount,
  loadFamily,
  loadPassages,
  readFamily,
  readPassages,
} from "./reading";

const ROOT = `.nsh/mind-viewer-test-${Date.now()}-${crypto.randomUUID()}`;
const TENANT = "local";
const PRINCIPAL = "local_viewer";
const STATION = "白湖科考站";
const BLANK = "这个 Mind 还是空的。导入一个文件夹或 ZIP，解析检查后再开始分析。";
const FIXTURE_KEY = "readingFixture";

/** 记忆 items */
const M1 = "白湖站决定夜间由两人轮守。";
const M2 = "联合巡查改为三人轮守。";
/** 知识 item */
const K1 = "许师傅报告了北坡的鼠类观察。";
/** judgments */
const J1 = "夜间由两人轮守。";
const J2 = "联合巡查改为三人轮守，记录随班移交。";

const OCTOBER = [
  "白湖科考站站务会议纪要",
  "",
  "10 月 22 日，站务会议决定夜间由两人轮守。",
  "许师傅在会上报告了北坡的鼠类观察，程野记录。",
  "",
].join("\n");
const F1A = "10 月 22 日，站务会议决定夜间由两人轮守。";
const F1B = "许师傅在会上报告了北坡的鼠类观察，程野记录。";

const NOVEMBER = [
  "白湖科考站十一月联合巡查记录",
  "",
  "11 月 21 日，联合巡查改为三人轮守，夜间记录随班移交。",
  "北坡的鼠类观察已并入巡查报告。",
  "",
].join("\n");
const F2A = "11 月 21 日，联合巡查改为三人轮守，夜间记录随班移交。";
const F2B = "北坡的鼠类观察已并入巡查报告。";

const DIRECTORY = ["白湖站资料目录", "", "第一条 观测记录按日归档。", ""].join("\n");
const DIRECTORY_QUOTE = "第一条 观测记录按日归档。";

/** One claim a scripted extractor answers with, its facts quoted from the document. */
interface Claim {
  family: "memory" | "knowledge";
  kind: string;
  text: string;
  asOf: string;
  facts: string[];
}

/** What one run settles: its claims, and the judgment it may form. */
interface Script {
  anchor: string | null;
  dateQuote: string | null;
  claims: Claim[];
  judgment: { target: string; statement: string; asOf: string; supersedes: "current" | null } | null;
}

function output(value: unknown): RoleReply {
  return { kind: "output", value };
}

/** The scripted answer to one role call, read from the payload the library rendered. */
function replyFor(request: RoleRequest, script: Script): RoleReply {
  const payload = JSON.parse(request.payload) as Record<string, unknown>;
  switch (request.role) {
    case "access":
      if (script.anchor === null) return output({ access: "none", anchors: [], date_quote: null });
      return output({ access: "experienced", anchors: [script.anchor], date_quote: script.dateQuote });
    case "extractor":
      return output({
        claims: script.claims.map((claim) => ({
          family: claim.family,
          kind: claim.kind,
          text: claim.text,
          as_of: claim.asOf,
          facts: claim.facts,
          prior: [],
        })),
      });
    case "reviewer": {
      if (Array.isArray(payload["claims"])) {
        return output({
          decisions: script.claims.map((_claim, index) => ({
            index,
            action: "accept",
            reason: "quoted from the batch",
          })),
        });
      }
      const judgments = Array.isArray(payload["judgments"]) ? payload["judgments"] : [];
      return output({
        decisions: listOf(judgments).map((_judgment, index) => ({
          index,
          action: "accept",
          reason: "cited by settled items",
        })),
      });
    }
    case "synthesis": {
      const judgment = script.judgment;
      if (judgment === null) {
        return output({ judgments: [] });
      }
      const items = listOf(payload["batch_items"]) as { id?: string }[];
      const current = listOf(payload["current_judgments"]) as { id?: string }[];
      const supersedes = judgment.supersedes === "current" ? (current[0]?.id ?? null) : null;
      return output({
        judgments: [
          {
            target: judgment.target,
            statement: judgment.statement,
            as_of: judgment.asOf,
            supersedes,
            evidence: items.map((item) => item.id),
          },
        ],
      });
    }
  }
  throw new Error(`no scripted answer for the ${request.role} role`);
}

function listOf(value: unknown): unknown[] {
  return Array.isArray(value) ? value : [];
}

/** Drives one run to its end through the real step and answer continuation. */
async function run(
  handle: MindHandle,
  runId: string,
  imported: DocumentImportResult,
  script: Script,
): Promise<void> {
  let step = await handle.startIngest({ runId, import: imported });
  while (step.kind === "needs") {
    const request = step.request;
    if (request === undefined || request === null) {
      throw new Error("a needs step carries no request");
    }
    step = await handle.ingestAnswer({
      runId,
      callId: request.callId,
      reply: replyFor(request, script),
    });
  }
  if (step.status?.state !== "completed") {
    throw new Error(`Run ${runId} did not settle: ${JSON.stringify(step.status)}`);
  }
}

/** One Mind with its saved definition, created through the real module. */
async function makeMind(client: MindcoreClient, name: string): Promise<string> {
  const mind = await client.createMind({ displayName: name });
  await client.saveProfile(mind.id, {
    name,
    tags: ["科考站"],
    description: null,
    aliases: [],
  });
  return mind.id;
}

/** One settled-shape Knowledge entry anchored to the pinned document version `document`. */
function anchoredEntry(
  entryId: string,
  summary: string,
  document: AdmittedDocument,
  start: number,
  end: number,
  asOf: string,
) {
  return {
    schema_version: 1,
    entry_id: entryId,
    entry_type: "fact",
    canonical_name: "record",
    status: "confirmed",
    body: { summary },
    extensions: {},
    source_anchor: {
      schema_version: 1,
      source_id: document.entryId,
      span: { start, end },
      extensions: {
        mindcore: {
          source_id: document.entryId,
          quote_span: {
            byte_start: start,
            byte_end: end,
            as_of: asOf,
            facts: [
              {
                documentId: document.entryId,
                version: document.version,
                byteStart: start,
                byteEnd: end,
                digest: document.digest,
              },
            ],
            prior: [],
          },
        },
      },
    },
  };
}

test("read three families, their exact passages and their judgment history", async () => {
  const apps: App[] = [];
  const client = await MindcoreClient.open({
    authorityRoot: ROOT,
    journalDir: `${ROOT}/tenants/${TENANT}`,
    tenant: TENANT,
    principalId: PRINCIPAL,
  });
  let station = "";
  let pagedMind = "";
  let bareMind = "";
  let emptyMind = "";
  let waitingMind = "";
  let quietMind = "";
  let novemberEvidence: EvidenceRef[] = [];
  try {
    // ---- Two real runs on one Mind: a memory, a knowledge item and a judgment, then a revision.
    station = await makeMind(client, STATION);
    const handle = await client.openMind(station);
    const october = await handle.importDocuments({
      batchId: "october",
      documents: [{ bytes: OCTOBER, path: "october.md" }],
    });
    await run(handle, "run-october", october, {
      anchor: F1A,
      dateQuote: "10 月 22 日",
      claims: [
        { family: "memory", kind: "decision", text: M1, asOf: "10 月 22 日", facts: [F1A] },
        { family: "knowledge", kind: "observation", text: K1, asOf: "10 月 22 日", facts: [F1B] },
      ],
      judgment: { target: "夜间值守", statement: J1, asOf: "10 月 22 日", supersedes: null },
    });
    const november = await handle.importDocuments({
      batchId: "november",
      documents: [{ bytes: NOVEMBER, path: "november.md" }],
    });
    await run(handle, "run-november", november, {
      anchor: F2A,
      dateQuote: "11 月 21 日",
      claims: [
        { family: "memory", kind: "decision", text: M2, asOf: "11 月 21 日", facts: [F2A, F2B] },
      ],
      judgment: {
        target: "夜间值守",
        statement: J2,
        asOf: "11 月 21 日",
        supersedes: "current",
      },
    });

    // ---- 记忆: two items, each with its own date, path and exact passage count.
    const memory = await readFamily(handle, "memory", null);
    expect(memory.length).toBe(2);
    const first = memory.find((item) => item.text === M1);
    const second = memory.find((item) => item.text === M2);
    expect(first?.date).toBe("10 月 22 日");
    expect(first?.path).toBe("october.md");
    expect(first?.evidence.length).toBe(1);
    expect(typeof first?.revision).toBe("number");
    expect(first === undefined ? null : evidenceCount("memory", first)).toBeNull();
    expect(second?.date).toBe("11 月 21 日");
    expect(second?.path).toBe("november.md");
    expect(second?.evidence.length).toBe(2);
    expect(second === undefined ? null : evidenceCount("memory", second)).toBe("等 2 处");

    // ---- Two references of one item cut from the pinned bytes, exactly.
    const secondPassages =
      second === undefined ? [] : await readPassages(handle, second.evidence);
    expect(secondPassages.map((passage) => passage.text)).toEqual([F2A, F2B]);
    expect(secondPassages.map((passage) => passage.path)).toEqual([
      "november.md",
      "november.md",
    ]);
    novemberEvidence = second?.evidence ?? [];

    // ---- 知识: one item, dated by the document's own receipt.
    const knowledge = await readFamily(handle, "knowledge", null);
    expect(knowledge.length).toBe(1);
    expect(knowledge[0]?.text).toBe(K1);
    expect(knowledge[0]?.date).toBe("10 月 22 日");
    expect(knowledge[0]?.path).toBe("october.md");
    const knowledgePassages =
      knowledge[0] === undefined ? [] : await readPassages(handle, knowledge[0].evidence);
    expect(knowledgePassages.map((passage) => passage.text)).toEqual([F1B]);

    // ---- 认知: the current judgment once, with the earlier one and its evidence.
    const judgments = await readFamily(handle, "cognition", null);
    expect(judgments.length).toBe(1);
    const current = judgments[0];
    expect(current?.text).toBe(J2);
    expect(current?.date).toBe("11 月 21 日");
    expect(current?.evidence.length).toBe(2);
    expect(current === undefined ? null : evidenceCount("cognition", current)).toBe("依据 2 处");
    expect(current?.prior?.statement).toBe(J1);
    expect(current?.prior?.date).toBe("10 月 22 日");
    expect(current?.prior?.evidence.length).toBe(2);
    expect(current?.priorChain?.map((entry) => entry.statement)).toEqual([J1]);
    const priorPassages =
      current?.prior === undefined || current?.prior === null
        ? []
        : await readPassages(handle, current.prior.evidence);
    expect(priorPassages.map((passage) => passage.text)).toEqual([F1A, F1B]);

    // ---- The latest run's own scope: only what it settled, marked 新增 or 更新.
    const latestMemory = await readFamily(handle, "memory", "run-november");
    expect(latestMemory.length).toBe(2);
    expect(latestMemory.filter(belongsToLatestRun).map((item) => item.text)).toEqual([M2]);
    expect(latestMemory.filter(belongsToLatestRun)[0]?.tag).toBe("new");
    const latestKnowledge = await readFamily(handle, "knowledge", "run-november");
    expect(latestKnowledge.filter(belongsToLatestRun).length).toBe(0);
    const latestJudgments = await readFamily(handle, "cognition", "run-november");
    expect(latestJudgments.length).toBe(1);
    expect(latestJudgments[0]?.tag).toBe("revised");

    // ---- A second Mind past the 512-row page bound: 513 rows page without loss or mixing.
    pagedMind = await makeMind(client, "白湖站资料");
    const paged = await client.openMind(pagedMind);
    const directory = await paged.importDocuments({
      batchId: "directory",
      documents: [{ bytes: DIRECTORY, path: "directory.md" }],
    });
    const document = directory.documents[0];
    const start = Buffer.byteLength(DIRECTORY.slice(0, DIRECTORY.indexOf(DIRECTORY_QUOTE)));
    const end = start + Buffer.byteLength(DIRECTORY_QUOTE);
    let cursor: string | null = null;
    for (let index = 0; index < 513; index++) {
      if (index === 512) {
        const page = await paged.knowledgeListPage({ limit: 1 });
        cursor = page.nextCursor ?? null;
        expect(cursor).not.toBeNull();
      }
      const entryId = `paging-${String(index).padStart(3, "0")}`;
      await paged.knowledgePut({
        idempotencyKey: entryId,
        entry: anchoredEntry(
          entryId,
          `第 ${index} 条观测记录。`,
          document,
          start,
          end,
          "11 月 21 日",
        ),
      });
    }
    await expect(paged.knowledgeListPage({ limit: 1, cursor })).rejects.toThrow();
    const pagedItems = await readFamily(paged, "knowledge", null);
    expect(pagedItems.length).toBe(513);
    expect(new Set(pagedItems.map((item) => item.text)).size).toBe(513);
    expect(pagedItems.some((item) => item.text === "第 0 条观测记录。")).toBe(true);
    expect(pagedItems.some((item) => item.text === "第 512 条观测记录。")).toBe(true);
    expect(pagedItems.some((item) => item.text === M1)).toBe(false);
    const stationItems = await readFamily(handle, "knowledge", null);
    expect(stationItems.some((item) => item.text === "第 0 条观测记录。")).toBe(false);

    // ---- A blank Mind has no documents or analysis.
    emptyMind = await makeMind(client, "北坡观测点");
    const empty = await client.openMind(emptyMind);
    expect((await readFamily(empty, "memory", null)).length).toBe(0);
    // ---- Empty memory at the first unanswered request vs a confirmed no-inference run.
    waitingMind = await makeMind(client, "山谷观测点");
    const waiting = await client.openMind(waitingMind);
    const waitingImport = await waiting.importDocuments({
      batchId: "waiting", documents: [{ bytes: DIRECTORY, path: "directory.md" }],
    });
    const needs = await waiting.startIngest({ runId: "waiting", import: waitingImport });
    expect(needs.kind).toBe("needs");
    expect(needs.request?.role).toBe("access");
    waiting.close();

    quietMind = await makeMind(client, "东岸观测点");
    const quiet = await client.openMind(quietMind);
    const quietImport = await quiet.importDocuments({
      batchId: "quiet", documents: [{ bytes: DIRECTORY, path: "directory.md" }],
    });
    await run(quiet, "quiet", quietImport, {
      anchor: null, dateQuote: null, claims: [], judgment: null,
    });
    expect((await quiet.ingestStatus("quiet")).documents[0]?.state).toBe("nothing_to_infer");
    quiet.close();

    // ---- A record without a stored reference set: no passage, no date, no path, no count.
    bareMind = await makeMind(client, "无出处观测点");
    const bare = await client.openMind(bareMind);
    const bareDocument = await bare.importDocuments({
      batchId: "bare",
      documents: [{ bytes: DIRECTORY, path: "directory.md" }],
    });
    await bare.knowledgePut({
      idempotencyKey: "bare",
      entry: {
        schema_version: 1,
        entry_id: "bare-fact",
        entry_type: "fact",
        canonical_name: "note",
        status: "confirmed",
        body: { summary: "没有存下出处的一句话。" },
        extensions: {},
        source_anchor: {
          schema_version: 1,
          source_id: bareDocument.documents[0].entryId,
          extensions: { mindcore: {} },
        },
      },
    });
    const bareItems = await readFamily(bare, "knowledge", null);
    expect(bareItems.length).toBe(1);
    expect(bareItems[0]?.evidence.length).toBe(0);
    expect(bareItems[0]?.date).toBeNull();
    expect(bareItems[0]?.path).toBeNull();
    expect(bareItems[0] === undefined ? null : evidenceCount("knowledge", bareItems[0])).toBeNull();
    expect(bareItems[0] === undefined ? null : await readPassages(bare, bareItems[0].evidence)).toEqual(
      [],
    );
    bare.close();

    // ---- A closed handle refuses the read: a failure to show, never an empty family.
    await expect(readFamily(bare, "knowledge", null)).rejects.toThrow();
    paged.close();
    empty.close();
    handle.close();
  } finally {
    await client.close();
  }
  try {
    // ---- A switch and a disclosure can overlap, without competing owners or crossed results.
    const useClient = createSession(ROOT);
    const [loaded, loadedPassages, another] = await Promise.all([
      loadFamily(station, "cognition", null, { useClient }),
      loadPassages(station, novemberEvidence, { useClient }),
      loadFamily(emptyMind, "memory", null, { useClient }),
    ]);
    expect(loaded.items.length).toBe(1);
    expect(loaded.items[0]?.text).toBe(J2);
    expect(another.items).toEqual([]);
    expect(loadedPassages.map((passage) => passage.text)).toEqual([F2A, F2B]);

    // ---- An authority that cannot be opened fails the load instead of answering empty.
    let unavailable = false;
    try {
      await loadFamily(station, "memory", null, { useClient: createSession("nsh.json/authority") });
    } catch {
      unavailable = true;
    }
    expect(unavailable).toBe(true);

    // ---- The mounted column: the latest scope, its passages, keyboard disclosure and history.
    const fixture = {
      authorityRoot: ROOT,
      [FIXTURE_KEY]: JSON.stringify({
        current: { mindId: station, name: STATION, latestRunId: "run-november", runs: 2 },
        next: { mindId: emptyMind, name: "北坡观测点", latestRunId: null, runs: 0 },
        shared: true,
      }),
    };
    const app = await open("./reading.fixture.tsx", {
      platform: "macos", width: 760, height: 800, storage: fixture,
    });
    apps.push(app);
    await app.waitFor("id:family-memory");
    await app.waitFor(`text:${M2}`);
    let texts = app.texts();
    expect(texts).toContain("记忆");
    expect(texts).toContain("知识");
    expect(texts).toContain("认知");
    expect(texts).toContain("新增");
    expect(texts).toContain("等 2 处");
    expect(texts).toContain("11 月 21 日");
    expect(texts).toContain("november.md");
    expect(texts).not.toContain(M1);

    // ---- A pointer press opens the passages; the focused row's Return closes and reopens them.
    await app.press("id:item-0");
    await app.waitFor("id:passages-0");
    await app.waitFor(`text:${F2A}`);
    await app.waitFor(`text:${F2B}`);
    texts = app.texts();
    expect(texts).toContain(F2A);
    expect(texts).toContain(F2B);
    expect(app.accessibility("id:item-0")?.expanded).toBe(true);
    await app.keyboard.press("enter");
    await app.waitFor("id:passages-0", { state: "gone" });
    expect(app.accessibility("id:item-0")?.expanded).toBe(false);
    await app.keyboard.press("enter");
    await app.waitFor("id:passages-0");

    // ---- 全部 adds the earlier run's item and its tag stays on the new one only.
    await app.press("id:scope-all");
    await app.waitFor(`text:${M1}`);
    expect(app.count("text:新增")).toBe(1);

    // ---- 认知 shows the current judgment once, with 此前的判断 and its evidence.
    await app.press("id:fixture-cognition");
    await app.waitFor(`text:${J2}`);
    texts = app.texts();
    expect(texts).toContain("更新");
    expect(texts).toContain("依据 2 处");
    expect(app.count(`text:${J1}`)).toBe(0);
    await app.press("id:item-0");
    await app.waitFor("id:passages-0");
    await app.waitFor(`text:${F2A}`);
    expect(app.texts()).toContain("此前的判断 · 10 月 22 日");
    await app.press("id:prior-0");
    await app.waitFor("id:prior-passages-0");
    await app.waitFor(`text:${F1A}`);
    texts = app.texts();
    expect(texts).toContain(J1);
    expect(texts).toContain(F1A);
    expect(texts).toContain(F1B);
    expect(texts).toContain("october.md");

    await app.press("id:fixture-refresh");
    expect(app.texts()).toContain(F1A);
    expect(app.texts()).toContain(F2A);

    // ---- 知识 lists its own item, and this run's scope is validly empty.
    await app.press("id:family-knowledge");
    await app.waitFor(`text:${K1}`);
    expect(app.texts()).toContain("october.md");
    await app.press("id:scope-current");
    await app.waitFor("id:family-empty");
    expect(app.texts()).toContain("已分析的文档里没有属于白湖科考站视角的知识。");

    // ---- Another Mind replaces the column: none of the first Mind's items stays on screen.
    await app.press("id:fixture-next");
    await app.waitFor(`text:${BLANK}`);
    texts = app.texts();
    expect(texts).not.toContain(M1);
    expect(texts).not.toContain(M2);
    expect(texts).not.toContain(K1);
    expect(texts).not.toContain(F2A);
    await app.press("id:fixture-close");
    await app.waitFor("id:fixture-close", { state: "gone" });
    apps.pop()?.dispose();

    // ---- A record without stored evidence: toolbar toggles remain, and knowledge rows stay
    // expandable solely for correction actions while rendering zero passage cards.
    const bareApp = await open("./reading.fixture.tsx", {
      platform: "macos",
      storage: {
        authorityRoot: ROOT,
        [FIXTURE_KEY]: JSON.stringify({
          current: { mindId: bareMind, name: "无出处观测点", latestRunId: null, runs: 0 },
        }),
      },
    });
    apps.push(bareApp);
    // The document was imported but no analysis has started. Wait for the authorized list.
    await bareApp.waitFor("id:family-list");
    expect(bareApp.count("id:family-empty")).toBe(0);
    expect(bareApp.texts()).not.toContain(BLANK);
    await bareApp.press("id:family-knowledge");
    await bareApp.waitFor("text:没有存下出处的一句话。");
    expect(bareApp.count("id:toggle-candidate-queue")).toBe(1);
    expect(bareApp.count("id:toggle-context-preview")).toBe(1);
    expect(bareApp.count("id:chevron-0")).toBe(1);
    expect(bareApp.count("id:passages-0")).toBe(0);
    expect(bareApp.count("id:item-passages-0")).toBe(0);
    expect(bareApp.accessibility("id:item-0")?.role ?? null).toBe("button");
    expect(bareApp.count("role:button")).toBe(4);
    await bareApp.press("id:item-0");
    await bareApp.waitFor("id:item-actions-0");
    expect(bareApp.count("id:item-passages-0")).toBe(0);
    expect(bareApp.count("id:item-supersede-0")).toBe(1);
    expect(bareApp.count("id:item-revoke-0")).toBe(1);
    apps.pop()?.dispose();

    const pendingApp = await open("./reading.fixture.tsx", {
      platform: "macos",
      storage: {
        authorityRoot: ROOT,
        [FIXTURE_KEY]: JSON.stringify({
          current: { mindId: waitingMind, name: "山谷观测点", latestRunId: "waiting", runs: 1 },
          next: { mindId: quietMind, name: "东岸观测点", latestRunId: "quiet", runs: 1 },
        }),
      },
    });
    apps.push(pendingApp);
    await pendingApp.waitFor("id:family-list");
    expect(pendingApp.count("id:item-0")).toBe(0);
    expect(pendingApp.count("id:family-empty")).toBe(0);
    expect(pendingApp.texts()).not.toContain(BLANK);
    await pendingApp.press("id:fixture-next");
    await pendingApp.waitFor("text:已分析的文档里没有属于东岸观测点视角的记忆。");
    expect(pendingApp.count("id:item-0")).toBe(0);
    apps.pop()?.dispose();

    const unavailableApp = await open("./reading.fixture.tsx", {
      platform: "macos",
      storage: {
        authorityRoot: "nsh.json/authority",
        [FIXTURE_KEY]: JSON.stringify({
          current: { mindId: station, name: STATION, latestRunId: "run-november", runs: 2 },
        }),
      },
    });
    apps.push(unavailableApp);
    await unavailableApp.waitFor("id:reading-failed");
    expect(unavailableApp.count("id:family-empty")).toBe(0);
    expect(unavailableApp.texts()).not.toContain(M2);
  } finally {
    for (const app of apps) {
      app.dispose();
    }
  }
}, 600_000);

test("an undecided follow-up run never renders an empty family as a completed negative result (I-000445)", async () => {
  const root = `.nsh/mind-viewer-test-${Date.now()}-${crypto.randomUUID()}`;
  const client = await MindcoreClient.open({
    authorityRoot: root,
    journalDir: `${root}/tenants/${TENANT}`,
    tenant: TENANT,
    principalId: PRINCIPAL,
  });
  let mindId = "";
  try {
    mindId = await makeMind(client, STATION);
    const handle = await client.openMind(mindId);
    const firstImport = await handle.importDocuments({
      batchId: "first-only-memory", documents: [{ bytes: OCTOBER, path: "october.md" }],
    });
    await run(handle, "first-completed", firstImport, {
      anchor: F1A, dateQuote: "10 月 22 日",
      claims: [{ family: "memory", kind: "decision", text: M1, asOf: "10 月 22 日", facts: [F1A] }],
      judgment: null,
    });
    const secondImport = await handle.importDocuments({
      batchId: "second-pending-batch", documents: [{ bytes: NOVEMBER, path: "november.md" }],
    });
    const pending = await handle.startIngest({ runId: "second-pending", import: secondImport });
    expect(pending.kind).toBe("needs");
    handle.close();
  } finally {
    await client.close();
  }

  for (const latestRunId of [null, "second-pending"]) {
    const app = await open("./reading.fixture.tsx", {
      platform: "macos",
      width: 760,
      height: 800,
      storage: {
        authorityRoot: root,
        [FIXTURE_KEY]: JSON.stringify({
          current: { mindId, name: STATION, latestRunId, runs: 2 },
        }),
      },
    });
    try {
      await app.waitFor(`text:${M1}`);
      expect(app.count("id:family-empty")).toBe(0);
      expect(app.texts()).not.toContain(BLANK);
      await app.press("id:family-knowledge");
      await app.waitUntil(() => app.shows("id:family-list") && app.count("id:item-0") === 0);
      expect(app.count("id:family-empty")).toBe(0);
      expect(app.texts()).not.toContain(`已分析的文档里没有属于${STATION}视角的知识。`);
      expect(app.texts()).not.toContain(BLANK);
    } finally {
      app.dispose();
    }
  }
}, 120_000);
