// The one host path against a real isolated authority and a synthetic host:
// the destination read, the consent, the import, the ordered selection and each
// terminal outcome the product names. No process, no model, no network: the
// role replies are scripted JSON the real schemas admit.
import { expect, test } from "nsh/test";
import { MindcoreClient } from "mindcore";
import type { DocumentImportRequest, IngestStatusView, MindHandle } from "mindcore";

import type { AgreedDocument } from "./consent";
import { driveRun, type RunMind } from "./driver";
import type { RoleFrameRequest } from "../reasoning/frame";
import { HostRefusal, type PreparedDestination } from "../reasoning/prelude";
import type { HostTurn } from "../reasoning/process";
import type { TurnHost } from "./turn";

const TENANT = "viewer_analysis";

const DESTINATION = {
  provider: "loopback",
  modelId: "synthetic-model",
  api: "openai-completions",
  baseUrl: "http://127.0.0.1:43117/v1",
};

/** The one target a scripted run sends to; a changed one is another destination. */
const ELSEWHERE = {
  ...DESTINATION,
  baseUrl: "http://127.0.0.1:43118/v1",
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
async function opened(options?: { profile: boolean }): Promise<Opened> {
  const authorityRoot = freshRoot();
  const client = await MindcoreClient.open({
    authorityRoot,
    tenant: TENANT,
    principalId: "caller_viewer",
    journalDir: `${authorityRoot}/tenants/${TENANT}`,
    adoptionRoute: null,
  });
  const mindId = (await client.createMind({ displayName: "白湖科考站" })).id;
  if (options?.profile ?? true) {
    await client.saveProfile(mindId, {
      name: "白湖科考站",
      tags: ["观测"],
      description: null,
      aliases: [],
    });
  }
  return { client, mind: await client.openMind(mindId) };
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
  prepared: (attempt: number) => typeof DESTINATION | Error;
  /** The completed reply text, the error the turn throws, or a turn that never answers. */
  answer: (request: RoleFrameRequest) => string | Error | "hang";
}

interface ScriptedHost extends TurnHost {
  readonly frames: RoleFrameRequest[];
  readonly closed: boolean;
}

/** A host that never spawns anything: it answers exactly the script it was given. */
function scriptedHost(script: HostScript): ScriptedHost {
  const frames: RoleFrameRequest[] = [];
  let prepares = 0;
  let closed = false;
  return {
    frames,
    get closed() {
      return closed;
    },
    async prepare(): Promise<PreparedDestination> {
      const value = script.prepared(prepares);
      prepares += 1;
      if (value instanceof Error) {
        throw value;
      }
      return {
        ...value,
        systemPrompt: [],
        tools: [],
        messageCount: 0,
        available: [`${value.provider}/${value.modelId}`],
      };
    },
    async prompt(request: RoleFrameRequest): Promise<HostTurn> {
      frames.push(request);
      const reply = script.answer(request);
      if (reply instanceof Error) {
        throw reply;
      }
      if (reply === "hang") {
        return Promise.withResolvers<HostTurn>().promise;
      }
      return {
        status: "completed",
        text: reply,
        provider: DESTINATION.provider,
        modelId: DESTINATION.modelId,
        settled: true,
        prepared: {
          ...DESTINATION,
          systemPrompt: [],
          tools: [],
          messageCount: 0,
          available: [`${DESTINATION.provider}/${DESTINATION.modelId}`],
        },
        wireId: `wire-${frames.length}`,
      };
    },
    close() {
      closed = true;
    },
  };
}

/** The Mind handle with the one call a mixed batch's assertion needs to see. */
function spied(mind: MindHandle): { mind: RunMind; imports: DocumentImportRequest[] } {
  const imports: DocumentImportRequest[] = [];
  return {
    imports,
    mind: {
      sourceIdentities: (input) => mind.sourceIdentities(input),
      importDocuments: (input) => {
        imports.push(input);
        return mind.importDocuments(input);
      },
      startIngest: (input) => mind.startIngest(input),
      ingestStep: (runId) => mind.ingestStep(runId),
      ingestAnswer: (input) => mind.ingestAnswer(input),
      ingestStatus: (runId) => mind.ingestStatus(runId),
      listIngestRuns: () => mind.listIngestRuns(),
      readSource: (entryId, version) => mind.readSource(entryId, version),
      profile: () => mind.profile(),
    },
  };
}

function pathsOf(status: IngestStatusView): (string | null)[] {
  return status.documents.map((document) => document.path);
}

test("no destination: nothing is imported, nothing is sent and no consent is asked", async () => {
  const { client, mind } = await opened();
  try {
    const documents = await agreed(mind, [{ path: "10-21 观测.md", text: "# 观测\n" }]);
    const host = scriptedHost({
      prepared: () => new HostRefusal("the session model is missing"),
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
    expect(outcome).toEqual({ kind: "unknown_destination" });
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
    expect(asked).toEqual([
      {
        sentence:
          "同意后，这 1 份文档、「白湖科考站」的定义和本批备注将发送到 127.0.0.1:43117 上的 loopback / synthetic-model。",
        documents: 1,
      },
    ]);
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
    const replay = scriptedHost({ prepared: () => DESTINATION, answer: scriptedReply });
    const again = await driveRun({
      mind: spy,
      host: replay,
      runId: "run_fresh",
      plan: { kind: "resume" },
      approve: () => true,
    });
    expect(again.kind).toBe("finished");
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

test("a failed call interrupts the run, keeps settled documents and resumes with only the rest", async () => {
  const { client, mind } = await opened();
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
        return new Error("the omp process exited");
      },
    });
    const interrupted = await driveRun({
      mind,
      host: first,
      runId: "run_interrupted",
      plan: { kind: "fresh", documents, sourceNote: null },
      approve: () => true,
    });
    expect(interrupted.kind).toBe("interrupted");
    if (interrupted.kind === "interrupted") {
      // The settled document keeps its result; the one that failed is uncertain.
      expect(interrupted.status.documents.map((document) => document.state)).toEqual([
        "nothing_to_infer",
        "uncertain",
      ]);
      expect(interrupted.reason).toBe("the omp process exited");
    }
    // One attempt on the failing call: the drive did not retry it on its own.
    expect(first.frames.map(shapeOf)).toEqual(["access", "access"]);
    expect(first.closed).toBe(true);

    // 继续分析 asks only what is left: the second document, then the judgments of the run.
    const second = scriptedHost({ prepared: () => DESTINATION, answer: scriptedReply });
    const resumed = await driveRun({
      mind,
      host: second,
      runId: "run_interrupted",
      plan: { kind: "resume" },
      approve: () => true,
    });
    expect(resumed.kind).toBe("finished");
    if (resumed.kind === "finished") {
      expect(resumed.status.state).toBe("completed");
      expect(resumed.status.documents.map((document) => document.state)).toEqual([
        "nothing_to_infer",
        "nothing_to_infer",
      ]);
    }
    expect(second.frames.map(shapeOf)).toEqual(["access", "judgments", "decisions"]);
    expect(second.frames.some((request) => request.payload.includes("甲"))).toBe(false);
    expect((await mind.listIngestRuns()).length).toBe(1);
  } finally {
    mind.close();
    await client.close();
  }
}, 180_000);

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
