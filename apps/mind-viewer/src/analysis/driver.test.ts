// The one host path against a real isolated authority and a synthetic host:
// the destination read, the consent, the import, the ordered selection and each
// terminal outcome the product names. No process, no model, no network: the
// role replies are scripted JSON the real schemas admit.
import { expect, test } from "nsh/test";
import { MindcoreClient } from "mindcore";
import type { DocumentImportRequest, IngestAnswerInput, IngestStatusView, MindHandle } from "mindcore";

import type { AgreedDocument } from "./consent";
import { driveRun, type RunMind } from "./driver";
import type { StructuredShotTarget } from "./tiers";
import {
  DestinationChanged,
  HubRefusal,
  type HostTurn,
  type ResolvedDestination,
  type RoleFrameRequest,
} from "../reasoning/hub";
import type { TurnHost } from "./turn";

const TENANT = "viewer_analysis";

const DESTINATION = {
  provider: "loopback",
  modelId: "synthetic-model",
  api: "openai-completions",
  baseUrl: "https://first.invalid/v1",
};

/** The one target a scripted run sends to; a changed one is another destination. */
const ELSEWHERE = {
  ...DESTINATION,
  baseUrl: "https://user:private-password@second.invalid/v1?key=private-query",
};

const ACCESS_NONE = '{"access":"none","anchors":[],"date_quote":null}';
const NO_JUDGMENTS = '{"judgments":[]}';
const NO_DECISIONS = '{"decisions":[]}';

/** An authority root of this run's own: the owner token is per physical database. */
function freshRoot(): string {
  return `/tmp/mind-viewer-analysis-${Date.now()}-${Math.random().toString(36).slice(2)}`;
}

interface Opened {
  client: MindcoreClient;
  mind: MindHandle;
}

/** One isolated authority with a saved definition, or a Mind still without one. */
async function opened(options?: { profile: boolean }, authorityRoot = freshRoot(), existingId?: string): Promise<Opened> {
  const client = await MindcoreClient.open({
    authorityRoot,
    tenant: TENANT,
    principalId: "caller_viewer",
    journalDir: `${authorityRoot}/tenants/${TENANT}`,
    adoptionRoute: null,
  });
  try {
    const mindId = existingId ?? (await client.createMind({ displayName: "白湖科考站" })).id;
    if (!existingId && (options?.profile ?? true)) {
      await client.saveProfile(mindId, {
        name: "白湖科考站",
        tags: ["观测"],
        description: null,
        aliases: [],
      });
    }
    return { client, mind: await client.openMind(mindId) };
  } catch (error) {
    await client.close();
    throw error;
  }
}

/** The agreed set as the preview answers it: the library's own digests and dispositions. */
async function agreed(
  mind: MindHandle,
  sources: readonly { path: string; text: string }[],
): Promise<AgreedDocument[]> {
  const identities = await mind.sourceIdentities({
    documents: sources.map((source) => ({ bytes: source.text, path: source.path })),
  });
  return sources.map((source, index) => ({
    path: source.path,
    text: source.text,
    digest: identities[index].digest,
    present: identities[index].present,
    analyzed: identities[index].analyzed,
    eligible: !identities[index].analyzed,
  }));
}

/** Which role's closed reply one request wants, read from the schema it carries. */
function shapeOf(request: RoleFrameRequest): string {
  const schema: unknown = request.outputSchema;
  if (schema !== null && typeof schema === "object" && "properties" in schema) {
    const properties: unknown = schema.properties;
    if (properties !== null && typeof properties === "object") {
      for (const shape of ["access", "claims", "judgments", "decisions"]) {
        if (shape in properties) {
          return shape;
        }
      }
    }
  }
  return "";
}

/** The reply every role's schema admits for the scripted shape of these tests. */
function scriptedReply(request: RoleFrameRequest): string {
  switch (shapeOf(request)) {
    case "access":
      return ACCESS_NONE;
    case "claims":
      return '{"claims":[]}';
    case "judgments":
      return NO_JUDGMENTS;
    default:
      return NO_DECISIONS;
  }
}

interface HostScript {
  /** The destination `prepare` reports for its n-th check, or the reason it cannot. */
  prepared?: (attempt: number) => ResolvedDestination | Error;
  /** Set only for a Tier 2 host: its honest target. */
  structured?: StructuredShotTarget;
  /** The completed reply text, the error the turn throws, or a turn that never answers. */
  answer: (request: RoleFrameRequest) => string | Error | "hang";
}

interface ScriptedHost extends TurnHost {
  readonly frames: RoleFrameRequest[];
  readonly prepares: number;
  readonly closed: boolean;
  readonly structured?: StructuredShotTarget;
}

/** A host that never spawns anything: it answers exactly the script it was given. */
function scriptedHost(script: HostScript): ScriptedHost {
  const frames: RoleFrameRequest[] = [];
  let prepares = 0;
  let closed = false;
  return {
    frames,
    ...(script.structured === undefined ? {} : { structured: script.structured }),
    get prepares() {
      return prepares;
    },
    get closed() {
      return closed;
    },
    async prepare(): Promise<ResolvedDestination> {
      const value = script.prepared?.(prepares) ?? DESTINATION;
      prepares += 1;
      if (value instanceof Error) {
        throw value;
      }
      return { ...value };
    },
    async prompt(request: RoleFrameRequest): Promise<HostTurn> {
      const reply = script.answer(request);
      if (reply instanceof HubRefusal) throw reply;
      frames.push(request);
      if (reply instanceof Error) {
        throw reply;
      }
      if (reply === "hang") {
        return new Promise<HostTurn>(() => {});
      }
      return {
        text: reply,
        delivery: "sent",
        stopReason: "end_turn",
        frames: [],
      };
    },
    close() {
      closed = true;
    },
  };
}

function spied(mind: MindHandle) {
  const imports: DocumentImportRequest[] = [];
  const answers: IngestAnswerInput[] = [];
  return {
    imports,
    answers,
    mind: {
      sourceIdentities: (input) => mind.sourceIdentities(input),
      importDocuments: (input) => {
        imports.push(input);
        return mind.importDocuments(input);
      },
      startIngest: (input) => mind.startIngest(input),
      ingestStep: (runId) => mind.ingestStep(runId),
      ingestAnswer: (input) => {
        answers.push(input);
        return mind.ingestAnswer(input);
      },
      ingestStatus: (runId) => mind.ingestStatus(runId),
      listIngestRuns: () => mind.listIngestRuns(),
      readSource: (entryId, version) => mind.readSource(entryId, version),
      profile: () => mind.profile(),
    } satisfies RunMind,
  };
}

