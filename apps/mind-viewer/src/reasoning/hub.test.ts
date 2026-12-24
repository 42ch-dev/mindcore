// The harness boundary against the generated hub views and a fake raw session:
// discovery mapping, exact model catalogs, session contracts, streaming frames,
// refusal mapping, honest delivery and reclaim proof validation.
import { expect, test } from "nsh/test";
import type {
  CapabilitySupport,
  CapabilitySupportView,
  ContractView,
  DiscoveryView,
  FrameView,
  ModelCatalogView,
  ProfileBindingView,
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
  mapDiscovery,
  mapModelCatalog,
  openHub,
  openSession,
  parseRefusal,
  selectDestination,
  selectTier1Candidate,
  startHarnessHost,
  tier1Candidates,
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
    untrusted: [],
    adaptations: [
      {
        entry: "omp",
        status: "ready",
        reason: "none",
        supportedProfiles: ["pure_reasoning"],
        profileBindings: [binding()],
        catalogAvailable: true,
        catalogSource: "omp_rpc_available_models",
      },
    ],
    spellings: [{ spelling: "omp", entry: "omp" }],
    ...overrides,
  };
}

const CATALOG: ModelCatalogView = {
  providers: [
    {
      id: "loopback",
      models: [
        { modelId: "synthetic-model", api: "openai-completions", baseUrl: DESTINATION.baseUrl },
      ],
    },
  ],
  source: "omp_rpc_available_models",
  customizable: true,
  readonlyReason: null,
};

function refusalError(code: string, message = "refused"): Error {
  return Object.assign(new Error(message), { code });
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
  });
  expect(parseRefusal(refusalError("UNTRUSTED_FILE", "untrusted"))).toEqual({
    code: "UNTRUSTED_FILE",
    message: "untrusted",
  });
  expect(parseRefusal(refusalError("HOST_AUTH_UNAVAILABLE", "auth"))).toEqual({
    code: "HOST_AUTH_UNAVAILABLE",
    message: "auth",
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

test("selectTier1Candidate requires ready seal and attestation support and usable host auth", () => {
  const ready = mapDiscovery(discovery(), () => binding());
  expect(tier1Candidates(ready).length).toBe(1);
  expect(selectTier1Candidate(ready)?.harness).toBe("omp");

  for (const rows of [
    () =>
      binding({
        pureReasoningSupport: {
          zeroToolSeal: "protocol_unsupported",
          destinationAttestation: "protocol_unsupported",
        },
      }),
    () =>
      binding({
        pureReasoningSupport: { zeroToolSeal: "unobserved", destinationAttestation: "supported" },
      }),
    () => binding({ hostAuth: "unavailable" }),
  ]) {
    const mapped = mapDiscovery(discovery(), rows);
    expect(selectTier1Candidate(mapped)).toBeNull();
  }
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
      {
        id: "loopback",
        models: [
          { modelId: "synthetic-model", api: "openai-completions", baseUrl: DESTINATION.baseUrl },
          { modelId: "other-model", api: "openai-completions", baseUrl: DESTINATION.baseUrl },
          { modelId: "partial-model", api: "openai-completions" },
          { modelId: "no-api", baseUrl: DESTINATION.baseUrl },
        ],
      },
    ],
    source: "omp_rpc_available_models",
    customizable: true,
    readonlyReason: null,
  });
  expect(result.choices.length).toBe(4);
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
    { kind: "tool_call", seq: 3, id: "call-1", name: "read", input: { path: "/Users/private" } },
    { kind: "tool_call_update", seq: 4, id: "call-1", output: "private output" },
    { kind: "status", seq: 5, message: "running" },
    { kind: "text", seq: 6, delta: '"ok"}' },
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
    "tool_call",
    "tool_call_update",
    "status",
    "text",
  ]);
  expect(result.frames[2]).toEqual({ kind: "tool_call", seq: 3, name: "read" });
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

test("close validates the reclaim proof and fails on survivors or a missing proof", async () => {
  const raw = new FakeRaw();
  const session = new HubSession(raw, "pure_reasoning");
  const first = await session.close();
  expect(first.survivors).toBe(0);
  await session.close();
  expect(raw.closes).toBe(1);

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

test("the harness host prepares, streams a role turn and closes with reclaim proof", async () => {
  const raw = new FakeRaw();
  raw.frames = [{ kind: "text", seq: 1, delta: '{"ok":true}' }];
  const hub = new FakeHub(discovery(), CATALOG, raw);
  const host = await startHarnessHost(hub, { destination: DESTINATION, timeoutMs: 4321 });
  expect(host.harness).toBe("omp");
  expect(hub.contracts[0].contract.permissionMode).toBe("denyAll");
  expect(hub.contracts[0].contract.timeoutMs).toBe(4321);
  expect(await host.prepare()).toEqual(DESTINATION);
  const turn = await host.prompt({
    systemPrompt: "the library's fixed prompt",
    outputSchema: { type: "object" },
    payload: '{"leg":"access"}',
  });
  expect(turn.text).toBe('{"ok":true}');
  expect(turn.delivery).toBe("sent");
  expect(raw.requests[0].prompt).toBe('{"leg":"access"}');
  expect(raw.requests[0].consent).toEqual(DESTINATION);
  expect(raw.requests[0].instructions).toBe("the library's fixed prompt");
  await host.close();
  expect(raw.closes).toBe(1);
  expect(hub.closed).toBe(1);
  await host.close();
  expect(hub.closed).toBe(1);
});

test("the harness host fails closed when no trusted or authenticated harness is ready", async () => {
  let caught: unknown;
  const unavailableHub = new FakeHub(discovery(), CATALOG, new FakeRaw(), () =>
    binding({ hostAuth: "unavailable" }),
  );
  try {
    await startHarnessHost(unavailableHub, { destination: DESTINATION });
  } catch (error) {
    caught = error;
  }
  expect(caught instanceof HubRefusal).toBe(true);
  expect((caught as HubRefusal).code).toBe("HOST_AUTH_UNAVAILABLE");
  expect(unavailableHub.closed).toBe(1);

  const untrusted = new FakeHub(
    discovery({ runtimes: [], untrusted: ["omp"], adaptations: [] }),
    CATALOG,
    new FakeRaw(),
  );
  caught = undefined;
  try {
    await startHarnessHost(untrusted, { destination: DESTINATION });
  } catch (error) {
    caught = error;
  }
  expect(caught instanceof HubRefusal).toBe(true);
  expect((caught as HubRefusal).code).toBe("UNTRUSTED_FILE");
  expect(untrusted.closed).toBe(1);

  const missing = new FakeHub(
    discovery({ runtimes: [], notInstalled: ["omp"], adaptations: [] }),
    CATALOG,
    new FakeRaw(),
  );
  caught = undefined;
  try {
    await startHarnessHost(missing, { destination: DESTINATION });
  } catch (error) {
    caught = error;
  }
  expect(caught instanceof HubRefusal).toBe(true);
  expect((caught as HubRefusal).code).toBe("NOT_INSTALLED");

  const incomplete = new FakeHub();
  caught = undefined;
  try {
    await startHarnessHost(incomplete, { destination: { ...DESTINATION, api: "" } });
  } catch (error) {
    caught = error;
  }
  expect(caught instanceof HubRefusal).toBe(true);
  expect((caught as HubRefusal).code).toBe("CONSENT_MISSING");
  expect(incomplete.closed).toBe(1);
});
