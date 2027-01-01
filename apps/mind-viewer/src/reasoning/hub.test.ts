// The harness boundary against the generated hub views and a fake raw session:
// discovery mapping, exact model catalogs, session contracts, streaming frames,
// refusal mapping, honest delivery and reclaim proof validation.
import { expect, test } from "nsh/test";
import { AgentsHub } from "agents-hub";
import type {
  CapabilitySupport,
  CapabilitySupportView,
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

import {
  DestinationChanged,
  HubRefusal,
  HubSession,
  closeHub,
  discoverHarnesses,
  harnessCatalog,
  harnessIcon,
  harnessIconOrFallback,
  harnessMeta,
  isPreflightRefusalCode,
  mapDiscovery,
  mapModelCatalog,
  openHub,
  openSession,
  parseRefusal,
  selectDestination,
  turnFailureCause,
  type HubLike,
  type RawSession,
  type ResolvedDestination,
  type SafeFrame,
} from "./hub";

const OMP: RuntimeView = { handle: `rt_${"a".repeat(32)}`, entry: "omp" };
const DESTINATION: ResolvedDestination = {
  provider: "loopback",
  modelId: "synthetic-model",
  api: "openai-completions",
  baseUrl: "http://127.0.0.1:43117/v1",
};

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

function support(level: CapabilitySupport = "supported"): CapabilitySupportView {
  return {
    streaming: level,
    cancel: level,
    permissionPolicy: level,
    mcpInjection: level,
    resume: level,
  };
}

function binding(overrides: Partial<ProfileBindingView> = {}): ProfileBindingView {
  return {
    binding: "pure_reasoning",
    profile: "pure_reasoning",
    status: "ready",
    reason: "none",
    driver: "omp_rpc",
    capabilities: {
      streaming: true,
      cancel: true,
      permissionPolicy: false,
      mcpInjection: false,
      resume: false,
    },
    supportsModelSelection: false,
    supportsModelProvider: false,
    supportsReasoningEffort: false,
    supportsServiceTier: false,
    support: support(),
    pureReasoningSupport: { zeroToolSeal: "supported", destinationAttestation: "supported" },
    structuredShotSupport: { outputSchema: "supported" },
    hostAuth: "ready",
    ...overrides,
  };
}

function discovery(overrides: Partial<DiscoveryView> = {}): DiscoveryView {
  return {
    runtimes: [OMP],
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
        profileBindings: [binding()],
        catalogAvailable: true,
        catalogSource: "omp_rpc_available_models",
        catalogTier: "catalog",
        catalogReason: null,
      },
    ],
    spellings: [{ spelling: "omp", entry: "omp" }],
    ...overrides,
  };
}

const CATALOG: ModelCatalogView = {
  providers: [
    providerView("loopback", [
      modelView("synthetic-model", { api: "openai-completions", baseUrl: DESTINATION.baseUrl }),
    ]),
  ],
  source: "omp_rpc_available_models",
  customizable: true,
  readonlyReason: null,
  harnessId: "omp",
  droppedCount: 0,
};

function refusalError(code: string, message = "refused", promptDispatched?: boolean): Error {
  return Object.assign(
    new Error(message),
    promptDispatched === undefined ? { code } : { code, promptDispatched },
  );
}

function proof(overrides: Partial<ReclaimProofView> = {}): ReclaimProofView {
  return {
    reason: "shutdown",
    leaderExit: "gone",
    treeExit: "gone",
    survivors: 0,
    abort: "not_requested",
    cleanup: "done",
    escalatedToKill: false,
    class: "reclaimed",
    ...overrides,
  };
}

class FakeRaw implements RawSession {
  requests: TurnRequestView[] = [];
  frames: FrameView[] = [];
  outcome: TurnOutcomeView = { stop: { reason: "end_turn" } };
  failure: unknown = null;
  cancelFailure: unknown = null;
  closeFailure: unknown = null;
  closeProof: unknown = proof();
  cancels = 0;
  closes = 0;

  async turn(
    request: TurnRequestView,
    onFrame?: ((frame: FrameView) => void) | null,
  ): Promise<TurnOutcomeView> {
    this.requests.push(request);
    for (const frame of this.frames) onFrame?.(frame);
    if (this.failure !== null) throw this.failure;
    return this.outcome;
  }

  async cancel(): Promise<void> {
    this.cancels += 1;
    if (this.cancelFailure !== null) throw this.cancelFailure;
  }

  async close(): Promise<ReclaimProofView> {
    this.closes += 1;
    if (this.closeFailure !== null) throw this.closeFailure;
    return this.closeProof as ReclaimProofView;
  }
}

class FakeHub implements HubLike {
  closed = 0;
  inspected: string[] = [];
  contracts: { runtime: RuntimeView; contract: ContractView }[] = [];

  constructor(
    private readonly view: DiscoveryView = discovery(),
    private readonly catalog: ModelCatalogView = CATALOG,
    private readonly raw: RawSession = new FakeRaw(),
    private readonly row: (profile: SessionProfileView) => ProfileBindingView = (profile) =>
      binding({ profile, binding: profile }),
  ) {}

  async discover(): Promise<DiscoveryView> {
    return this.view;
  }