function pathsOf(status: IngestStatusView): (string | null)[] {
  return status.documents.map((document) => document.path ?? null);
}

test("no destination: nothing is imported, nothing is sent and no consent is asked", async () => {
  const { client, mind } = await opened();
  try {
    const documents = await agreed(mind, [{ path: "10-21 观测.md", text: "# 观测\n" }]);
    const host = scriptedHost({
      prepared: () => new HubRefusal("PRELUDE_MODEL_UNREADABLE", "the session model is missing"),
      answer: scriptedReply,
    });
    const outcome = await driveRun({
      mind,
      host,
      runId: "run_unknown_destination",
      plan: { kind: "fresh", documents, sourceNote: null },
      approve: () => {
        throw new Error("consent must not be asked without a destination");
      },
    });
    expect(outcome).toEqual({ kind: "unknown_destination", delivery: "blocked" });
    expect(host.frames.length).toBe(0);
    expect(host.closed).toBe(true);
    expect((await mind.listIngestRuns()).length).toBe(0);
    const present = await mind.sourceIdentities({
      documents: [{ bytes: "# 观测\n", path: "10-21 观测.md" }],
    });
    expect(present[0].present).toBe(false);
  } finally {
    mind.close();
    await client.close();
  }
}, 120_000);

function expectPriorDisclosure(sentence: string) {
  for (const part of ["相关", "过往事实", "判断", "证据"]) {
    expect(sentence.includes(part)).toBe(true);
  }
  expect(sentence.split("。").length).toBe(2);
}

test("关闭: the consent names the destination, and nothing is imported or sent", async () => {
  const { client, mind } = await opened();
  try {
    const documents = await agreed(mind, [{ path: "10-21 观测.md", text: "# 观测\n" }]);
    const { mind: spy, imports } = spied(mind);
    const asked: { sentence: string; documents: number }[] = [];
    const host = scriptedHost({ prepared: () => DESTINATION, answer: scriptedReply });
    const outcome = await driveRun({
      mind: spy,
      host,
      runId: "run_declined",
      plan: { kind: "fresh", documents, sourceNote: "十月记录" },
      approve: (request) => {
        asked.push({ sentence: request.sentence, documents: request.documents });
        return false;
      },
    });
    expect(outcome).toEqual({ kind: "declined" });
    expect(asked.length).toBe(1);
    expect(asked[0].documents).toBe(1);
    expectPriorDisclosure(asked[0].sentence);
    for (const material of ["白湖科考站", "本批备注", "first.invalid", "loopback", "synthetic-model", "openai-completions", "8 步密封"]) {
      expect(asked[0].sentence.includes(material)).toBe(true);
    }
    expect(asked[0].sentence.includes("零工具权限模式")).toBe(false);
    expect(imports.length).toBe(0);
    expect(host.frames.length).toBe(0);
    expect(host.closed).toBe(true);
    expect((await mind.listIngestRuns()).length).toBe(0);
    const present = await mind.sourceIdentities({
      documents: [{ bytes: "# 观测\n", path: "10-21 观测.md" }],
    });
    expect(present[0].present).toBe(false);
  } finally {
    mind.close();
    await client.close();
  }
}, 120_000);

test("a new destination receives prior facts, judgments and evidence only after batch approval", async () => {
  const { client, mind } = await opened();
  try {
    const fact = "北岸冰厚十二厘米。";
    const memory = "白湖北岸已有厚冰。";
    const statement = "北岸不宜通航。";
    const date = "10 月 21 日";
    const october = await agreed(mind, [{ path: "十月.md", text: `${date} 白湖科考站：${fact}` }]);
    const first = scriptedHost({
      prepared: () => DESTINATION,
      answer: (request) => {
        switch (shapeOf(request)) {
          case "access":
            return JSON.stringify({ access: "own_record", anchors: ["白湖科考站"], date_quote: date });
          case "claims":
            return JSON.stringify({
              claims: [{ family: "memory", kind: "observation", text: memory, as_of: date, facts: [fact], prior: [] }],
            });
          case "judgments":
            return JSON.stringify({
              judgments: [{
                target: "北岸航行", statement, as_of: date, supersedes: null,
                evidence: [JSON.parse(request.payload).batch_items[0].id],
              }],
            });
          default: {
            const schema = request.outputSchema as {
              properties?: {
                decisions?: { items?: { properties?: Record<string, unknown> } };
              };
            };
            const members = schema.properties?.decisions?.items?.properties ?? {};
            const decision = {
              index: 0,
              action: "accept",
              reason: "supported",
              ...(Object.hasOwn(members, "kind") ? { kind: null } : {}),
              content: null,
            };
            return JSON.stringify({ decisions: [decision] });
          }
        }
      },
    });
    const settled = await driveRun({
      mind, host: first, runId: "run_october",
      plan: { kind: "fresh", documents: october, sourceNote: null },
      approve: ({ sentence }) => {
        expectPriorDisclosure(sentence);
        expect(first.frames.length).toBe(0);
        return true;
      },
    });
    expect(settled.kind).toBe("finished");

    const november = await agreed(mind, [{ path: "十一月.md", text: "白湖科考站：今日降雪。" }]);
    const spy = spied(mind);
    const payloads: string[] = [];
    spy.mind.ingestAnswer = async (input) => {
      const step = await mind.ingestAnswer(input);
      if (step.request) payloads.push(step.request.payload);
      return step;
    };
    for (const accepted of [false, true]) {
      const host = scriptedHost({
        prepared: () => ELSEWHERE,
        answer: (request) => shapeOf(request) === "access"
          ? '{"access":"own_record","anchors":["白湖科考站"],"date_quote":null}'
          : scriptedReply(request),
      });
      let approvals = 0;
      const result = await driveRun({
        mind: spy.mind, host, runId: "run_november",
        plan: { kind: "fresh", documents: november, sourceNote: "十一月记录" },
        approve: ({ sentence }) => {
          approvals++;
          expectPriorDisclosure(sentence);
          expect(sentence.includes("本批备注")).toBe(true);
          expect(sentence.includes("second.invalid")).toBe(true);
          expect(sentence.includes("private-")).toBe(false);
          expect(host.frames.length).toBe(0);
          expect(spy.imports.length).toBe(0);
          return accepted;
        },
      });
      expect(approvals).toBe(1);
      if (!accepted) {
        expect(result.kind).toBe("declined");
        expect(host.frames.length).toBe(0);
        expect(spy.imports.length).toBe(0);
        expect((await mind.listIngestRuns()).length).toBe(1);
        continue;
      }

      expect(result.kind).toBe("finished");
      // The access call comes from startIngest; each later payload comes from ingestAnswer.
      expect(host.frames.slice(1).map((frame) => frame.payload)).toEqual(payloads);
      const claims = host.frames.find((frame) => shapeOf(frame) === "claims");
      const synthesis = host.frames.find((frame) => shapeOf(frame) === "judgments");
      const item = JSON.parse(claims!.payload).cited_items[0];
      const judgment = JSON.parse(synthesis!.payload).current_judgments[0];
      expect(item.text).toBe(memory);
      expect(item.facts).toEqual([fact]);
      expect(judgment.statement).toBe(statement);
      expect(judgment.facts).toEqual([fact]);
      expect(judgment.evidence).toEqual([item.id]);
    }
  } finally {
    mind.close();
    await client.close();
  }
}, 180_000);

