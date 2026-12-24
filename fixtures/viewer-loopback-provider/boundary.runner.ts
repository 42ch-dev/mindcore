// Copied beside boundary.test.ts only in the isolated app. The launcher
// verifies the network side independently, including the absence of POSTs.
import { createHash } from "crypto";
import fs from "fs/promises";
import { MindcoreClient, type IngestStep, type MindHandle } from "mindcore";
import { Storage } from "nsh";
import { dirname, join } from "path";
import process from "process";
import { batchDigest } from "./analysis/consent";
import { readDestination } from "./analysis/destination";
import { driveRun, type RunMind } from "./analysis/driver";
import { input } from "./boundary.input";
import { previewZip } from "./intake/preview";
import { startHubHost, type HarnessHost } from "./reasoning/hub";

function escapeAt(json: string): string {
  let inString = false;
  let escaped = false;
  let out = "";
  for (const char of json) {
    if (inString) {
      if (escaped) {
        escaped = false;
        out += char;
      } else if (char === "\\") {
        escaped = true;
        out += char;
      } else if (char === '"') {
        inString = false;
        out += char;
      } else if (char === "@") {
        out += "\\u0040";
      } else {
        out += char;
      }
    } else {
      if (char === '"') inString = true;
      out += char;
    }
  }
  return out;
}

function roleFrame(request: { systemPrompt: string; outputSchema: unknown; payload: string }): string {
  const payload = JSON.parse(request.payload) as Record<string, unknown>;
  return escapeAt(JSON.stringify({
    ...payload,
    instructions: request.systemPrompt,
    output_schema: request.outputSchema,
  }));
}

class BoundaryFailure extends Error {}

// Report the operation, never the prompt, state, provider error or source.
let phase = "open the native client";

function check(ok: unknown, message: string): asserts ok {
  if (!ok) throw new BoundaryFailure(message);
}

async function verifyCitation(mind: MindHandle, ids: string[]) {
  const expected = input.citation;
  for (const id of ids) {
    const item = await mind.knowledgeGet(id);
    for (const ref of item.evidence ?? []) {
      if (ref.byteStart !== expected.start || ref.byteEnd !== expected.end) continue;
      const passage = await mind.sourcePassage({
        entryId: ref.documentId, version: ref.version, byteStart: ref.byteStart, byteEnd: ref.byteEnd,
      });
      if (passage.path === expected.path && passage.text === expected.text) return;
    }
  }
  throw new BoundaryFailure("the settled knowledge does not cite the pinned October passage");
}