  inspectProfile(runtime: RuntimeView, profile: SessionProfileView): ProfileBindingView {
    this.inspected.push(`${runtime.handle}:${profile}`);
    return this.row(profile);
  }

  async listModels(_runtime: RuntimeView): Promise<ModelCatalogView> {
    return this.catalog;
  }

  async openSession(runtime: RuntimeView, contract: ContractView): Promise<RawSession> {
    this.contracts.push({ runtime, contract });
    return this.raw;
  }

  async close(): Promise<void> {
    this.closed += 1;
  }
}

test("parseRefusal decodes stable kernel codes through AgentsHub", () => {
  expect(parseRefusal(refusalError("DESTINATION_CHANGED", "changed"))).toEqual({
    code: "DESTINATION_CHANGED",
    message: "changed",
    promptDispatched: false,
  });
  expect(parseRefusal(refusalError("UNTRUSTED_FILE", "untrusted"))).toEqual({
    code: "UNTRUSTED_FILE",
    message: "untrusted",
    promptDispatched: false,
  });
  expect(parseRefusal(refusalError("HOST_AUTH_UNAVAILABLE", "auth"))).toEqual({
    code: "HOST_AUTH_UNAVAILABLE",
    message: "auth",
    promptDispatched: false,
  });
  expect(parseRefusal(refusalError("TIMEOUT", "timed out", true))).toEqual({
    code: "TIMEOUT",
    message: "timed out",
    promptDispatched: true,
  });
  expect(parseRefusal(new Error("plain"))).toBeNull();
  expect(parseRefusal("not an error")).toBeNull();
});

test("openHub opens and closes the generated boundary", async () => {
  const hub = await openHub({ cwd: "" });
  expect(typeof hub.discover).toBe("function");
  await closeHub(hub);
});

test("discovery maps verified runtimes into candidates with capability rows", () => {
  const hub = new FakeHub();
  const mapped = mapDiscovery(discovery(), (runtime, profile) =>
    hub.inspectProfile(runtime, profile),
  );
  expect(mapped.candidates.length).toBe(1);
  const candidate = mapped.candidates[0];
  expect(candidate.runtime).toEqual(OMP);
  expect(candidate.harness).toBe("omp");
  expect(candidate.ready).toBe(true);
  expect(candidate.hostAuth).toBe("ready");
  expect(candidate.supportedProfiles).toEqual(["pure_reasoning"]);
  expect(candidate.pureReasoningSupport).toEqual({
    zeroToolSeal: "supported",
    destinationAttestation: "supported",
  });
  expect(candidate.supportsModelSelection).toBe(false);
  expect(candidate.catalogSource).toBe("omp_rpc_available_models");
  expect(candidate.catalogTier).toBe("catalog");
  expect(candidate.catalogReason).toBeNull();
  expect(candidate.bindings.length).toBe(1);
  expect(mapped.notInstalled).toEqual([]);
});

test("discovery preserves untrusted lists and maps structured-shot rows", () => {
  const claude: RuntimeView = { handle: `rt_${"b".repeat(32)}`, entry: "claude" };
  const view = discovery({
    runtimes: [claude],
    untrusted: ["omp"],
    adaptations: [
      {
        entry: "claude",
        status: "ready",
        reason: "none",
        supportedProfiles: ["structured_shot"],
        profileBindings: [],
        catalogAvailable: false,
        catalogSource: null,
        catalogTier: "unavailable",
        catalogReason: "no_recipe",
      },
    ],
  });
  const mapped = mapDiscovery(view, (_runtime, profile) =>
    binding({
      profile,
      binding: profile,
      supportsModelSelection: true,
      pureReasoningSupport: {
        zeroToolSeal: "protocol_unsupported",
        destinationAttestation: "protocol_unsupported",
      },
      structuredShotSupport: { outputSchema: "supported" },
      hostAuth: "unobserved",
    }),
  );
  expect(mapped.untrusted).toEqual(["omp"]);
  expect(mapped.candidates.length).toBe(1);
  expect(mapped.candidates[0].supportedProfiles).toEqual(["structured_shot"]);
  expect(mapped.candidates[0].supportsModelSelection).toBe(true);
  expect(mapped.candidates[0].structuredShotSupport.outputSchema).toBe("supported");
  expect(mapped.candidates[0].hostAuth).toBe("unobserved");
});

test("discoverHarnesses inspects every supported profile of each runtime", async () => {
  const hub = new FakeHub();
  const report = await discoverHarnesses(hub);
  expect(hub.inspected).toEqual([`${OMP.handle}:pure_reasoning`]);
  expect(report.candidates[0].harness).toBe("omp");
});