test("approval cannot be reused for a changed note, path, content, order or selection", async () => {
  const { client, mind } = await opened();
  try {
    const original = await agreed(mind, [
      { path: "a.md", text: "甲" },
      { path: "b.md", text: "乙" },
    ]);
    const [replacement] = await agreed(mind, [{ path: "a.md", text: "丙" }]);
    const spy = spied(mind);
    for (const change of ["note", "path", "text", "digest", "order", "selection"]) {
      const documents = original.map((document) => ({ ...document }));
      const plan = { kind: "fresh" as const, documents, sourceNote: "十月记录" };
      const host = scriptedHost({ prepared: () => DESTINATION, answer: scriptedReply });
      const result = await driveRun({
        mind: spy.mind,
        host,
        runId: `run_mutation_${change}`,
        plan,
        approve: () => {
          switch (change) {
            case "note": plan.sourceNote = "十一月记录"; break;
            case "path": documents[0].path = "c.md"; break;
            case "text": documents[0].text = replacement.text; break;
            case "digest": Object.assign(documents[0], replacement); break;
            case "order": documents.reverse(); break;
            case "selection": documents.pop(); break;
          }
          return true;
        },
      });
      expect(result.kind).toBe("needs_consent");
      expect(host.frames.length).toBe(0);
      expect(host.closed).toBe(true);
    }
    expect(spy.imports.length).toBe(0);
    expect(spy.answers.length).toBe(0);
    expect((await mind.listIngestRuns()).length).toBe(0);
  } finally {
    mind.close();
    await client.close();
  }
}, 120_000);

test("已分析过: a batch nothing is left to analyze imports nothing and starts no run", async () => {
  const { client, mind } = await opened();
  try {
    const documents = (await agreed(mind, [{ path: "10-21 观测.md", text: "# 观测\n" }])).map(
      (document) => ({ ...document, analyzed: true, present: true, eligible: false }),
    );
    const { mind: spy, imports } = spied(mind);
    const host = scriptedHost({ prepared: () => DESTINATION, answer: scriptedReply });
    const outcome = await driveRun({
      mind: spy,
      host,
      runId: "run_already_analyzed",
      plan: { kind: "fresh", documents, sourceNote: null },
      approve: () => {
        throw new Error("a batch with nothing to analyze asks no consent");
      },
    });
    expect(outcome).toEqual({ kind: "already_analyzed" });
    expect(imports.length).toBe(0);
    expect(host.frames.length).toBe(0);
    expect(host.closed).toBe(true);
    expect((await mind.listIngestRuns()).length).toBe(0);
  } finally {
    mind.close();
    await client.close();
  }
}, 120_000);

test("创建未完成: a Mind without a saved definition imports nothing", async () => {
  const { client, mind } = await opened({ profile: false });
  try {
    const { mind: spy, imports } = spied(mind);
    const host = scriptedHost({ prepared: () => DESTINATION, answer: scriptedReply });
    const outcome = await driveRun({
      mind: spy,
      host,
      runId: "run_without_profile",
      plan: {
        kind: "fresh",
        documents: [
          {
            path: "10-21 观测.md",
            text: "# 观测\n",
            digest: "00",
            present: false,
            analyzed: false,
            eligible: true,
          },
        ],
        sourceNote: null,
      },
      approve: () => {
        throw new Error("an unfinished setup asks no consent");
      },
    });
    expect(outcome).toEqual({ kind: "no_profile" });
    expect(imports.length).toBe(0);
    expect(host.frames.length).toBe(0);
    expect(host.closed).toBe(true);
  } finally {
    mind.close();
    await client.close();
  }
}, 120_000);

test("a fresh batch imports once, answers one call at a time and finishes in the library's own state", async () => {
  const { client, mind } = await opened();
  try {
    const sources = [
      { path: "10-21 观测.md", text: "# 观测\n今天结冰。\n" },
      { path: "10-22 公告.md", text: "# 公告\n明日停航。\n" },
    ];
    const documents = await agreed(mind, sources);
    const { mind: spy, imports } = spied(mind);
    const host = scriptedHost({ prepared: () => DESTINATION, answer: scriptedReply });
    const outcome = await driveRun({
      mind: spy,
      host,
      runId: "run_fresh",
      plan: { kind: "fresh", documents, sourceNote: null },
      approve: () => true,
    });

    expect(outcome.kind).toBe("finished");
    if (outcome.kind === "finished") {
      expect(outcome.status.runId).toBe("run_fresh");
      expect(outcome.status.state).toBe("completed");
      expect(outcome.status.totalDocuments).toBe(2);
      expect(pathsOf(outcome.status)).toEqual(["10-21 观测.md", "10-22 公告.md"]);
      expect(outcome.status.documents.map((document) => document.state)).toEqual([
        "nothing_to_infer",
        "nothing_to_infer",
      ]);
    }
    // One batch, both documents, in the reviewed order.
    expect(imports.length).toBe(1);
    expect(imports[0].documents.map((document) => document.path)).toEqual([
      "10-21 观测.md",
      "10-22 公告.md",
    ]);
    // One role call at a time: two access calls, then the empty synthesis and its review.
    expect(host.frames.map(shapeOf)).toEqual(["access", "access", "judgments", "decisions"]);
    expect(host.closed).toBe(true);

    const runs = await mind.listIngestRuns();
    expect(runs.length).toBe(1);
    expect(runs[0].state).toBe("completed");

    // Replaying the finished run asks nothing again and writes nothing new.
    const replay = scriptedHost({ prepared: () => new Error("offline"), answer: scriptedReply });
    const again = await driveRun({
      mind: spy,
      host: replay,
      runId: "run_fresh",
      plan: { kind: "resume" },
      approve: () => { throw new Error("a completed run needs no approval"); },
    });
    expect(again).toEqual(outcome);
    expect(replay.prepares).toBe(0);
    expect(replay.closed).toBe(true);
    expect(replay.frames.length).toBe(0);
    expect(imports.length).toBe(1);
    expect((await mind.listIngestRuns()).length).toBe(1);
  } finally {
    mind.close();
    await client.close();
  }
}, 180_000);

