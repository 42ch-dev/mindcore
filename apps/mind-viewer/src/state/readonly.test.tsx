// Tests for AC-5: `mode: "auto"` opening, quiet read-only status & retry-promote UX, full
// browsing availability while read-only, and honest write gating (`READ_ONLY_SECONDARY` /
// `STORE_WRITER_LOCKED`). All fixtures are synthetic and stored under isolated `.nsh/` test roots.
import { expect, open, test } from "nsh/test";
import type { App } from "nsh/test";
import { MindcoreClient } from "mindcore";
import type {
  DocumentImportResult,
  MindHandle,
  RoleReply,
  RoleRequest,
} from "mindcore";
import { createViewer } from "../MindWindow";
import {
  READ_ONLY_PROMOTE_LABEL,
  READ_ONLY_STATUS,
  READ_ONLY_STILL_LOCKED,
  READ_ONLY_WRITE_REFUSED,
  SHARED_SQLITE_STATUS,
  SHARED_SQLITE_STILL_LOCKED,
  SHARED_SQLITE_WRITE_REFUSED,
  isReadOnlySecondary,
  isStoreWriterLocked,
  normalizeAccessMode,
  openClient,
} from "./minds";
import type { UseClient } from "./minds";
import { loadFamily, readPassages } from "./reading";

const TENANT = "local";
const PRINCIPAL = "local_viewer";
const STATION = "白湖科考站";
const SECOND_STATION = "北坡观测站";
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
const JUDGMENT_TEXT = "夜间由两人轮守。";

function testRoot(): string {
  return `.nsh/mind-viewer-test-${Date.now()}-${crypto.randomUUID()}`;
}

function writerLockedError(): Error & { code: string; details: Record<string, string> } {
  const err = new Error("writer lock is held by another process") as Error & {
    code: string;
    details: Record<string, string>;
  };
  err.code = "INTERNAL_ERROR";
  err.details = { reason: "STORE_WRITER_LOCKED", retry_class: "retryable" };
  return err;
}