test("model catalogs map exact destinations and never guess a missing field", () => {
  const result = mapModelCatalog({
    providers: [
      providerView("loopback", [
        modelView("synthetic-model", { api: "openai-completions", baseUrl: DESTINATION.baseUrl }),
        modelView("other-model", { api: "openai-completions", baseUrl: DESTINATION.baseUrl }),
        modelView("partial-model", { api: "openai-completions" }),
        modelView("no-api", { baseUrl: DESTINATION.baseUrl }),
      ]),
    ],
    source: "omp_rpc_available_models",
    customizable: true,
    readonlyReason: null,
    harnessId: "omp",
    droppedCount: 0,
  });
  expect(result.choices.length).toBe(4);
  expect(result.choices[0].providerKind).toBe("real");
  // Two exact destinations are ambiguous: never silently take the first one.
  expect(selectDestination(result.choices)).toBeNull();
  expect(selectDestination([{ ...result.choices[0] }])).toEqual(DESTINATION);
  expect(
    selectDestination(result.choices, { provider: "loopback", modelId: "other-model" }),
  ).toEqual({ ...DESTINATION, modelId: "other-model" });
  expect(
    selectDestination(result.choices, { provider: "loopback", modelId: "missing-model" }),
  ).toBeNull();
  expect(
    selectDestination([{ ...result.choices[0] }], { provider: "loopback", modelId: "other-model" }),
  ).toBeNull();
  expect(selectDestination([{ ...result.choices[2] }])).toBeNull();
  expect(selectDestination([])).toBeNull();
});

test("HubSession streams text, reduces non-text frames and records accepted delivery", async () => {
  const raw = new FakeRaw();
  raw.frames = [
    { kind: "text", seq: 1, delta: '{"answer":' },
    { kind: "thought", seq: 2, delta: "private reasoning" },
    { kind: "plan", seq: 3, text: "private plan" },
    { kind: "tool_call", seq: 4, id: "call-1", name: "read", input: { path: "/Users/private" } },
    { kind: "tool_call_update", seq: 5, id: "call-1", output: "private output" },
    { kind: "status", seq: 6, message: "running" },
    { kind: "text", seq: 7, delta: '"ok"}' },
  ];
  const session = new HubSession(raw, "pure_reasoning");
  const seen: SafeFrame[] = [];
  let written = 0;
  const result = await session.turn(
    { prompt: '{"leg":"access"}', outputSchema: { type: "object" }, consent: DESTINATION },
    (frame) => seen.push(frame),
    () => {
      written += 1;
    },
  );
  expect(result.text).toBe('{"answer":"ok"}');
  expect(result.delivery).toBe("sent");
  expect(result.stopReason).toBe("end_turn");
  expect(result.frames.map((frame) => frame.kind)).toEqual([
    "text",
    "thought",
    "plan",
    "tool_call",
    "tool_call_update",
    "status",
    "text",
  ]);
  expect(result.frames[2]).toEqual({ kind: "plan", seq: 3 });
  expect(result.frames[3]).toEqual({ kind: "tool_call", seq: 4, name: "read" });
  expect(JSON.stringify(result.frames)).not.toContain("private");
  expect(JSON.stringify(seen)).not.toContain("private");
  expect(written).toBe(1);
  expect(session.delivery).toBe("sent");
  expect(raw.requests.length).toBe(1);
  const request = raw.requests[0];
  expect(request.profile).toBe("pure_reasoning");
  expect(request.consent).toEqual(DESTINATION);
  expect(request.prompt).toBe('{"leg":"access"}');
  expect(request.outputSchema).toEqual({ type: "object" });
  expect("instructions" in request).toBe(false);
});

test("HubSession forwards caller instructions for pure_reasoning and never for structured_shot", async () => {
  const pureRaw = new FakeRaw();
  const pure = new HubSession(pureRaw, "pure_reasoning");
  await pure.turn({
    prompt: '{"leg":"access"}',
    outputSchema: { type: "object" },
    consent: DESTINATION,
    instructions: "caller instructions",
  });
  expect(pureRaw.requests[0].instructions).toBe("caller instructions");

  const structuredRaw = new FakeRaw();
  const structured = new HubSession(structuredRaw, "structured_shot");
  await structured.turn({
    prompt: "fixed system prompt\n\n{}",
    outputSchema: { type: "object" },
    instructions: "must not be forwarded",
  });
  expect("instructions" in structuredRaw.requests[0]).toBe(false);
});

test("pre-write refusals are blocked and mapped by stable code", async () => {
  for (const [code, expected] of [
    ["DESTINATION_CHANGED", DestinationChanged],
    ["UPSTREAM_CHANGED", DestinationChanged],
    ["HOST_AUTH_UNAVAILABLE", HubRefusal],
    ["UNTRUSTED_FILE", HubRefusal],
  ] as [string, typeof HubRefusal][]) {
    const raw = new FakeRaw();
    raw.failure = refusalError(code, "refused");
    const session = new HubSession(raw, "pure_reasoning");
    let written = 0;
    let caught: unknown;
    try {
      await session.turn(
        { prompt: '{"a":1}', consent: DESTINATION },
        undefined,
        () => {
          written += 1;
        },
      );
    } catch (error) {
      caught = error;
    }
    expect(caught instanceof expected).toBe(true);
    expect(caught instanceof DestinationChanged).toBe(
      code === "DESTINATION_CHANGED" || code === "UPSTREAM_CHANGED",
    );
    expect((caught as HubRefusal).code).toBe(code);
    expect((caught as HubRefusal).delivery).toBe("blocked");
    expect(session.delivery).toBe("blocked");
    expect(written).toBe(0);
  }
});