test("a mixed batch imports only what the Mind lacks and pins the whole order", async () => {
  const { client, mind } = await opened();
  try {
    const earlier = "# 观测\n今天结冰。\n";
    await mind.importDocuments({
      batchId: "earlier_batch",
      documents: [{ bytes: earlier, path: "10-21 观测.md" }],
    });
    const sources = [
      { path: "10-21 观测.md", text: earlier },
      { path: "10-22 公告.md", text: "# 公告\n明日停航。\n" },
    ];
    const documents = await agreed(mind, sources);
    expect(documents.map((document) => document.present)).toEqual([true, false]);

    const { mind: spy, imports } = spied(mind);
    const host = scriptedHost({ prepared: () => DESTINATION, answer: scriptedReply });
    const outcome = await driveRun({
      mind: spy,
      host,
      runId: "run_mixed",
      plan: { kind: "fresh", documents, sourceNote: null },
      approve: () => true,
    });

    expect(outcome.kind).toBe("finished");
    if (outcome.kind === "finished") {
      expect(outcome.status.totalDocuments).toBe(2);
      // The exact reviewed order survives, the document the Mind already held included.
      expect(pathsOf(outcome.status)).toEqual(["10-21 观测.md", "10-22 公告.md"]);
    }
    expect(imports.length).toBe(1);
    expect(imports[0].documents.map((document) => document.path)).toEqual(["10-22 公告.md"]);
  } finally {
    mind.close();
    await client.close();
  }
}, 180_000);

test("after reopening, a new destination needs consent for the original note and only unfinished calls resume", async () => {
  const root = freshRoot();
  const { client, mind } = await opened(undefined, root);
  const originalNote = "十一月科考记录";
  const mindId = mind.mindId;
  let failedCall = "";
  try {
    const sources = [
      { path: "10-21 观测.md", text: "# 甲\n今天结冰。\n" },
      { path: "10-22 公告.md", text: "# 乙\n明日停航。\n" },
    ];
    const documents = await agreed(mind, sources);
    const first = scriptedHost({
      prepared: () => DESTINATION,
      answer: (request) => {
        if (shapeOf(request) === "access" && request.payload.includes("甲")) {
          return ACCESS_NONE;
        }
        return new Error("Authorization: private-token");
      },
    });
    const spy = spied(mind);
    const interrupted = await driveRun({
      mind: spy.mind,
      host: first,
      runId: "run_interrupted",
      plan: { kind: "fresh", documents, sourceNote: originalNote },
      approve: () => true,
    });
    expect(interrupted.kind).toBe("interrupted");
    if (interrupted.kind === "interrupted") {
      // The settled document keeps its result; the one that failed is uncertain.
      expect(interrupted.status.documents.map((document) => document.state)).toEqual([
        "nothing_to_infer",
        "uncertain",
      ]);
      expect(interrupted.reason.includes("private-token")).toBe(false);
    }
    expect(spy.answers.length).toBe(2);
    expect(spy.answers[1].reply.kind).toBe("failed");
    expect(JSON.stringify(spy.answers).includes("private-token")).toBe(false);
    failedCall = spy.answers[1].callId;
    // One attempt on the failing call: the drive did not retry it on its own.
    expect(first.frames.map(shapeOf)).toEqual(["access", "access"]);
    expect(first.closed).toBe(true);

  } finally {
    mind.close();
    await client.close();
  }

  const reopened = await opened(undefined, root, mindId);
  try {
    const spy = spied(reopened.mind);
    const request = {
      mind: spy.mind,
      runId: "run_interrupted",
      plan: { kind: "resume" as const },
    };
    const sentences: string[] = [];
    const decline = scriptedHost({ prepared: () => ELSEWHERE, answer: scriptedReply });
    const denied = await driveRun({
      ...request,
      host: decline,
      approve: ({ sentence }) => {
        sentences.push(sentence);
        return false;
      },
    });
    expect(denied.kind).toBe("declined");
    expect(decline.frames.length).toBe(0);
    expect(spy.answers.length).toBe(0);
    expect(spy.imports.length).toBe(0);
    expect(decline.closed).toBe(true);

    const second = scriptedHost({ prepared: () => ELSEWHERE, answer: scriptedReply });
    const resumed = await driveRun({
      ...request,
      host: second,
      approve: ({ sentence }) => {
        sentences.push(sentence);
        return true;
      },
    });
    expect(sentences.length).toBe(2);
    for (const sentence of sentences) {
      expectPriorDisclosure(sentence);
      expect(sentence.includes("second.invalid")).toBe(true);
      expect(sentence.includes("原有备注（如有）")).toBe(true);
      expect(sentence.includes("private-")).toBe(false);
      expect(sentence.includes(originalNote)).toBe(false);
    }
    expect(spy.imports.length).toBe(0);
    expect(spy.answers[0].callId).toBe(failedCall);
    expect(JSON.parse(second.frames[0].payload).source_note).toBe(originalNote);
    expect(resumed.kind).toBe("finished");
    if (resumed.kind === "finished") {
      expect(resumed.status.state).toBe("completed");
      expect(resumed.status.documents.map((document) => document.state)).toEqual([
        "nothing_to_infer",
        "nothing_to_infer",
      ]);
    }
    expect(second.frames.map(shapeOf)).toEqual(["access", "judgments", "decisions"]);
    expect(second.frames.some((frame) => frame.payload.includes("甲"))).toBe(false);
    expect((await reopened.mind.listIngestRuns()).length).toBe(1);
  } finally {
    reopened.mind.close();
    await reopened.client.close();
  }
}, 180_000);

