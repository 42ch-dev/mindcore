// Only this headless entry can choose a temporary authority, local input or scripted turn.
import { host as events, mount, Storage, Text } from "nsh";
import type {
  ContractView,
  DiscoveryView,
  FrameView,
  ModelCatalogView,
  ModelView,
  ProfileBindingView,
  ProviderView,
  ReclaimProofView,
  RuntimeView,
  SessionProfileView,
  TurnOutcomeView,
  TurnRequestView,
} from "agents-hub";
import { MindWindow } from "../MindWindow";
import { DESTINATION, scriptedHost, shapeOf } from "../analysis/scripted.fixture";
import { previewFolder } from "../intake/preview";
import {
  DestinationChanged,
  HubRefusal,
  HubSession,
  type HubLike,
  type RawSession,
} from "../reasoning/hub";
import { MindcoreClient } from "mindcore";
import { createSession, type UseClient } from "./minds";
import { A, B, answer } from "./station.fixture";
import { createWindowHost, type WindowHost } from "./windowFlow";

const OMP_RUNTIME: RuntimeView = { handle: `rt_${"a".repeat(32)}`, entry: "omp" };
const CLAUDE_RUNTIME: RuntimeView = { handle: `rt_${"b".repeat(32)}`, entry: "claude" };

function modelView(modelId: string, overrides: Partial<ModelView> = {}): ModelView {
  return {
    modelId,
    isDefault: false,
    capabilities: [],
    inputModalities: [],
    reasoningEfforts: [],
    serviceTiers: [],
    ...overrides,
  };
}

function providerView(id: string, models: ModelView[], overrides: Partial<ProviderView> = {}): ProviderView {
  return { id, models, kind: "real", isDefault: false, canEdit: true, ...overrides };
}

function productionBinding(profile: SessionProfileView): ProfileBindingView {
  return {
    binding: `${profile}:binding`,
    profile,
    status: "ready",
    reason: "none",
    driver: "omp_rpc",
    capabilities: { streaming: true, cancel: true, permissionPolicy: true, mcpInjection: false, resume: false },
    supportsModelSelection: true,
    supportsModelProvider: true,
    supportsReasoningEffort: false,
    supportsServiceTier: false,
    support: {
      streaming: "supported",
      cancel: "supported",
      permissionPolicy: "supported",
      mcpInjection: "not_implemented",
      resume: "not_implemented",
    },
    pureReasoningSupport: { zeroToolSeal: "supported", destinationAttestation: "supported" },
    structuredShotSupport: { outputSchema: "supported" },
    hostAuth: "ready",
  };
}

class ProductionRaw implements RawSession {
  constructor(private readonly sent: { head: string; note: string | null }[]) {}

  async turn(
    request: TurnRequestView,
    onFrame?: ((frame: FrameView) => void) | null,
  ): Promise<TurnOutcomeView> {
    const payloadText = request.profile === "structured_shot"
      ? request.prompt.slice(request.prompt.lastIndexOf("\n\n") + 2)
      : request.prompt;
    const payload = JSON.parse(payloadText);
    const shape = shapeOf({ systemPrompt: "", outputSchema: request.outputSchema, payload });
    if (shape === "access") {
      this.sent.push({ head: payload.document_head, note: payload.source_note ?? null });
    }
    const role = shape === "access" ? "access" : shape === "claims" ? "extractor" :
      shape === "judgments" ? "synthesis" : "reviewer";
    const reply = answer({ role, payload: payloadText, documentId: payload.claims ? "document" : null }, true);
    const text = JSON.stringify(reply.value);
    onFrame?.({ kind: "text", seq: 1, delta: text });
    return { stop: { reason: "end_turn" } };
  }

  async cancel(): Promise<void> {}

  async close(): Promise<ReclaimProofView> {
    return {
      reason: "shutdown", leaderExit: "gone", treeExit: "gone", survivors: 0,
      abort: "not_requested", cleanup: "done", escalatedToKill: false, class: "reclaimed",
    };
  }
}

class ProductionHub implements HubLike {
  closed = 0;

  constructor(private readonly sent: { head: string; note: string | null }[]) {}