test("a refusal after a streamed frame keeps delivery sent and notifies once", async () => {
  const raw = new FakeRaw();
  raw.frames = [{ kind: "status", seq: 1, message: "running" }];
  raw.failure = refusalError("TIMEOUT", "timed out");
  const session = new HubSession(raw, "pure_reasoning");
  let written = 0;
  let caught: unknown;
  try {
    await session.turn({ prompt: '{"a":1}', consent: DESTINATION }, undefined, () => {
      written += 1;
    });
  } catch (error) {
    caught = error;
  }
  expect(caught instanceof HubRefusal).toBe(true);
  expect((caught as HubRefusal).code).toBe("TIMEOUT");
  expect((caught as HubRefusal).delivery).toBe("sent");
  expect(session.delivery).toBe("sent");
  expect(written).toBe(1);
});

test("a refusal marked promptDispatched before any frame records delivery sent", async () => {
  const raw = new FakeRaw();
  raw.failure = refusalError("TIMEOUT", "timed out", true);
  const session = new HubSession(raw, "pure_reasoning");
  let written = 0;
  let caught: unknown;
  try {
    await session.turn({ prompt: '{"a":1}', consent: DESTINATION }, undefined, () => {
      written += 1;
    });
  } catch (error) {
    caught = error;
  }
  expect(caught instanceof HubRefusal).toBe(true);
  expect((caught as HubRefusal).code).toBe("TIMEOUT");
  expect((caught as HubRefusal).delivery).toBe("sent");
  expect(session.delivery).toBe("sent");
  expect(written).toBe(1);
});

test("a pure-reasoning turn refuses an incomplete consent before calling the hub", async () => {
  const raw = new FakeRaw();
  const session = new HubSession(raw, "pure_reasoning");
  let caught: unknown;
  try {
    await session.turn({ prompt: "{}", consent: { ...DESTINATION, baseUrl: "" } });
  } catch (error) {
    caught = error;
  }
  expect(caught instanceof HubRefusal).toBe(true);
  expect((caught as HubRefusal).code).toBe("CONSENT_MISSING");
  expect(raw.requests.length).toBe(0);
  expect(session.delivery).toBe("blocked");
});

test("a non-end-turn outcome is a failed turn after acceptance", async () => {
  const raw = new FakeRaw();
  raw.outcome = { stop: { reason: "cancelled" } };
  const session = new HubSession(raw, "pure_reasoning");
  let caught: unknown;
  try {
    await session.turn({ prompt: '{"a":1}', consent: DESTINATION });
  } catch (error) {
    caught = error;
  }
  expect(caught instanceof Error).toBe(true);
  expect(caught instanceof HubRefusal).toBe(false);
  expect(session.delivery).toBe("sent");
});

test("cancel forwards to the raw session and maps refusals", async () => {
  const raw = new FakeRaw();
  const session = new HubSession(raw, "pure_reasoning");
  await session.cancel();
  expect(raw.cancels).toBe(1);
  raw.cancelFailure = refusalError("TIMEOUT", "cancel timed out");
  let caught: unknown;
  try {
    await session.cancel();
  } catch (error) {
    caught = error;
  }
  expect(caught instanceof HubRefusal).toBe(true);
  expect((caught as HubRefusal).code).toBe("TIMEOUT");
});

test("cancel rejecting with promptDispatched records delivery sent", async () => {
  const raw = new FakeRaw();
  raw.cancelFailure = refusalError("TIMEOUT", "cancel timed out", true);
  const session = new HubSession(raw, "pure_reasoning");
  let caught: unknown;
  try {
    await session.cancel();
  } catch (error) {
    caught = error;
  }
  expect(caught instanceof HubRefusal).toBe(true);
  expect((caught as HubRefusal).code).toBe("TIMEOUT");
  expect((caught as HubRefusal).delivery).toBe("sent");
  expect(session.delivery).toBe("sent");
});

test("concurrent cancel with promptDispatched still fires onWritten once when turn ends cancelled", async () => {
  let finishTurn: ((outcome: TurnOutcomeView) => void) | null = null;
  const raw: RawSession = {
    async turn() {
      return new Promise<TurnOutcomeView>((resolve) => {
        finishTurn = resolve;
      });
    },
    async cancel() {
      throw refusalError("TIMEOUT", "cancel timed out", true);
    },
    async close() {
      return proof();
    },
  };
  const session = new HubSession(raw, "pure_reasoning");
  let written = 0;
  const turnPromise = session.turn(
    { prompt: '{"a":1}', consent: DESTINATION },
    undefined,
    () => {
      written += 1;
    },
  );
  let cancelCaught: unknown;
  try {
    await session.cancel();
  } catch (error) {
    cancelCaught = error;
  }
  expect(cancelCaught instanceof HubRefusal).toBe(true);
  expect((cancelCaught as HubRefusal).delivery).toBe("sent");
  expect(session.delivery).toBe("sent");
  expect(written).toBe(0);

  finishTurn!({ stop: { reason: "cancelled" } });
  let turnCaught: unknown;
  try {
    await turnPromise;
  } catch (error) {
    turnCaught = error;
  }
  expect(turnCaught instanceof Error).toBe(true);
  expect(turnCaught instanceof HubRefusal).toBe(false);
  expect(session.delivery).toBe("sent");
  expect(written).toBe(1);
});