test("a missing destination between prompts records one failure and permits close only", async () => {
  const { client, mind } = await opened();
  try {
    const documents = await agreed(mind, [
      { path: "a.md", text: "观测" },
      { path: "b.md", text: "公告" },
    ]);
    const spy = spied(mind);
    const host = scriptedHost({
      prepared: (attempt) => attempt < 2 ? DESTINATION : new HubRefusal("PRELUDE_MODEL_UNREADABLE", "private-token"),
      answer: scriptedReply,
    });
    let approvals = 0;
    const stopped = await driveRun({
      mind: spy.mind,
      host,
      runId: "run_missing_target",
      plan: { kind: "fresh", documents, sourceNote: null },
      approve: () => ++approvals === 1,
    });
    expect(stopped.kind).toBe("unknown_destination");
    if (stopped.kind === "unknown_destination") {
      expect(stopped.status?.documents.map(({ state }) => state)).toEqual(["nothing_to_infer", "uncertain"]);
    }
    expect(approvals).toBe(1);
    expect(host.frames.map(shapeOf)).toEqual(["access"]);
    expect(host.closed).toBe(true);
    expect(spy.answers.map(({ reply }) => reply.kind)).toEqual(["output", "failed"]);
    expect(JSON.stringify(spy.answers).includes("private-token")).toBe(false);

    const refused = scriptedHost({
      prepared: () => DESTINATION,
      answer: () => new HubRefusal("PRELUDE_MODEL_UNREADABLE", "private-token"),
    });
    const outcome = await driveRun({
      mind: spy.mind,
      host: refused,
      runId: "run_missing_target",
      plan: { kind: "resume" },
      approve: () => true,
    });
    expect(outcome.kind).toBe("unknown_destination");
    expect(refused.frames.length).toBe(0);
    expect(spy.answers.length).toBe(3);
    expect(spy.answers[2].callId).toBe(spy.answers[1].callId);
    expect(spy.answers[2].reply.kind).toBe("failed");
    expect(JSON.stringify(spy.answers[2]).includes("private-token")).toBe(false);
  } finally {
    mind.close();
    await client.close();
  }
}, 120_000);

for (const phase of ["initial", "prepare", "prompt"]) {
  for (const ambiguous of [false, true]) {
    const change = ambiguous ? "an ambiguous replacement" : "a verified path change";
    test(`${phase}: ${change} stops before sending to the replacement`, async () => {
      const { client, mind } = await opened();
      try {
        const replacement = { ...DESTINATION, baseUrl: `${DESTINATION.baseUrl}/private-route` };
        // The original pin never authorizes the replacement: an ambiguous catalog is
        // close-only, while a verified path change asks for consent again.
        const refusal = ambiguous
          ? new HubRefusal("PRELUDE_MODEL_LIST_NOT_PINNED", "the available model differs from the session")
          : new DestinationChanged("UPSTREAM_CHANGED", "the session destination differs from the consent");

        const documents = await agreed(mind, [
          { path: "a.md", text: "观测" },
          { path: "b.md", text: "公告" },
        ]);
        const spy = spied(mind);
        const runId = "run_prelude";
        const host = scriptedHost({
          prepared: (attempt) => phase === "initial" || (phase === "prepare" && attempt === 2)
            ? refusal : DESTINATION,
          answer: (request) => phase === "prompt" && request.payload.includes("公告")
            ? refusal : scriptedReply(request),
        });
        let approvals = 0;
        const stopped = await driveRun({
          mind: spy.mind, host, runId,
          plan: { kind: "fresh", documents, sourceNote: null },
          approve: () => ++approvals === 1,
        });

        expect(stopped.kind).toBe(ambiguous ? "unknown_destination" : "needs_consent");
        expect(host.closed).toBe(true);
        expect(JSON.stringify([stopped, spy.answers]).includes("private-route")).toBe(false);
        if (phase === "initial") {
          expect(approvals).toBe(0);
          expect(spy.imports.length).toBe(0);
          expect(spy.answers.length).toBe(0);
          expect(host.frames.length).toBe(0);
          expect((await mind.listIngestRuns()).length).toBe(0);
          if (stopped.kind === "needs_consent") expect(stopped.status).toBeNull();
          return;
        }

        expect(approvals).toBe(1);
        expect(host.frames.map(shapeOf)).toEqual(["access"]);
        expect(spy.answers.map(({ reply }) => reply.kind)).toEqual(["output", "failed"]);
        if (stopped.kind === "needs_consent" || stopped.kind === "unknown_destination") {
          expect(stopped.status?.documents.map(({ state }) => state)).toEqual(["nothing_to_infer", "uncertain"]);
        }
        if (ambiguous) return;

        const next = scriptedHost({ prepared: () => replacement, answer: scriptedReply });
        const resumed = await driveRun({
          mind: spy.mind, host: next, runId, plan: { kind: "resume" },
          approve: ({ sentence }) => {
            expectPriorDisclosure(sentence);
            expect(sentence.includes("first.invalid")).toBe(true);
            expect(sentence.includes("private-route")).toBe(false);
            expect(next.frames.length).toBe(0);
            return ++approvals === 2;
          },
        });
        expect(approvals).toBe(2);
        expect(resumed.kind).toBe("finished");
        expect(spy.imports.length).toBe(1);
        expect(spy.answers[2].callId).toBe(spy.answers[1].callId);
        expect(next.frames.map(shapeOf)).toEqual(["access", "judgments", "decisions"]);
        expect(JSON.parse(next.frames[0].payload).document_head).toBe("公告");
      } finally {
        mind.close();
        await client.close();
      }
    }, 180_000);
  }
}

test("a changed destination stops the run before the next send and asks again", async () => {
  const { client, mind } = await opened();
  try {
    const documents = await agreed(mind, [{ path: "10-21 观测.md", text: "# 观测\n" }]);
    // The first check takes the consent; the second passes before the access
    // call; the third, before the synthesis, reports another destination.
    const host = scriptedHost({
      prepared: (attempt) => (attempt < 2 ? DESTINATION : ELSEWHERE),
      answer: scriptedReply,
    });
    const stopped = await driveRun({
      mind,
      host,
      runId: "run_changed_destination",
      plan: { kind: "fresh", documents, sourceNote: null },
      approve: () => true,
    });
    expect(stopped.kind).toBe("needs_consent");
    expect(host.frames.map(shapeOf)).toEqual(["access"]);
    expect(host.closed).toBe(true);

    // The new destination is consented to, and the call it could not answer is asked again.
    const resumed = scriptedHost({ prepared: () => ELSEWHERE, answer: scriptedReply });
    const again = await driveRun({
      mind,
      host: resumed,
      runId: "run_changed_destination",
      plan: { kind: "resume" },
      approve: () => true,
    });
    expect(again.kind).toBe("finished");
    expect(resumed.frames.map(shapeOf)).toEqual(["judgments", "decisions"]);
  } finally {
    mind.close();
    await client.close();
  }
}, 180_000);