  async discover(): Promise<DiscoveryView> {
    return {
      runtimes: [OMP_RUNTIME, CLAUDE_RUNTIME],
      notInstalled: [],
      probeFailed: [],
      probeFailedReasons: [],
      untrusted: [],
      untrustedReasons: [],
      adaptations: [
        {
          entry: "omp",
          status: "ready",
          reason: "none",
          supportedProfiles: ["pure_reasoning"],
          profileBindings: [],
          catalogAvailable: true,
          catalogSource: "omp_rpc_available_models",
          catalogTier: "catalog",
          catalogReason: null,
        },
        {
          entry: "claude",
          status: "ready",
          reason: "none",
          supportedProfiles: ["structured_shot"],
          profileBindings: [],
          catalogAvailable: true,
          catalogSource: "cli_recipe",
          catalogTier: "catalog",
          catalogReason: null,
        },
      ],
      spellings: [{ spelling: "omp", entry: "omp" }, { spelling: "claude", entry: "claude" }],
    };
  }

  inspectProfile(_runtime: RuntimeView, profile: SessionProfileView): ProfileBindingView {
    return productionBinding(profile);
  }

  async listModels(runtime: RuntimeView): Promise<ModelCatalogView> {
    if (runtime.entry === "omp") {
      return {
        providers: [providerView("loopback", [
          modelView("synthetic-model", { api: "openai-completions", baseUrl: DESTINATION.baseUrl }),
          modelView("other-model", { api: "openai-completions", baseUrl: "https://second.invalid/v1" }),
        ])],
        source: "omp_rpc_available_models",
        customizable: true,
        readonlyReason: null,
        harnessId: "omp",
        droppedCount: 0,
      };
    }
    return {
      providers: [providerView("anthropic", [modelView("sonnet"), modelView("haiku")])],
      source: "cli_recipe",
      customizable: false,
      readonlyReason: "runtime_managed_destination",
      harnessId: "claude",
      droppedCount: 0,
    };
  }

  async openSession(_runtime: RuntimeView, _contract: ContractView): Promise<RawSession> {
    return new ProductionRaw(this.sent);
  }

  async close(): Promise<void> {
    this.closed += 1;
  }
}