test("concurrent cancel with promptDispatched fires onWritten once when turn throws a plain error", async () => {
  let failTurn: ((error: Error) => void) | null = null;
  const raw: RawSession = {
    async turn() {
      return new Promise<TurnOutcomeView>((_resolve, reject) => {
        failTurn = reject;
      });
    },
    async cancel() {
      throw refusalError("TIMEOUT", "cancel timed out", true);
    },
    async close() {
      return proof();
    },
  };
  const session = new HubSession(raw, "pure_reasoning");
  let written = 0;
  const turnPromise = session.turn(
    { prompt: '{"a":1}', consent: DESTINATION },
    undefined,
    () => {
      written += 1;
    },
  );
  try {
    await session.cancel();
  } catch {
    // Expected refusal with promptDispatched: true.
  }
  failTurn!(new Error("transport closed"));
  let turnCaught: unknown;
  try {
    await turnPromise;
  } catch (error) {
    turnCaught = error;
  }
  expect(turnCaught instanceof Error).toBe(true);
  expect(turnCaught instanceof HubRefusal).toBe(false);
  expect(session.delivery).toBe("sent");
  expect(written).toBe(1);
});

test("DestinationChanged marked promptDispatched preserves delivery sent and notifies once", async () => {
  const raw = new FakeRaw();
  raw.failure = refusalError("DESTINATION_CHANGED", "changed", true);
  const session = new HubSession(raw, "pure_reasoning");
  let written = 0;
  let caught: unknown;
  try {
    await session.turn({ prompt: '{"a":1}', consent: DESTINATION }, undefined, () => {
      written += 1;
    });
  } catch (error) {
    caught = error;
  }
  expect(caught instanceof DestinationChanged).toBe(true);
  expect((caught as DestinationChanged).code).toBe("DESTINATION_CHANGED");
  expect((caught as DestinationChanged).delivery).toBe("sent");
  expect(session.delivery).toBe("sent");
  expect(written).toBe(1);
});

test("close validates the reclaim proof and fails on survivors or a missing proof", async () => {
  const raw = new FakeRaw();
  const session = new HubSession(raw, "pure_reasoning");
  const first = await session.close();
  expect(first.survivors).toBe(0);
  await session.close();
  expect(raw.closes).toBe(1);

  const unspawned = new FakeRaw();
  unspawned.closeProof = proof({ leaderExit: "not_observed", cleanup: "not_needed", survivors: 0 });
  const unspawnedProof = await new HubSession(unspawned, "pure_reasoning").close();
  expect(unspawnedProof.cleanup).toBe("not_needed");
  expect(unspawnedProof.survivors).toBe(0);

  const survivors = new FakeRaw();
  survivors.closeProof = proof({ survivors: 2, class: "descendants_alive" });
  let caught: unknown;
  try {
    await new HubSession(survivors, "pure_reasoning").close();
  } catch (error) {
    caught = error;
  }
  expect(caught instanceof HubRefusal).toBe(true);
  expect((caught as HubRefusal).code).toBe("DESCENDANTS_ALIVE");

  const missing = new FakeRaw();
  missing.closeProof = undefined;
  caught = undefined;
  try {
    await new HubSession(missing, "pure_reasoning").close();
  } catch (error) {
    caught = error;
  }
  expect(caught instanceof HubRefusal).toBe(true);
  expect((caught as HubRefusal).code).toBe("RECLAIM_UNVERIFIED");

  const failing = new FakeRaw();
  failing.closeFailure = refusalError("HANDLE_CLOSED", "closed");
  caught = undefined;
  try {
    await new HubSession(failing, "pure_reasoning").close();
  } catch (error) {
    caught = error;
  }
  expect(caught instanceof HubRefusal).toBe(true);
  expect((caught as HubRefusal).code).toBe("HANDLE_CLOSED");
});

test("openSession always passes denyAll and a positive timeout", async () => {
  const hub = new FakeHub();
  await openSession(hub, OMP, { profile: "pure_reasoning", timeoutMs: 1234 });
  expect(hub.contracts.length).toBe(1);
  expect(hub.contracts[0].runtime).toEqual(OMP);
  expect(hub.contracts[0].contract).toEqual({
    profile: "pure_reasoning",
    permissionMode: "denyAll",
    timeoutMs: 1234,
  });
  for (const timeoutMs of [0, -1, 1.5, Number.NaN]) {
    let caught: unknown;
    try {
      await openSession(hub, OMP, { profile: "pure_reasoning", timeoutMs });
    } catch (error) {
      caught = error;
    }
    expect(caught instanceof HubRefusal).toBe(true);
  }
  expect(hub.contracts.length).toBe(1);
});