function readOnlySecondaryError(): Error & { code: string; details: Record<string, string> } {
  const err = new Error("store is opened as a read-only secondary") as Error & {
    code: string;
    details: Record<string, string>;
  };
  err.code = "INTERNAL_ERROR";
  err.details = { reason: "READ_ONLY_SECONDARY", retry_class: "retryable" };
  return err;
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
            statement: JUDGMENT_TEXT,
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

async function seedStation(root: string): Promise<{ mindId: string }> {
  const client = await openClient(root);
  try {
    expect(client.accessMode()).toBe("read_write");
    const mind = await client.createMind({ displayName: STATION });
    await client.saveProfile(mind.id, {
      name: STATION,
      tags: ["科考站"],
      description: "合成测试站点。",
      aliases: ["白湖站"],
    });
    const handle: MindHandle = await client.openMind(mind.id);
    try {
      const imported: DocumentImportResult = await handle.importDocuments({
        batchId: "synthetic-october",
        documents: [{ bytes: DOC_TEXT, path: "synthetic-october.md" }],
      });
      let step = await handle.startIngest({ runId: "synthetic-run-1", import: imported });
      while (step.kind === "needs") {
        const request = step.request;
        if (!request) throw new Error("a needs step carries no request");
        step = await handle.ingestAnswer({
          runId: "synthetic-run-1",
          callId: request.callId,
          reply: replyFor(request),
        });
      }
      if (step.status?.state !== "completed") {
        throw new Error(`Seed run did not complete: ${JSON.stringify(step.status)}`);
      }
    } finally {
      handle.close();
    }
    return { mindId: mind.id };
  } finally {
    await client.close();
  }
}

test("openClient uses mode auto, parses writer-lock & read-only refusals, and gates writes honestly", async () => {
  const root = testRoot();
  const { mindId } = await seedStation(root);

  // Refusal helpers recognize exact module wire shapes and ignore unrelated errors.
  expect(isStoreWriterLocked(writerLockedError())).toBe(true);
  expect(isStoreWriterLocked(readOnlySecondaryError())).toBe(false);
  expect(isStoreWriterLocked(new Error("plain"))).toBe(false);
  expect(isReadOnlySecondary(readOnlySecondaryError())).toBe(true);
  expect(isReadOnlySecondary(writerLockedError())).toBe(false);
  expect(isReadOnlySecondary(new Error("plain"))).toBe(false);

  // A real read-only secondary client can read everything, and refuses mutations honestly.
  const roClient = await MindcoreClient.open({
    authorityRoot: root,
    tenant: TENANT,
    principalId: PRINCIPAL,
    journalDir: `${root}/tenants/${TENANT}`,
    mode: "read_only",
  });
  try {
    expect(roClient.accessMode()).toBe("read_only");
    const memory = await loadFamily(mindId, "memory", null, { client: roClient });
    expect(memory.items.map((item) => item.text)).toEqual([MEMORY_TEXT]);
    const handle = await roClient.openMind(mindId);
    try {
      const passages = await readPassages(handle, memory.items[0].evidence);
      expect(passages.map((p) => p.text)).toEqual([DOC_FACT]);
    } finally {
      handle.close();
    }

    // Direct mutation refuses with real READ_ONLY_SECONDARY.
    let mutationError: unknown = null;
    try {
      await roClient.createMind({ displayName: "ShouldFail" });
    } catch (error) {
      mutationError = error;
    }
    expect(isReadOnlySecondary(mutationError)).toBe(true);
    expect(isStoreWriterLocked(mutationError)).toBe(false);
  } finally {
    await roClient.close();
  }

  // Test createViewer lifecycle with a held-open read-only client, still-locked retry, and
  // in-place promotion via the real client.tryPromoteWriter() once unlocked.
  let locked = true;
  const held = await MindcoreClient.open({
    authorityRoot: root,
    tenant: TENANT,
    principalId: PRINCIPAL,
    journalDir: `${root}/tenants/${TENANT}`,
    mode: "read_only",
  });
  try {
    const useHeld: UseClient = async (work) => {
      const view = locked
        ? new Proxy(held, {
          get(target, prop, receiver) {
            if (prop === "tryPromoteWriter") {
              return async () => {
                throw writerLockedError();
              };
            }
            const value = Reflect.get(target, prop, receiver);
            return typeof value === "function" ? value.bind(target) : value;
          },
        })
        : held;
      return work(view);
    };
    const viewer = createViewer(useHeld);
    await viewer.load();
    expect(viewer.accessMode()).toBe("read_only");
    expect(viewer.view().minds.length).toBe(1);
    expect(viewer.view().minds[0].name).toBe(STATION);

    // Write entries stay honestly gated while read-only.
    viewer.newMind();
    expect(viewer.view().creating).toBe(false);

    // A write attempted while downgraded surfaces READ_ONLY_WRITE_REFUSED without faking success.
    let caught: unknown = null;
    try {
      await viewer.trackedUseClient((client) => client.createMind({ displayName: "Refused" }));
    } catch (error) {
      caught = error;
    }
    expect(isReadOnlySecondary(caught)).toBe(true);
    expect(viewer.accessMode()).toBe("read_only");
    expect(viewer.promoteFeedback()).toBe(READ_ONLY_WRITE_REFUSED);

    // Retrying promotion while locked stays read_only with honest inline feedback.
    expect(await viewer.tryPromoteWriter()).toBe(false);
    expect(viewer.accessMode()).toBe("read_only");
    expect(viewer.promoteFeedback()).toBe(READ_ONLY_STILL_LOCKED);

    // After the writer releases the lock, in-place promotion succeeds on the SAME client.
    locked = false;
    expect(await viewer.tryPromoteWriter()).toBe(true);
    expect(held.accessMode()).toBe("read_write");
    expect(viewer.accessMode()).toBe("read_write");
    expect(viewer.promoteFeedback()).toBe(null);

    // Creating a new Mind now succeeds cleanly.
    viewer.newMind();
    expect(viewer.view().creating).toBe(true);
    viewer.editDraft("name", SECOND_STATION);
    await viewer.submit();
    expect(viewer.view().minds.length).toBe(2);
    expect(viewer.view().minds.some((mind) => mind.name === SECOND_STATION)).toBe(true);
  } finally {
    await held.close();
  }
}, 60_000);

test("mounted MindWindow shows quiet read-only status, allows full browsing, gates writes, and promotes cleanly", async () => {
  const root = testRoot();
  await seedStation(root);
  const apps: App[] = [];
  try {
    const app = await open("./test-app.tsx", {
      platform: "macos",
      width: 860,
      height: 760,
      storage: { authorityRoot: root, scenario: "readonly-locked" },
    });
    apps.push(app);

    // Quiet read-only status banner & retry-promote button render on startup.
    await app.waitFor("id:readonly-banner", { timeout: 60_000 });
    expect(app.texts()).toContain(READ_ONLY_STATUS);
    expect(app.texts()).toContain(READ_ONLY_PROMOTE_LABEL);
    expect(app.shows("id:readonly-promote")).toBe(true);

    // All browsing remains fully functional in read-only mode.
    await app.waitFor(`text:${STATION}`);
    await app.waitFor("id:item-0");
    expect(app.texts()).toContain(MEMORY_TEXT);

    // Definition panel toggles cleanly.
    await app.press("id:definition-toggle");
    await app.waitFor("id:definition-panel");
    expect(app.texts()).toContain("合成测试站点。");

    // Passage inspection works; memory edit/revoke/add stay gated while read-only.
    expect(app.accessibility("id:item-add")?.disabled).toBe(true);
    await app.press("id:item-0");
    await app.waitFor("id:passages-0");
    expect(app.texts()).toContain(DOC_FACT);
    expect(app.accessibility("id:item-edit-0")?.disabled).toBe(true);
    expect(app.accessibility("id:item-revoke-0")?.disabled).toBe(true);

    // Family tabs switch cleanly (知识 & 认知).
    await app.press("id:family-knowledge");
    await app.waitFor(`text:${KNOWLEDGE_TEXT}`);
    await app.press("id:family-cognition");
    await app.waitFor(`text:${JUDGMENT_TEXT}`);

    // Write/import/create entries are honestly gated while read-only.
    expect(app.accessibility("id:new-mind")?.disabled).toBe(true);
    expect(app.accessibility("id:open-import")?.disabled).toBe(true);

    // Retry-promote while still locked keeps read-only mode and displays inline feedback.
    await app.press("id:readonly-promote");
    await app.waitFor("id:readonly-feedback");
    expect(app.texts()).toContain(READ_ONLY_STILL_LOCKED);
    expect(app.shows("id:readonly-banner")).toBe(true);
    expect(app.accessibility("id:new-mind")?.disabled).toBe(true);
    expect(app.accessibility("id:open-import")?.disabled).toBe(true);

    // Release the competing writer lock and retry promotion -> switches to read_write!
    await app.host.send("release-writer-lock", "");
    await app.press("id:readonly-promote");
    await app.waitFor("id:readonly-banner", { state: "gone" });
    expect(app.accessibility("id:new-mind")?.disabled).toBe(false);
    expect(app.accessibility("id:open-import")?.disabled).toBe(false);

    // Creating a new Mind now succeeds through the normal UI.
    await app.press("id:new-mind");
    await app.waitFor("id:create-submit");
    await app.type("label:名称", SECOND_STATION);
    await app.press("id:create-submit");
    await app.waitFor("id:rail-mind-1");
    await app.waitFor("id:definition-panel");
    expect(app.texts()).toContain(SECOND_STATION);
    expect(app.count("id:rail-mind-1")).toBe(1);
  } finally {
    for (const app of apps) app.dispose();
  }
}, 90_000);

test("mounted MindWindow on an empty read-only store gates create-submit until promotion succeeds", async () => {
  const root = testRoot();
  // Create the empty authority first so read_only open succeeds.
  const init = await openClient(root);
  await init.close();
  const apps: App[] = [];
  try {
    const app = await open("./test-app.tsx", {
      platform: "macos",
      width: 860,
      height: 760,
      storage: { authorityRoot: root, scenario: "readonly-locked" },
    });
    apps.push(app);

    await app.waitFor("id:readonly-banner", { timeout: 60_000 });
    await app.waitFor("id:create-submit");
    expect(app.accessibility("id:create-submit")?.disabled).toBe(true);
    expect(app.accessibility("id:new-mind")?.disabled).toBe(true);

    await app.host.send("release-writer-lock", "");
    await app.press("id:readonly-promote");
    await app.waitFor("id:readonly-banner", { state: "gone" });
    expect(app.accessibility("id:create-submit")?.disabled).toBe(false);

    await app.type("label:名称", STATION);
    await app.press("id:create-submit");
    await app.waitFor("id:definition-panel");
    expect(app.texts()).toContain(STATION);
  } finally {
    for (const app of apps) app.dispose();
  }
}, 90_000);

test("normalizeAccessMode and createViewer preserve shared_sqlite as a distinct secondary mode", async () => {
  expect(normalizeAccessMode("read_write")).toBe("read_write");
  expect(normalizeAccessMode("shared_sqlite")).toBe("shared_sqlite");
  expect(normalizeAccessMode("read_only")).toBe("read_only");

  const root = testRoot();
  await seedStation(root);

  let mode: "shared_sqlite" | "read_write" = "shared_sqlite";
  let promoteResult: "return_shared" | "throw_locked" | "promote" = "throw_locked";
  const held = await MindcoreClient.open({
    authorityRoot: root,
    tenant: TENANT,
    principalId: PRINCIPAL,
    journalDir: `${root}/tenants/${TENANT}`,
    mode: "read_only",
  });
  try {
    const useShared: UseClient = async (work) => {
      const view = mode === "shared_sqlite"
        ? new Proxy(held, {
          get(target, prop, receiver) {
            if (prop === "accessMode") {
              return () => "shared_sqlite";
            }
            if (prop === "tryPromoteWriter") {
              return async () => {
                if (promoteResult === "return_shared") return "shared_sqlite";
                if (promoteResult === "throw_locked") throw writerLockedError();
                mode = "read_write";
                return target.tryPromoteWriter();
              };
            }
            const value = Reflect.get(target, prop, receiver);
            return typeof value === "function" ? value.bind(target) : value;
          },
        })
        : held;
      return work(view);
    };

    const viewer = createViewer(useShared);
    await viewer.load();
    expect(viewer.accessMode()).toBe("shared_sqlite");
    expect(viewer.secondaryStatus()).toBe(SHARED_SQLITE_STATUS);
    expect(viewer.secondaryStatus()).not.toBe(READ_ONLY_STATUS);
    expect(viewer.view().minds.length).toBe(1);
    expect(viewer.view().minds[0].name).toBe(STATION);

    // Exclusive writes remain honestly gated while in shared_sqlite mode.
    viewer.newMind();
    expect(viewer.view().creating).toBe(false);

    // A READ_ONLY_SECONDARY refusal preserves shared_sqlite (does not collapse to read_only).
    let caught: unknown = null;
    try {
      await viewer.trackedUseClient((client) => client.createMind({ displayName: "Refused" }));
    } catch (error) {
      caught = error;
    }
    expect(isReadOnlySecondary(caught)).toBe(true);
    expect(viewer.accessMode()).toBe("shared_sqlite");
    expect(viewer.promoteFeedback()).toBe(SHARED_SQLITE_WRITE_REFUSED);

    // Retrying promotion while locked (both throw and return) preserves shared_sqlite feedback.
    promoteResult = "throw_locked";
    expect(await viewer.tryPromoteWriter()).toBe(false);
    expect(viewer.accessMode()).toBe("shared_sqlite");
    expect(viewer.promoteFeedback()).toBe(SHARED_SQLITE_STILL_LOCKED);

    promoteResult = "return_shared";
    expect(await viewer.tryPromoteWriter()).toBe(false);
    expect(viewer.accessMode()).toBe("shared_sqlite");
    expect(viewer.promoteFeedback()).toBe(SHARED_SQLITE_STILL_LOCKED);

    // Once unlocked, retry-promote upgrades cleanly to read_write and clears feedback.
    promoteResult = "promote";
    expect(await viewer.tryPromoteWriter()).toBe(true);
    expect(held.accessMode()).toBe("read_write");
    expect(viewer.accessMode()).toBe("read_write");
    expect(viewer.promoteFeedback()).toBe(null);

    viewer.newMind();
    expect(viewer.view().creating).toBe(true);
  } finally {
    await held.close();
  }
}, 60_000);

test("I-000496: trackedUseClient re-reads accessMode after a mid-call downgrade to shared_sqlite", async () => {
  const root = testRoot();
  await seedStation(root);
  const held = await MindcoreClient.open({
    authorityRoot: root,
    tenant: TENANT,
    principalId: PRINCIPAL,
    journalDir: `${root}/tenants/${TENANT}`,
    mode: "read_only",
  });
  try {
    let liveMode: "read_write" | "read_only" | "shared_sqlite" = "read_write";
    const useTransition: UseClient = async (work) => {
      const view = new Proxy(held, {
        get(target, prop, receiver) {
          if (prop === "accessMode") {
            return () => liveMode;
          }
          const value = Reflect.get(target, prop, receiver);
          return typeof value === "function" ? value.bind(target) : value;
        },
      });
      return work(view);
    };

    const viewer = createViewer(useTransition);
    await viewer.load();
    expect(viewer.accessMode()).toBe("read_write");

    // Client starts the call as read_write, transitions mid-call to shared_sqlite, then refuses.
    let caught: unknown = null;
    try {
      await viewer.trackedUseClient(async () => {
        liveMode = "shared_sqlite";
        throw readOnlySecondaryError();
      });
    } catch (error) {
      caught = error;
    }
    expect(isReadOnlySecondary(caught)).toBe(true);
    expect(viewer.accessMode()).toBe("shared_sqlite");
    expect(viewer.secondaryStatus()).toBe(SHARED_SQLITE_STATUS);
    expect(viewer.promoteFeedback()).toBe(SHARED_SQLITE_WRITE_REFUSED);

    // Also verify read_only -> shared_sqlite mid-call transition picks shared_sqlite copy.
    liveMode = "read_only";
    viewer.syncAccessMode("read_only");
    caught = null;
    try {
      await viewer.trackedUseClient(async () => {
        liveMode = "shared_sqlite";
        throw readOnlySecondaryError();
      });
    } catch (error) {
      caught = error;
    }
    expect(isReadOnlySecondary(caught)).toBe(true);
    expect(viewer.accessMode()).toBe("shared_sqlite");
    expect(viewer.promoteFeedback()).toBe(SHARED_SQLITE_WRITE_REFUSED);

    // Also verify trackedUseClient.review handles mid-call read_write -> shared_sqlite (I-000496).
    const useTransitionWithReview: UseClient = (work) => useTransition(work);
    useTransitionWithReview.review = useTransition;
    const reviewViewer = createViewer(useTransitionWithReview);
    liveMode = "read_write";
    await reviewViewer.load();
    expect(reviewViewer.accessMode()).toBe("read_write");
    caught = null;
    try {
      await reviewViewer.trackedUseClient.review!(async () => {
        liveMode = "shared_sqlite";
        throw readOnlySecondaryError();
      });
    } catch (error) {
      caught = error;
    }
    expect(isReadOnlySecondary(caught)).toBe(true);
    expect(reviewViewer.accessMode()).toBe("shared_sqlite");
    expect(reviewViewer.secondaryStatus()).toBe(SHARED_SQLITE_STATUS);
    expect(reviewViewer.promoteFeedback()).toBe(SHARED_SQLITE_WRITE_REFUSED);
  } finally {
    await held.close();
  }
}, 60_000);