async function start() {
  const root = await Storage.getItem("authorityRoot");
  if (!root || !/^\.nsh\/mind-viewer-test-\d+-[0-9a-f-]{36}$/.test(root)) {
    mount(() => <Text testID="missing-test-root">缺少测试目录</Text>);
    return;
  }
  const scenario = await Storage.getItem("scenario");
  const session = createSession(root);
  const sent: { head: string; note: string | null }[] = [];
  const midRun = scenario === "blocked-change" || scenario === "blocked-unknown";
  const finalCheck = scenario === "state-error" || scenario === "state-timeout" || scenario === "write-error";
  const commands: string[] = [];
  // The authority permits one owner per process, including during a pending host call.
  events.on<string>("read-station", async (key) => {
    const snapshot = await session(async (client) => {
      const info = (await client.listMinds()).find((mind) => mind.displayName === "白湖科考站");
      if (!info) throw new Error("Missing station");
      const handle = await client.openMind(info.id);
      try {
        const runs = await handle.listIngestRuns();
        const status = runs.length ? await handle.ingestStatus(runs[0].runId) : null;
        return { production: info.production, runs, documents: status?.documents, settled: status?.settledDocuments, sent, commands };
      } finally {
        handle.close();
      }
    });
    await Storage.setItem(key, JSON.stringify(snapshot));
  });
  let refuseNextRead = false;
  let firstRead = scenario === "load-refusal";
  let starts = 0;
  let discoveries = 0;
  const moved = { ...DESTINATION, baseUrl: "https://first.invalid/new-private-path" };
  const latest = { ...DESTINATION, baseUrl: "https://second.invalid/latest-private-path?token=synthetic" };
  const release = Promise.withResolvers<void>();
  events.on("release-start", () => release.resolve());
  const releaseDiscovery = Promise.withResolvers<void>();
  events.on("release-discovery", () => releaseDiscovery.resolve());
  let simulatedLock = scenario === "readonly-locked";
  events.on("release-writer-lock", () => { simulatedLock = false; });
  const rawUseClient: UseClient = scenario === "readonly-locked"
    ? async (work) => {
      const client = await MindcoreClient.open({
        authorityRoot: root,
        tenant: "local",
        principalId: "local_viewer",
        journalDir: `${root}/tenants/local`,
        mode: simulatedLock ? "read_only" : "auto",
      });
      try {
        // Expose a real read-only client while locked, rejecting promotion with the module's
        // retryable writer-lock refusal until the test releases the simulated competing writer.
        const view = simulatedLock
          ? new Proxy(client, {
            get(target, prop, receiver) {
              if (prop === "tryPromoteWriter") {
                return async () => {
                  const err = new Error("writer lock is held by another process") as Error & {
                    code: string;
                    details: Record<string, string>;
                  };
                  err.code = "INTERNAL_ERROR";
                  err.details = { reason: "STORE_WRITER_LOCKED", retry_class: "retryable" };
                  throw err;
                };
              }
              const value = Reflect.get(target, prop, receiver);
              return typeof value === "function" ? value.bind(target) : value;
            },
          })
          : client;
        return await work(view);
      } finally {
        await client.close();
      }
    }
    : session;
  const rawRunner: UseClient = scenario === "shared-sqlite"
    ? (work) => session(async (client) => work(new Proxy(client, {
        get(target, prop, receiver) {
          if (prop === "accessMode") return () => "shared_sqlite";
          const value = Reflect.get(target, prop, receiver);
          return typeof value === "function" ? value.bind(target) : value;
        },
      })))
    : (work) => rawUseClient(async (client) => {
        if (refuseNextRead) {
          refuseNextRead = false;
          await client.getMind("missing-progress-owner");
        }
        const result = await work(client);
        if (firstRead) {
          firstRead = false;
          refuseNextRead = true;
        }
        return result;
      });
  const reviewRunner = session.review;
  const useClient: UseClient = Object.assign(rawRunner, reviewRunner ? { review: reviewRunner } : {});
  if (scenario === "refuse-memory-secondary" && reviewRunner) {
    useClient.review = (work) => reviewRunner(async (client) => work(new Proxy(client, {
      get(target, prop, receiver) {
        if (prop === "openMind") {
          return async (mindId: string) => {
            const handle = await client.openMind(mindId);
            return new Proxy(handle, {
              get(hTarget, hProp, hReceiver) {
                if (hProp === "updateRecord" || hProp === "deleteRecord") {
                  return async () => {
                    const err = new Error("read-only secondary") as Error & {
                      code: string;
                      details: Record<string, string>;
                    };
                    err.code = "INTERNAL_ERROR";
                    err.details = { reason: "READ_ONLY_SECONDARY", retry_class: "retryable" };
                    throw err;
                  };
                }
                const value = Reflect.get(hTarget, hProp, hReceiver);
                return typeof value === "function" ? value.bind(hTarget) : value;
              },
            });
          };
        }
        const value = Reflect.get(target, prop, receiver);
        return typeof value === "function" ? value.bind(target) : value;
      },
    })));
  }
  const pick: WindowHost["pick"] = async (source, identify) => {
    if (scenario === "harness-empty-pick") return { truncated: false, excluded: [], documents: [] };
    // The native picker is exercised separately. Both inputs here use the real local preview.
    const docs = midRun || finalCheck || scenario === "interrupt" || scenario === "final-refusal" || scenario === "close-refusal"
      ? [A, B] : [source === "folder" ? A : B];
    if (scenario === "delayed-fresh" && starts >= 2) {
      docs[0] = { path: "雪线记录.md", bytes: "十一月，北坡雪线降至营地。" };
    }
    const entries = docs.map(({ bytes, path }) => ({ path, data: new TextEncoder().encode(bytes) }));
    const preview = await previewFolder({
      async list() {
        return { truncated: false, entries: entries.map(({ path, data }) => ({
          name: path, path, kind: "file", bytes: data.length, reason: null,
        })) };
      },
      async read(name) {
        const entry = entries.find((entry) => entry.path === name);
        if (!entry) throw new Error("Unknown fixture file");
        return { name, bytes: entry.data };
      },
      close() { entries.length = 0; },
    }, identify);
    if (scenario === "harness-analyzed-pick") {
      return {
        ...preview,
        documents: preview.documents.map((doc) => ({ ...doc, present: true, analyzed: true, eligible: false })),
      };
    }
    return preview;
  };
  const HARNESS_PURE = {
    entry: "omp",
    tier: "pure_reasoning" as const,
    target: {
      tier: "pure_reasoning" as const,
      harness: "omp",
      host: "first.invalid",
      provider: DESTINATION.provider,
      id: DESTINATION.modelId,
      api: DESTINATION.api,
    },
    destination: DESTINATION,
  };
  const HARNESS_DEFAULT = {
    entry: "codex",
    tier: "structured_shot" as const,
    target: {
      tier: "structured_shot" as const,
      harness: "codex",
      model: null,
      permissionMode: "denyAll" as const,
    },
  };
  const HARNESS_LUNA = {
    entry: "codex",
    tier: "structured_shot" as const,
    target: {
      tier: "structured_shot" as const,
      harness: "codex",
      model: { provider: "openai", modelId: "gpt-6-luna" },
      permissionMode: "denyAll" as const,
    },
  };
  const HARNESS_PRIME = {
    entry: "prime-agent",
    tier: "pure_reasoning" as const,
    target: {
      tier: "pure_reasoning" as const,
      harness: "prime-agent",
      host: "first.invalid",
      provider: DESTINATION.provider,
      id: DESTINATION.modelId,
      api: DESTINATION.api,
    },
    destination: DESTINATION,
  };
  const HARNESS_UNKNOWN = {
    entry: "unknown-harness",
    tier: "pure_reasoning" as const,
    target: {
      tier: "pure_reasoning" as const,
      harness: "unknown-harness",
      host: "first.invalid",
      provider: DESTINATION.provider,
      id: DESTINATION.modelId,
      api: DESTINATION.api,
    },
    destination: DESTINATION,
  };
  const HARNESS_MULTI = { choices: [HARNESS_PURE, HARNESS_DEFAULT, HARNESS_LUNA] };
  const host: WindowHost = scenario === "production-host"
    ? createWindowHost({ cwd: "", pick, connect: async () => new ProductionHub(sent) })
    : {
    pick,
    async discover() {
      discoveries++;
      if (scenario === "harness-single") return { choices: [HARNESS_PURE] };
      if (scenario === "harness-prime") return { choices: [HARNESS_PRIME] };
      if (scenario === "harness-unknown") return { choices: [HARNESS_UNKNOWN] };
      if (scenario === "harness-multi" || scenario === "harness-empty-pick" || scenario === "harness-analyzed-pick") {
        return HARNESS_MULTI;
      }
      if (scenario === "harness-slow") {
        await releaseDiscovery.promise;
        return HARNESS_MULTI;
      }
      if (scenario === "harness-auth") return { choices: [], failure: "HOST_AUTH_UNAVAILABLE" };
      if (scenario === "harness-unavailable") return { choices: [], failure: "REFUSED /private/host?token=secret" };
      if (scenario === "harness-refresh") {
        return discoveries <= 1 ? { choices: [HARNESS_PURE] } : HARNESS_MULTI;
      }
      if (scenario === "harness-recover") {
        return discoveries <= 1 ? { choices: [], failure: "HOST_AUTH_UNAVAILABLE" } : HARNESS_MULTI;
      }
      if (scenario === "unknown" || (scenario === "lost" && discoveries > 2)) return null;
      if (scenario === "discovery-drift" && discoveries > 2) return discoveries === 3 ? moved : latest;
      if (scenario === "drift" && discoveries > 3) return moved;
      if (scenario === "blocked-change" && discoveries > 3) return latest;
      if (scenario === "overlap-change" && discoveries > 3) return moved;
      return DESTINATION;
    },
    ...(scenario?.startsWith("harness-") ? {
      async startTarget() {
        throw new Error("Selecting a harness is a preference and never starts a run");
      },
    } : {}),
    async start(target) {
      if (scenario === "discovery-drift" && target.baseUrl !== latest.baseUrl) {
        throw new Error("The latest discovery must win");
      }
      starts++;
      const first = starts === 1;
      if (scenario === "delayed" || (scenario === "delayed-fresh" && starts === 3)) await release.promise;
      if (first && (scenario === "overlap-failure" || scenario === "overlap-change")) {
        await release.promise;
        if (scenario === "overlap-change") throw new DestinationChanged("DESTINATION_CHANGED", "A moved");
        throw new Error("A did not start");
      }
      if ((scenario === "start-refusal" && first) || (scenario === "delayed-fresh" && starts === 3)) {
        throw new Error("The host could not start");
      }
      const worker = scriptedHost({
        prepared: () => scenario === "drift" ? moved : target,
        answer(frame) {
          const shape = shapeOf(frame);
          const payload = JSON.parse(frame.payload);
          if (shape === "access") {
            if (midRun && first && payload.document_head.includes("备忘")) {
              return scenario === "blocked-change"
                ? new DestinationChanged("DESTINATION_CHANGED", "Changed before write")
                : new HubRefusal("PRELUDE_MODEL_LIST_NOT_PINNED", "The replacement is ambiguous");
            }
            sent.push({ head: payload.document_head, note: payload.source_note ?? null });
            if (midRun) return '{"access":"none","anchors":[],"date_quote":null}';
          }
          if (midRun) return shape === "judgments" ? '{"judgments":[]}' : '{"decisions":[]}';
          const role = shape === "access" ? "access" : shape === "claims" ? "extractor" :
            shape === "judgments" ? "synthesis" : "reviewer";
          const judge = scenario !== "overlap-change" && scenario !== "overlap-failure";
          const reply = answer({ role, payload: frame.payload, documentId: payload.claims ? "document" : null }, judge);
          return JSON.stringify(reply.value);
        },
      });
      // Exercise hub refusal, streaming and reclaim handling on the second document only.
      let rpc: HubSession | undefined;
      return {
        prepare: () => worker.prepare(),
        prompt(frame, id, onWritten) {
          if (!first || !(finalCheck || scenario === "interrupt" || scenario === "final-refusal" ||
              scenario === "close-refusal") || shapeOf(frame) !== "access" ||
              !JSON.parse(frame.payload).document_head.includes("备忘")) return worker.prompt(frame, id);
          const payload = JSON.parse(frame.payload);
          let onFrame: ((frame: FrameView) => void) | null | undefined;
          const raw: RawSession = {
            async turn(_request: TurnRequestView) {
              if (scenario === "state-error" || scenario === "state-timeout") {
                commands.push("get_state");
                throw new Error(scenario === "state-error" ? "get_state failed" : "the frame timed out");
              }
              commands.push("get_state");
              commands.push("prompt");
              if (scenario === "write-error") throw new Error("private-write-error");
              sent.push({ head: payload.document_head, note: payload.source_note ?? null });
              onFrame?.({ kind: "status", seq: 1, message: "running" });
              throw new Error("the prompt did not answer");
            },
            async cancel() {},
            async close() {
              return {
                reason: "shutdown", leaderExit: "gone", treeExit: "gone", survivors: 0,
                abort: "not_requested", cleanup: "done", escalatedToKill: false, class: "reclaimed",
              };
            },
          };
          const streaming: RawSession = {
            turn: (request, frameListener) => {
              onFrame = frameListener;
              return raw.turn(request);
            },
            cancel: () => raw.cancel(),
            close: () => raw.close(),
          };
          rpc = new HubSession(streaming, "pure_reasoning");
          return rpc.turn(
            { prompt: frame.payload, outputSchema: frame.outputSchema, consent: target },
            undefined,
            onWritten,
          ).then((result) => ({
            text: result.text,
            delivery: result.delivery,
            stopReason: result.stopReason,
            frames: result.frames,
          }));
        },
        async close() {
          await rpc?.close();
          worker.close();
          if (first && scenario === "final-refusal") refuseNextRead = true;
          if (first && scenario === "close-refusal") throw new Error("The host failed after dispatch");
        },
      };
    },
  };
  mount(() => <MindWindow useClient={useClient} host={host} />);
}

void start();