test("discovery defensively copies and sanitizes probeFailedReasons and untrustedReasons", () => {
  const probeFailedReasons: DiscoveryView["probeFailedReasons"] = [{ entry: "codex", reason: "probe_timeout" }];
  const untrustedReasons: DiscoveryView["untrustedReasons"] = [
    { entry: "omp", reason: "untrusted_executable", trustReason: "not_executable" },
    { entry: "claude", reason: "untrusted_executable" },
    { entry: "codex", reason: "untrusted_executable", trustReason: null },
  ];
  const view = discovery({
    runtimes: [],
    adaptations: [],
    probeFailed: ["codex"],
    probeFailedReasons,
    untrusted: ["omp", "claude", "codex"],
    untrustedReasons,
  });
  const mapped = mapDiscovery(view, (_runtime, profile) => binding({ profile }));
  expect(mapped.probeFailedReasons).toEqual([{ entry: "codex", reason: "probe_timeout" }]);
  expect(mapped.untrustedReasons).toEqual([
    { entry: "omp", reason: "untrusted_executable", trustReason: "not_executable" },
    { entry: "claude", reason: "untrusted_executable" },
    { entry: "codex", reason: "untrusted_executable" },
  ]);
  expect("trustReason" in mapped.untrustedReasons[1]).toBe(false);
  expect("trustReason" in mapped.untrustedReasons[2]).toBe(false);
  // Mutating the caller's discovery arrays or row objects must not affect the mapped snapshot.
  probeFailedReasons[0].entry = "mutated";
  probeFailedReasons.push({ entry: "extra", reason: "probe_exited" });
  untrustedReasons[0].entry = "mutated";
  untrustedReasons[0].trustReason = "unreadable";
  expect(mapped.probeFailedReasons).toEqual([{ entry: "codex", reason: "probe_timeout" }]);
  expect(mapped.untrustedReasons).toEqual([
    { entry: "omp", reason: "untrusted_executable", trustReason: "not_executable" },
    { entry: "claude", reason: "untrusted_executable" },
    { entry: "codex", reason: "untrusted_executable" },
  ]);

  // Unknown reasons collapse to safe fallback categories.
  const bad = discovery({
    runtimes: [],
    adaptations: [],
    probeFailed: ["codex"],
    probeFailedReasons: [{ entry: "codex", reason: "/Users/private?token=secret" as never }],
    untrusted: ["omp"],
    untrustedReasons: [{ entry: "omp", reason: "/Users/private?token=secret" as never }],
  });
  const sanitized = mapDiscovery(bad, (_runtime, profile) => binding({ profile }));
  expect(sanitized.probeFailedReasons).toEqual([{ entry: "codex", reason: "probe_failed" }]);
  expect(sanitized.untrustedReasons).toEqual([{ entry: "omp", reason: "untrusted_executable" }]);
  expect(JSON.stringify(sanitized)).not.toContain("private");
});

test("new actionable refusal codes are turn causes, not preflight refusals, and preserve promptDispatched honesty", async () => {
  const cases = [
    ["RATE_LIMITED", "rate_limited"],
    ["QUOTA_EXCEEDED", "quota_exceeded"],
    ["MODEL_NOT_FOUND", "model_not_found"],
    ["CONTEXT_OVERFLOW", "context_overflow"],
    ["PROTOCOL_ERROR", "protocol_error"],
  ] as const;

  for (const [code, expectedCause] of cases) {
    expect(isPreflightRefusalCode(code)).toBe(false);
    expect(turnFailureCause(code)).toBe(expectedCause);

    for (const dispatched of [false, true]) {
      const raw = new FakeRaw();
      raw.failure = refusalError(code, "private /Users/secret", dispatched);
      const session = new HubSession(raw, "pure_reasoning");
      let written = 0;
      let caught: unknown;
      try {
        await session.turn({ prompt: '{"a":1}', consent: DESTINATION }, undefined, () => {
          written += 1;
        });
      } catch (error) {
        caught = error;
      }
      expect(caught instanceof HubRefusal).toBe(true);
      expect((caught as HubRefusal).code).toBe(code);
      expect((caught as HubRefusal).delivery).toBe(dispatched ? "sent" : "blocked");
      expect(session.delivery).toBe(dispatched ? "sent" : "blocked");
      expect(written).toBe(dispatched ? 1 : 0);
    }
  }
});

test("preflight refusal table matches AgentsHub stage alignment for app-constructed refusals", () => {
  const preflightCodes = [
    "CONSENT_MISSING",
    "PRELUDE_STATE_MISSING",
    "SEAL_SYSTEM_PROMPT_NOT_EMPTY",
    "SEAL_TOOLS_NOT_EMPTY",
    "SEAL_HISTORY_NOT_EMPTY",
    "PRELUDE_MODEL_UNREADABLE",
    "PRELUDE_MODEL_LIST_NOT_PINNED",
    "HOST_AUTH_UNAVAILABLE",
    "UNTRUSTED_FILE",
    "NOT_INSTALLED",
    "PROBE_FAILED",
    "UNKNOWN_RUNTIME",
    "UNSUPPORTED",
    "CAPABILITY_UNPROVEN",
    "INVALID_INPUT",
    "SPAWN_FAILED",
    "HANDLE_CLOSED",
  ];
  expect(preflightCodes.length).toBe(17);
  for (const code of preflightCodes) expect(isPreflightRefusalCode(code)).toBe(true);
  for (const code of ["RATE_LIMITED", "QUOTA_EXCEEDED", "MODEL_NOT_FOUND", "CONTEXT_OVERFLOW", "PROTOCOL_ERROR"]) {
    expect(isPreflightRefusalCode(code)).toBe(false);
  }
  expect(AgentsHub.refusalStage(refusalError("PRELUDE_MODEL_UNREADABLE"))).toBe(null);
});