test("a definition changed between two sends asks again instead of sending", async () => {
  const { client, mind } = await opened();
  try {
    const documents = await agreed(mind, [{ path: "10-21 观测.md", text: "# 观测\n" }]);
    const order = scriptedHost({ prepared: () => DESTINATION, answer: scriptedReply });
    let changes = 0;
    const changing: RunMind = {
      sourceIdentities: (input) => mind.sourceIdentities(input),
      importDocuments: (input) => mind.importDocuments(input),
      startIngest: (input) => mind.startIngest(input),
      ingestStep: (runId) => mind.ingestStep(runId),
      ingestAnswer: (input) => mind.ingestAnswer(input),
      ingestStatus: (runId) => mind.ingestStatus(runId),
      listIngestRuns: () => mind.listIngestRuns(),
      readSource: (entryId, version) => mind.readSource(entryId, version),
      async profile() {
        const saved = await mind.profile();
        changes += 1;
        // The drive reads the definition once for the consent, once before the
        // first prompt; the third read answers a definition saved in between.
        return changes < 3 || saved === null ? saved : { ...saved, profileDigest: "changed" };
      },
    };
    const stopped = await driveRun({
      mind: changing,
      host: order,
      runId: "run_changed_definition",
      plan: { kind: "fresh", documents, sourceNote: null },
      approve: () => true,
    });
    expect(stopped.kind).toBe("needs_consent");
    // The access call was sent before the definition changed; the synthesis it
    // was about to ask for never was.
    expect(order.frames.map(shapeOf)).toEqual(["access"]);
  } finally {
    mind.close();
    await client.close();
  }
}, 180_000);

test("a call that never answers interrupts the run instead of waiting forever", async () => {
  const { client, mind } = await opened();
  try {
    const documents = await agreed(mind, [{ path: "10-21 观测.md", text: "# 观测\n" }]);
    const host = scriptedHost({ prepared: () => DESTINATION, answer: () => "hang" });
    const outcome = await driveRun({
      mind,
      host,
      runId: "run_deadline",
      plan: { kind: "fresh", documents, sourceNote: null },
      approve: () => true,
      deadlineMs: 40,
    });
    expect(outcome.kind).toBe("interrupted");
    if (outcome.kind === "interrupted") {
      expect(outcome.status.documents.map((document) => document.state)).toEqual(["uncertain"]);
    }
    expect(host.frames.length).toBe(1);
    expect(host.closed).toBe(true);
  } finally {
    mind.close();
    await client.close();
  }
}, 120_000);

test("a call answered outside the schema interrupts the run and is retried only by 继续分析", async () => {
  const { client, mind } = await opened();
  try {
    const documents = await agreed(mind, [{ path: "10-21 观测.md", text: "# 观测\n" }]);
    const host = scriptedHost({
      prepared: () => DESTINATION,
      answer: () => '{"access":"mentioned","anchors":[],"date_quote":null}',
    });
    const outcome = await driveRun({
      mind,
      host,
      runId: "run_off_schema",
      plan: { kind: "fresh", documents, sourceNote: null },
      approve: () => true,
    });
    expect(outcome.kind).toBe("interrupted");
    expect(host.frames.length).toBe(1);
    const runs = await mind.listIngestRuns();
    expect(runs.length).toBe(1);
    expect(runs[0].state).not.toBe("completed");
  } finally {
    mind.close();
    await client.close();
  }
}, 120_000);

test("an unfinished alias pins only the approved bytes, not a different head", async () => {
  const { client, mind } = await opened();
  try {
    const text = "观测\r\n";
    await mind.importDocuments({
      batchId: "original",
      documents: [{ bytes: text, path: "original.md" }],
    });
    const documents = await agreed(mind, [{ text, path: "alias.md" }]);
    const spy = spied(mind);
    const plan = { kind: "fresh" as const, documents, sourceNote: null };
    const host = scriptedHost({ prepared: () => DESTINATION, answer: scriptedReply });
    let starts = 0;
    const changed = await driveRun({
      mind: {
        ...spy.mind,
        async readSource(entryId, version) {
          const head = await mind.readSource(entryId, version);
          return { ...head, version: head.version + 1, bytes: "观测\n" };
        },
        startIngest(input) {
          starts++;
          return mind.startIngest(input);
        },
      },
      host, plan, runId: "changed_head", approve: () => true,
    });
    expect(changed.kind).toBe("needs_consent");
    expect(starts).toBe(0);
    expect(host.frames.length).toBe(0);
    expect((await mind.listIngestRuns()).length).toBe(0);

    const original = await driveRun({
      mind: spy.mind, plan, runId: "original_head", approve: () => true,
      host: scriptedHost({ prepared: () => DESTINATION, answer: scriptedReply }),
    });
    expect(original.kind).toBe("finished");
    expect(spy.imports.length).toBe(0);
  } finally {
    mind.close();
    await client.close();
  }
}, 120_000);

test("an over-long identity answer needs consent before import", async () => {
  const { client, mind } = await opened();
  try {
    const earlier = "# 观测\n今天结冰。\n";
    await mind.importDocuments({
      batchId: "earlier_batch",
      documents: [{ bytes: earlier, path: "10-21 观测.md" }],
    });
    const documents = await agreed(mind, [
      { path: "10-21 观测.md", text: earlier },
      { path: "10-22 公告.md", text: "# 公告\n明日停航。\n" },
    ]);
    expect(documents.map((document) => document.present)).toEqual([true, false]);
    const original = await mind.sourceIdentities({
      documents: documents.map((document) => ({ bytes: document.text, path: document.path })),
    });
    const spy = spied(mind);
    let starts = 0;
    const host = scriptedHost({ prepared: () => DESTINATION, answer: scriptedReply });
    const outcome = await driveRun({
      mind: {
        ...spy.mind,
        async sourceIdentities() {
          const answer = await spy.mind.sourceIdentities({
            documents: documents.map((document) => ({ bytes: document.text, path: document.path })),
          });
          answer.push({ ...original[0], entryId: `${original[0].entryId}-extra` });
          return answer;
        },
        startIngest(input) {
          starts++;
          return mind.startIngest(input);
        },
      },
      host,
      runId: "extra_identity",
      plan: { kind: "fresh", documents, sourceNote: null },
      approve: () => true,
    });
    expect(outcome.kind).toBe("needs_consent");
    expect(starts).toBe(0);
    expect(host.frames.length).toBe(0);
    expect(host.closed).toBe(true);
    expect((await mind.listIngestRuns()).length).toBe(0);
  } finally {
    mind.close();
    await client.close();
  }
}, 120_000);