async function drive(mind: MindHandle, dataDir: string, profileDigest: string) {
  const { scenario } = input;
  phase = "preview and identify the October archive";
  const { documents, excluded, truncated } = await previewZip(
    { name: "october.zip", bytes: new Uint8Array(input.archive) },
    (batch) => mind.sourceIdentities(batch),
  );
  check(!truncated && documents.length === 7 && excluded.length === 5 &&
    documents.every((doc) => doc.eligible && !doc.present && !doc.analyzed &&
      input.documents.some((expected) => expected.path === doc.path)), "unexpected October preview");
  phase = "discover the configured destination";
  const consent = await readDestination({ cwd: dataDir });
  check(consent && consent.provider === "loopback" && consent.modelId === "synthetic-model" &&
    consent.api === "openai-completions" && consent.baseUrl === "http://127.0.0.1:43119/v1",
    "the isolated process did not resolve the annotated loopback model");

  // Observe the generated requests before the driver transforms them. Never
  // substitute the host or keep the prompt, source or assistant text in logs.
  const hashes: string[] = [];
  function observe(step: IngestStep) {
    if (step.request) {
      const frame = roleFrame(step.request);
      hashes.push(createHash("sha256").update(frame).digest("hex"));
    }
    return step;
  }
  let approved = false;
  let asked = false;
  let imported = false;
  const observed: RunMind = {
    sourceIdentities: (batch) => mind.sourceIdentities(batch),
    importDocuments: (batch) => {
      check(approved && !imported, "import before approval or repeated import");
      imported = true;
      phase = "import the approved documents";
      return mind.importDocuments(batch);
    },
    startIngest: async (request) => {
      phase = "start the approved run";
      return observe(await mind.startIngest(request));
    },
    ingestAnswer: async (answer) => {
      phase = `answer request ${hashes.length} (${answer.reply.kind})`;
      const next = await mind.ingestAnswer(answer);
      return answer.reply.kind === "failed" ? next : observe(next);
    },
    ingestStep: (id) => mind.ingestStep(id),
    ingestStatus: (id) => mind.ingestStatus(id),
    listIngestRuns: () => mind.listIngestRuns(),
    readSource: (id, version) => mind.readSource(id, version),
    profile: () => mind.profile(),
  };
  phase = "start the pinned process";
  const started = await startHubHost({ cwd: dataDir, destination: consent });
  let host: HarnessHost = started;
  let closedDuringTurn = false;
  let canceling: Promise<void> = Promise.resolve();
  if (scenario === "interrupt") {
    // Cancel the first turn as soon as one frame proves the POST landed; the
    // timer is only a safety net. The provider stalls mid-stream, so it can
    // never complete before cancellation lands.
    let interrupted = false;
    let timer: number | undefined;
    const interrupt = () => {
      if (interrupted) return;
      interrupted = true;
      closedDuringTurn = true;
      clearTimeout(timer);
      timer = undefined;
      canceling = started.cancel().catch(() => undefined);
    };
    host = {
      harness: started.harness,
      runtime: started.runtime,
      destination: started.destination,
      get delivery() {
        return started.delivery;
      },
      prepare: () => started.prepare(),
      prompt: (request, callId, onWritten) => {
        if (interrupted) return started.prompt(request, callId, onWritten);
        timer = setTimeout(interrupt, 15_000);
        return started.prompt(request, callId, () => {
          onWritten?.();
          interrupt();
        }).finally(() => {
          clearTimeout(timer);
          timer = undefined;
        });
      },
      cancel: () => started.cancel(),
      close: async () => {
        await canceling;
        await started.close();
      },
    };
  }
  const runId = `october_${scenario}`;
  phase = "prepare consent";
  const result = await driveRun({
    mind: observed, host, runId, plan: { kind: "fresh", documents, sourceNote: null },
    approve({ binding, sentence, documents: count }) {
      const dest = binding.destination;
      check(!asked && count === documents.length && binding.batchDigest === batchDigest(documents, null) &&
        binding.profileDigest === profileDigest && dest.host === "127.0.0.1:43119" &&
        dest.provider === consent.provider && dest.id === consent.modelId && dest.api === consent.api &&
        [dest.host, dest.id, dest.provider, input.profile.name].every((part) => sentence.includes(part)),
        "consent did not cover the preview, definition and resolved destination");
      asked = true;
      approved = scenario !== "decline";
      return approved;
    },
  });
  check(asked, `the driver did not ask for consent (${result.kind})`);
  phase = `check ${result.kind} after ${hashes.length} role requests`;
  const runs = await mind.listIngestRuns();
  if (scenario === "decline") {
    const identities = await mind.sourceIdentities({
      documents: documents.map(({ text, path }) => ({ bytes: text, path })),
    });
    check(result.kind === "declined" && !imported && !runs.length &&
      identities.length === documents.length && identities.every((doc) => !doc.present),
      "declining changed the Mind");
  } else {
    check(imported && runs.length === 1 && runs[0].runId === runId, "expected one imported run");
    const status = await mind.ingestStatus(runId);
    const items = await mind.runContributions(runId);
    if (scenario === "interrupt") {
      check(closedDuringTurn && result.kind === "interrupted" && status.state !== "completed" &&
        status.settledDocuments === 0 && status.documents[0].state === "uncertain" &&
        !items.memoryRecordIds.length && !items.knowledgeEntryIds.length && !items.cognitionAppendSeqs.length,
        "closing the first turn did not stop without a result");
    } else {
      check(result.kind === "finished" && status.state === "completed" && status.settledDocuments === 3 &&
        status.documents.length === documents.length && input.documents.every((doc) =>
          status.documents.some((row) => row.path === doc.path &&
            row.state === (doc.none ? "nothing_to_infer" : "settled"))),
        `unexpected October settlement (${result.kind}, ${status.state}, ${status.settledDocuments} settled, ${hashes.length} requests)`);
      check(items.memoryRecordIds.length === 4 && items.knowledgeEntryIds.length === 2 &&
        items.cognitionAppendSeqs.length === 1, "unexpected October contributions");
      phase = "read the settled evidence";
      await verifyCitation(mind, items.knowledgeEntryIds);
    }
  }
  phase = "record frame digests";
  await fs.writeFile(join(dataDir, `boundary-${scenario}.json`), JSON.stringify(hashes));
}

async function run() {
  check(process.env.MIND_VIEWER_OMP && process.env.PI_CODING_AGENT_DIR === input.agentDir,
    "the synthetic stage is missing");
  const dataDir = join(dirname(input.agentDir), "data");
  const authorityRoot = join(dataDir, `mind-${input.scenario}`);
  const tenant = "viewer_boundary";
  const client = await MindcoreClient.open({
    authorityRoot, tenant, principalId: "caller_viewer", journalDir: join(authorityRoot, "tenants", tenant),
  });
  try {
    phase = "create the Mind";
    const { id } = await client.createMind({ displayName: input.profile.name });
    phase = "save the October profile";
    const profile = await client.saveProfile(id, input.profile);
    phase = "open the October Mind";
    const mind = await client.openMind(id);
    try {
      await drive(mind, dataDir, profile.profileDigest);
    } finally {
      mind.close();
    }
  } finally {
    await client.close();
  }
}

run().then(
  () => Storage.setItem("batch", "verified"),
  (error) => Storage.setItem("batch", `October ${input.scenario}: ${
    error instanceof BoundaryFailure ? error.message : `native operation failed: ${phase}`
  }`),
);