test("safeFrame strips tool_call_update metadata fields and plan text", async () => {
  const raw = new FakeRaw();
  raw.frames = [
    {
      kind: "tool_call_update",
      seq: 1,
      id: "call-1",
      output: "secret-output",
      status: "failed",
      isError: true,
      exitCode: 137,
      diff: "--- secret-diff",
    },
    { kind: "plan", seq: 2, text: "secret-plan-body" },
    { kind: "text", seq: 3, delta: '{"ok":true}' },
    { kind: "usage", seq: 4, usage: { inputTokens: 120, outputTokens: 45, costUsd: 0.0042 } },
  ];
  const session = new HubSession(raw, "pure_reasoning");
  const seen: SafeFrame[] = [];
  const result = await session.turn(
    { prompt: '{"a":1}', outputSchema: { type: "object" }, consent: DESTINATION },
    (frame) => seen.push(frame),
  );
  expect(result.frames).toEqual([
    { kind: "tool_call_update", seq: 1 },
    { kind: "plan", seq: 2 },
    { kind: "text", seq: 3, delta: '{"ok":true}' },
    { kind: "other", seq: 4 },
  ]);
  const serialized = JSON.stringify([result.frames, seen]);
  for (const leaked of [
    "secret-output",
    "secret-diff",
    "secret-plan-body",
    "status",
    "isError",
    "exitCode",
    "diff",
    "137",
    "inputTokens",
  ]) {
    expect(serialized).not.toContain(leaked);
  }
});

test("UsageView optional fields pass through cleanly and ReclaimProofView variants validate", async () => {
  const raw = new FakeRaw();
  const usage = {
    inputTokens: 120,
    outputTokens: 45,
    cacheReadTokens: 80,
    cacheWriteTokens: 20,
    reasoningTokens: 15,
    costUsd: 0.0042,
    contextWindowUsed: 165,
    contextWindowSize: 200_000,
  };
  raw.outcome = { stop: { reason: "end_turn" }, usage };
  raw.closeProof = proof({ abort: "requested", cleanup: "done", survivors: 0 });
  const session = new HubSession(raw, "pure_reasoning");
  const result = await session.turn({ prompt: '{"a":1}', consent: DESTINATION });
  expect(result.usage).toEqual(usage);
  const closed = await session.close();
  expect(closed.cleanup).toBe("done");
  expect(closed.abort).toBe("requested");
  expect(closed.survivors).toBe(0);

  const notNeeded = new FakeRaw();
  notNeeded.closeProof = proof({ abort: "not_requested", cleanup: "not_needed", survivors: 0 });
  const closedNotNeeded = await new HubSession(notNeeded, "pure_reasoning").close();
  expect(closedNotNeeded.cleanup).toBe("not_needed");
  expect(closedNotNeeded.abort).toBe("not_requested");
  expect(closedNotNeeded.survivors).toBe(0);
});

test("openSession fails closed on non-denyAll permission modes and exposes zero agentic options", async () => {
  const hub = new FakeHub();
  for (const mode of ["interactive", "allowAll", "default"]) {
    let caught: unknown;
    try {
      await openSession(hub, OMP, {
        profile: "pure_reasoning",
        permissionMode: mode as unknown as "denyAll",
      });
    } catch (error) {
      caught = error;
    }
    expect(caught instanceof HubRefusal).toBe(true);
    expect((caught as HubRefusal).code).toBe("INVALID_INPUT");
  }
  expect(hub.contracts.length).toBe(0);

  const session = await openSession(hub, OMP, { profile: "pure_reasoning", permissionMode: "denyAll" });
  const contract = hub.contracts[0].contract;
  for (const forbidden of ["sandboxPolicy", "maxTurns", "env", "resume", "mcpServers", "instructions"]) {
    expect(forbidden in contract).toBe(false);
  }
  for (const forbidden of ["resumeToken", "steer", "onApproval", "attachments"]) {
    expect(forbidden in session).toBe(false);
  }
});

test("static brand wrappers run without opening or discovering the hub", () => {
  const originalOpen = AgentsHub.open;
  const originalDiscover = AgentsHub.prototype.discover;
  let openCalls = 0;
  let discoverCalls = 0;
  AgentsHub.open = async () => {
    openCalls += 1;
    throw new Error("static brand API must not open the hub");
  };
  AgentsHub.prototype.discover = async () => {
    discoverCalls += 1;
    throw new Error("static brand API must not discover");
  };
  try {
    expect(harnessCatalog().length).toBeGreaterThan(0);
    expect(harnessMeta("codex")).not.toBeNull();
    expect(harnessIcon("codex")).not.toBeNull();
    expect(harnessIconOrFallback("no-such-harness", "Unknown Harness").kind).toBe("fallback");
    expect(openCalls).toBe(0);
    expect(discoverCalls).toBe(0);
  } finally {
    AgentsHub.open = originalOpen;
    AgentsHub.prototype.discover = originalDiscover;
  }
});