test("a fresh note accepts 500 Unicode characters and refuses 501 before consent or import", async () => {
  const { client, mind } = await opened();
  try {
    const documents = await agreed(mind, [{ text: "观测", path: "day.md" }]);
    const spy = spied(mind);
    const limit = "𠀀".repeat(500);
    const host = scriptedHost({ prepared: () => DESTINATION, answer: scriptedReply });
    const refused = await driveRun({
      mind: spy.mind, host, runId: "long_note",
      plan: { kind: "fresh", documents, sourceNote: limit + "甲" },
      approve: () => { throw new Error("an invalid note must not ask for consent"); },
    });
    expect(refused.kind).toBe("needs_consent");
    expect(host.prepares).toBe(0);
    expect(host.frames.length).toBe(0);
    expect(host.closed).toBe(true);
    expect(spy.imports.length).toBe(0);
    expect((await mind.listIngestRuns()).length).toBe(0);

    const accepted = scriptedHost({ prepared: () => DESTINATION, answer: scriptedReply });
    const outcome = await driveRun({
      mind: spy.mind, host: accepted, runId: "limit_note",
      plan: { kind: "fresh", documents, sourceNote: limit },
      approve: () => true,
    });
    expect(outcome.kind).toBe("finished");
    expect(JSON.parse(accepted.frames[0].payload).source_note).toBe(limit);
  } finally {
    mind.close();
    await client.close();
  }
}, 120_000);

test("Tier 2 structured_shot discloses honestly and settles only through MindCore ingest", async () => {
  const { client, mind } = await opened();
  try {
    const documents = await agreed(mind, [{ path: "10-21 观测.md", text: "# 观测\n" }]);
    const { mind: spy, imports, answers } = spied(mind);
    const host = scriptedHost({
      structured: { tier: "structured_shot", harness: "codex", model: null, permissionMode: "denyAll" },
      answer: scriptedReply,
    });
    const asked: string[] = [];
    const outcome = await driveRun({
      mind: spy,
      host,
      runId: "run_structured_shot",
      plan: { kind: "fresh", documents, sourceNote: "十月记录" },
      approve: (request) => {
        asked.push(request.sentence);
        expect(request.binding.tier).toBe("structured_shot");
        if (request.binding.tier === "structured_shot") {
          expect(request.binding.harness).toBe("codex");
          expect(request.binding.model).toBeNull();
          expect(request.binding.permissionMode).toBe("denyAll");
        }
        expect(host.frames.length).toBe(0);
        expect(host.prepares).toBe(0);
        expect(imports.length).toBe(0);
        return true;
      },
    });
    expect(asked.length).toBe(1);
    const sentence = asked[0];
    for (const part of [
      "「白湖科考站」的定义",
      "本批备注",
      "codex",
      "默认模型",
      "零工具权限模式",
      "denyAll",
      "自身配置管理",
    ]) {
      expect(sentence.includes(part)).toBe(true);
    }
    for (const absent of ["first.invalid", "127.0.0.1", "http", "baseUrl", "host", "8 步", "密封"]) {
      expect(sentence.includes(absent)).toBe(false);
    }
    expect(outcome.kind).toBe("finished");
    if (outcome.kind === "finished") {
      expect(outcome.status.state).toBe("completed");
      expect(outcome.status.documents.map((document) => document.state)).toEqual(["nothing_to_infer"]);
    }
    expect(answers.length).toBeGreaterThan(0);
    expect(imports.length).toBe(1);
    expect(host.frames.map(shapeOf)).toEqual(["access", "judgments", "decisions"]);
    expect(host.closed).toBe(true);
  } finally {
    mind.close();
    await client.close();
  }
}, 120_000);

test("Tier 2 decline imports nothing and sends no prompt", async () => {
  const { client, mind } = await opened();
  try {
    const documents = await agreed(mind, [{ path: "10-21 观测.md", text: "# 观测\n" }]);
    const { mind: spy, imports } = spied(mind);
    const host = scriptedHost({
      structured: { tier: "structured_shot", harness: "codex", model: { provider: "openai", modelId: "gpt-5-codex" }, permissionMode: "denyAll" },
      answer: scriptedReply,
    });
    let approvals = 0;
    const outcome = await driveRun({
      mind: spy,
      host,
      runId: "run_structured_declined",
      plan: { kind: "fresh", documents, sourceNote: null },
      approve: ({ sentence }) => {
        approvals += 1;
        expect(sentence.includes("openai / gpt-5-codex")).toBe(true);
        expect(sentence.includes("codex")).toBe(true);
        expect(sentence.includes("零工具权限模式")).toBe(true);
        expect(sentence.includes("first.invalid")).toBe(false);
        expect(host.frames.length).toBe(0);
        expect(host.prepares).toBe(0);
        return false;
      },
    });
    expect(outcome).toEqual({ kind: "declined" });
    expect(approvals).toBe(1);
    expect(imports.length).toBe(0);
    expect(host.frames.length).toBe(0);
    expect(host.closed).toBe(true);
    expect((await mind.listIngestRuns()).length).toBe(0);
  } finally {
    mind.close();
    await client.close();
  }
}, 120_000);