test("harnessCatalog returns a non-empty catalog with codex, claude and omp", () => {
  const catalog = harnessCatalog();
  expect(catalog.length).toBeGreaterThan(0);
  const ids = catalog.map((entry) => entry.id);
  expect(ids).toContain("codex");
  expect(ids).toContain("claude");
  expect(ids).toContain("omp");
});

test("harnessMeta returns codex presentation metadata and null for unknown ids", () => {
  const meta = harnessMeta("codex");
  expect(meta === null).toBe(false);
  if (meta === null) throw new Error("harnessMeta(codex) returned null");
  expect(meta.id).toBe("codex");
  expect(meta.shortName.length).toBeGreaterThan(0);
  expect(meta.vendor.length).toBeGreaterThan(0);
  expect(meta.accentColor.light.length).toBeGreaterThan(0);
  expect(typeof meta.loginHint).toBe("string");
  expect(typeof meta.installHint).toBe("string");
  expect((meta.loginHint ?? "").length).toBeGreaterThan(0);
  expect((meta.installHint ?? "").length).toBeGreaterThan(0);
  expect(typeof meta.hasOfficialIcon).toBe("boolean");
  expect(meta.hasOfficialIcon).toBe(true);
  expect(harnessMeta("claude-code")?.id).toBe("claude");
  expect(harnessMeta("no-such-harness")).toBeNull();
});

test("harnessIcon returns official codex paths and null for unknown ids", () => {
  const meta = harnessMeta("codex");
  expect(meta !== null && meta.hasOfficialIcon).toBe(true);
  const icon = harnessIcon("codex");
  expect(icon === null).toBe(false);
  if (icon === null) throw new Error("harnessIcon(codex) returned null");
  expect(icon.kind).toBe("official");
  expect(icon.viewBox.length).toBeGreaterThan(0);
  expect(icon.paths.length).toBeGreaterThan(0);
  expect(icon.paths.every((path) => path.d.length > 0)).toBe(true);
  expect(icon.svg.length).toBeGreaterThan(0);
  expect(harnessIcon("no-such-harness")).toBeNull();
});

test("harnessIconOrFallback returns a monogram fallback when no official icon exists", () => {
  const fallbackEntry = harnessCatalog().find((entry) => !entry.hasOfficialIcon);
  expect(fallbackEntry === undefined).toBe(false);
  if (fallbackEntry === undefined) throw new Error("catalog has no fallback harness");
  const fallback = harnessIconOrFallback(fallbackEntry.id);
  expect(fallback.kind).toBe("fallback");
  expect(fallback.paths.length).toBe(0);
  expect(typeof fallback.initials).toBe("string");
  expect((fallback.initials ?? "").length).toBeGreaterThan(0);

  const unknown = harnessIconOrFallback("no-such-harness", "Unknown Harness");
  expect(unknown.kind).toBe("fallback");
  expect(unknown.paths.length).toBe(0);
  expect(unknown.initials).toBe("UH");

  const omp = harnessIconOrFallback("omp", "oh-my-pi");
  expect(omp.kind).toBe("official");
  expect(omp.paths.length).toBeGreaterThan(0);
});

test("static brand wrappers return defensive copies", () => {
  const catalogBaseline = harnessCatalog();
  const catalog = harnessCatalog();
  const codexEntry = catalog.find((entry) => entry.id === "codex");
  if (codexEntry === undefined) throw new Error("codex entry missing");
  codexEntry.shortName = "MUTATED";
  codexEntry.aliases.push("mutated-alias");
  codexEntry.accentColor.light = "#000000";
  expect(harnessCatalog()).toEqual(catalogBaseline);

  const metaBaseline = harnessMeta("codex");
  const meta = harnessMeta("codex");
  if (metaBaseline === null || meta === null) throw new Error("codex metadata missing");
  meta.shortName = "MUTATED";
  meta.aliases.push("mutated-alias");
  meta.accentColor.light = "#000000";
  expect(harnessMeta("codex")).toEqual(metaBaseline);

  const iconBaseline = harnessIcon("codex");
  const icon = harnessIcon("codex");
  if (iconBaseline === null || icon === null) throw new Error("codex icon missing");
  if (icon.paths.length === 0) throw new Error("codex icon has no paths");
  icon.viewBox = "MUTATED";
  icon.svg = "MUTATED";
  icon.paths[0].d = "MUTATED";
  icon.paths.push({ d: "MUTATED", fillRule: "nonzero", stroke: false, strokeWidth: null });
  expect(harnessIcon("codex")).toEqual(iconBaseline);

  const fallbackBaseline = harnessIconOrFallback("no-such-harness", "Unknown Harness");
  const fallback = harnessIconOrFallback("no-such-harness", "Unknown Harness");
  fallback.viewBox = "MUTATED";
  fallback.initials = "MUTATED";
  fallback.paths.push({ d: "MUTATED", fillRule: "nonzero", stroke: false, strokeWidth: null });
  expect(harnessIconOrFallback("no-such-harness", "Unknown Harness")).toEqual(fallbackBaseline);
});