for (const code of ["HOST_AUTH_UNAVAILABLE", "UNTRUSTED_FILE"] as const) {
  test(`${code} is a blocked refusal before consent or import`, async () => {
    const { client, mind } = await opened();
    try {
      const documents = await agreed(mind, [{ path: "10-21 观测.md", text: "# 观测\n" }]);
      const { mind: spy, imports } = spied(mind);
      const host = scriptedHost({
        prepared: () => new HubRefusal(code, "private /Users/someone/agent"),
        answer: scriptedReply,
      });
      const outcome = await driveRun({
        mind: spy,
        host,
        runId: `run_${code}`,
        plan: { kind: "fresh", documents, sourceNote: null },
        approve: () => {
          throw new Error("a refusal must not ask for consent");
        },
      });
      expect(outcome).toEqual({ kind: "refused", code, delivery: "blocked" });
      expect(JSON.stringify(outcome).includes("private")).toBe(false);
      expect(imports.length).toBe(0);
      expect(host.frames.length).toBe(0);
      expect(host.closed).toBe(true);
      expect((await mind.listIngestRuns()).length).toBe(0);
    } finally {
      mind.close();
      await client.close();
    }
  }, 120_000);
}

test("destination and upstream changes map to distinct needs-consent outcomes", async () => {
  for (const [code, reason] of [
    ["DESTINATION_CHANGED", "the destination changed"],
    ["UPSTREAM_CHANGED", "the upstream changed"],
  ] as const) {
    const { client, mind } = await opened();
    try {
      const documents = await agreed(mind, [{ path: "10-21 观测.md", text: "# 观测\n" }]);
      const { mind: spy, imports } = spied(mind);
      const host = scriptedHost({
        prepared: () => new DestinationChanged(code, "moved before write"),
        answer: scriptedReply,
      });
      const outcome = await driveRun({
        mind: spy,
        host,
        runId: `run_${code}`,
        plan: { kind: "fresh", documents, sourceNote: null },
        approve: () => {
          throw new Error("a changed target must ask again before consent");
        },
      });
      expect(outcome).toEqual({
        kind: "needs_consent",
        reason,
        code,
        status: null,
        delivery: "blocked",
      });
      expect(imports.length).toBe(0);
      expect(host.frames.length).toBe(0);
      expect(host.closed).toBe(true);
    } finally {
      mind.close();
      await client.close();
    }
  }
}, 120_000);

test("a prompt-time auth refusal records one failure and sends zero prompt bytes", async () => {
  const { client, mind } = await opened();
  try {
    const documents = await agreed(mind, [{ path: "10-21 观测.md", text: "# 观测\n" }]);
    const { mind: spy, imports, answers } = spied(mind);
    const host = scriptedHost({
      prepared: () => DESTINATION,
      answer: (request) => shapeOf(request) === "access"
        ? new HubRefusal("HOST_AUTH_UNAVAILABLE", "private /Users/someone/agent")
        : scriptedReply(request),
    });
    const outcome = await driveRun({
      mind: spy,
      host,
      runId: "run_prompt_auth_refused",
      plan: { kind: "fresh", documents, sourceNote: null },
      approve: () => true,
    });
    expect(outcome.kind).toBe("refused");
    if (outcome.kind === "refused") {
      expect(outcome.code).toBe("HOST_AUTH_UNAVAILABLE");
      expect(outcome.delivery).toBe("blocked");
      expect(outcome.status?.documents.map((document) => document.state)).toEqual(["uncertain"]);
    }
    expect(imports.length).toBe(1);
    expect(host.frames.length).toBe(0);
    expect(answers.map(({ reply }) => reply.kind)).toEqual(["failed"]);
    expect(JSON.stringify([outcome, answers]).includes("private")).toBe(false);
    expect(host.closed).toBe(true);
  } finally {
    mind.close();
    await client.close();
  }
}, 120_000);

test("an invalid structured-shot target is refused before consent or import", async () => {
  const { client, mind } = await opened();
  try {
    const documents = await agreed(mind, [{ path: "10-21 观测.md", text: "# 观测\n" }]);
    const { mind: spy, imports } = spied(mind);
    const invalid = {
      tier: "structured_shot",
      harness: "codex",
      model: null,
      permissionMode: "allowAll",
    } as unknown as StructuredShotTarget;
    const host = scriptedHost({
      structured: invalid,
      answer: scriptedReply,
    });
    const outcome = await driveRun({
      mind: spy,
      host,
      runId: "run_invalid_structured",
      plan: { kind: "fresh", documents, sourceNote: null },
      approve: () => {
        throw new Error("an invalid target must not ask for consent");
      },
    });
    expect(outcome).toEqual({ kind: "refused", code: "INVALID_INPUT", delivery: "blocked" });
    expect(imports.length).toBe(0);
    expect(host.frames.length).toBe(0);
    expect(host.prepares).toBe(0);
    expect(host.closed).toBe(true);
  } finally {
    mind.close();
    await client.close();
  }
}, 120_000);

test("actionable provider refusal codes interrupt with typed causes and honest delivery", async () => {
  const cases = [
    ["RATE_LIMITED", "rate_limited"],
    ["QUOTA_EXCEEDED", "quota_exceeded"],
    ["MODEL_NOT_FOUND", "model_not_found"],
    ["CONTEXT_OVERFLOW", "context_overflow"],
    ["PROTOCOL_ERROR", "protocol_error"],
  ] as const;

  for (const [code, cause] of cases) {
    for (const delivery of ["blocked", "sent"] as const) {
      const { client, mind } = await opened();
      try {
        const documents = await agreed(mind, [{ path: "10-21 观测.md", text: "# 观测\n" }]);
        const { mind: spy, answers } = spied(mind);
        const host = scriptedHost({
          prepared: () => DESTINATION,
          answer: () => {
            const error = new HubRefusal(code, `Bearer secret /Users/private/${code}`);
            error.delivery = delivery;
            return error;
          },
        });
        const outcome = await driveRun({
          mind: spy,
          host,
          runId: `run_${cause}_${delivery}`,
          plan: { kind: "fresh", documents, sourceNote: null },
          approve: () => true,
        });
        expect(outcome.kind).toBe("interrupted");
        if (outcome.kind === "interrupted") {
          expect(outcome.cause).toBe(cause);
          expect(outcome.written).toBe(delivery === "sent");
          expect(outcome.delivery).toBe(delivery);
          expect(outcome.timedOut).toBe(false);
          expect(outcome.status.documents.map((doc) => doc.state)).toEqual(["uncertain"]);
        }
        const serialized = JSON.stringify([outcome, answers]);
        expect(serialized).not.toContain(code);
        expect(serialized).not.toContain("secret");
        expect(serialized).not.toContain("/Users/");
        expect(host.closed).toBe(true);
      } finally {
        mind.close();
        await client.close();
      }
    }
  }
}, 180_000);
