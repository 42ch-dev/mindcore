// Tier selection, honest Tier 2 targets, strict schemas and the turn frame:
// Tier 1 is preferred only with seal and attestation; Tier 2 discloses the
// harness model honestly and never sets instructions or fabricates a host.
import { expect, test } from "nsh/test";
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

import {
  DestinationChanged,
  HubRefusal,
  mapDiscovery,
  type HarnessDiscovery,
  type HubLike,
  type RawSession,
  type ResolvedDestination,
} from "../reasoning/hub";
import {
  discoverTargets,
  openTierSessionHost,
  resolveTier,
  resolveTierTarget,
  selectTier,
  strictOutputSchema,
  structuredShotPrompt,
  structuredShotTarget,
  turnInputForTier,
} from "./tiers";

const OMP: RuntimeView = { handle: `rt_${"a".repeat(32)}`, entry: "omp" };
const CLAUDE: RuntimeView = { handle: `rt_${"b".repeat(32)}`, entry: "claude" };
const CODEX: RuntimeView = { handle: `rt_${"c".repeat(32)}`, entry: "codex" };

const DESTINATION: ResolvedDestination = {
  provider: "loopback",
  modelId: "synthetic-model",
  api: "openai-completions",
  baseUrl: "https://first.invalid/v1",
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

const ONE_EXACT: ModelCatalogView = {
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

const TWO_EXACT: ModelCatalogView = {
  providers: [
    providerView("loopback", [
      modelView("synthetic-model", { api: "openai-completions", baseUrl: DESTINATION.baseUrl }),
      modelView("other-model", { api: "openai-completions", baseUrl: "https://second.invalid/v1" }),
      modelView("partial-model", { api: "openai-completions" }),
    ]),
  ],
  source: "omp_rpc_available_models",
  customizable: true,
  readonlyReason: null,
  harnessId: "omp",
  droppedCount: 0,
};

const ONE_STRUCTURED: ModelCatalogView = {
  providers: [providerView("openai", [modelView("gpt-5-codex")])],
  source: "codex_model_list",
  customizable: false,
  readonlyReason: "runtime_managed_destination",
  harnessId: "codex",
  droppedCount: 0,
};

const TWO_STRUCTURED: ModelCatalogView = {
  providers: [
    providerView("openai", [modelView("gpt-5-codex"), modelView("gpt-5-mini")]),
    providerView("anthropic", [modelView("claude-sonnet")]),
  ],
  source: "codex_model_list",
  customizable: false,
  readonlyReason: "runtime_managed_destination",
  harnessId: "codex",
  droppedCount: 0,
};

const TWO_STRUCTURED_CUSTOMIZABLE: ModelCatalogView = {
  ...TWO_STRUCTURED,
  customizable: true,
  readonlyReason: null,
};

const ONE_STRUCTURED_CUSTOMIZABLE: ModelCatalogView = {
  ...ONE_STRUCTURED,
  customizable: true,
  readonlyReason: null,
};

const EMPTY_CATALOG: ModelCatalogView = {
  providers: [],
  source: "cli_recipe",
  customizable: false,
  readonlyReason: null,
  harnessId: "fixture",
  droppedCount: 0,
};

function binding(profile: SessionProfileView, overrides: Partial<ProfileBindingView> = {}): ProfileBindingView {
  return {
    binding: profile,
    profile,
    status: "ready",
    reason: "none",
    driver: "omp_rpc",
    capabilities: {
      streaming: true,
      cancel: true,
      permissionPolicy: true,
      mcpInjection: false,
      resume: false,
    },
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
    ...overrides,
  };
}

function mapped(
  runtime: RuntimeView,
  profiles: SessionProfileView[],
  overrides: Partial<ProfileBindingView> = {},
  extras: Partial<DiscoveryView> = {},
): HarnessDiscovery {
  const view: DiscoveryView = {
    runtimes: [runtime],
    notInstalled: [],
    probeFailed: [],
    probeFailedReasons: [],
    untrusted: [],
    untrustedReasons: [],
    adaptations: [
      {
        entry: runtime.entry,
        status: "ready",
        reason: "none",
        supportedProfiles: profiles,
        profileBindings: [],
        catalogAvailable: true,
        catalogSource: "omp_rpc_available_models",
        catalogTier: "catalog",
        catalogReason: null,
      },
    ],
    spellings: [{ spelling: runtime.entry, entry: runtime.entry }],
    ...extras,
  };
  return mapDiscovery(view, (_runtime, profile) =>
    binding(profile, { binding: `${runtime.entry}:${profile}`, ...overrides }));
}

function emptyDiscovery(extras: Partial<DiscoveryView> = {}): HarnessDiscovery {
  return mapDiscovery(
    {
      runtimes: [],
      notInstalled: [],
      probeFailed: [],
      probeFailedReasons: [],
      untrusted: [],
      untrustedReasons: [],
      adaptations: [],
      spellings: [],
      ...extras,
    },
    (_runtime, profile) => binding(profile),
  );
}

class FakeRaw implements RawSession {
  requests: TurnRequestView[] = [];
  closes = 0;
  cancels = 0;

  async turn(
    request: TurnRequestView,
    onFrame?: ((frame: FrameView) => void) | null,
  ): Promise<TurnOutcomeView> {
    this.requests.push(request);
    onFrame?.({ kind: "text", seq: 1, delta: '{"answer":"x"}' });
    return { stop: { reason: "end_turn" } };
  }

  async cancel(): Promise<void> {
    this.cancels += 1;
  }

  async close(): Promise<ReclaimProofView> {
    this.closes += 1;
    return {
      reason: "shutdown",
      leaderExit: "gone",
      treeExit: "gone",
      survivors: 0,
      abort: "not_requested",
      cleanup: "done",
      escalatedToKill: false,
      class: "reclaimed",
    };
  }
}

class FakeHub implements HubLike {
  contracts: { runtime: RuntimeView; contract: ContractView }[] = [];
  closed = 0;

  constructor(
    private readonly catalogs: Record<string, ModelCatalogView | Error> = {},
    private readonly raw: RawSession = new FakeRaw(),
  ) {}

  async discover(): Promise<DiscoveryView> {
    throw new Error("discovery is not used by these cases");
  }

  inspectProfile(_runtime: RuntimeView, profile: SessionProfileView): ProfileBindingView {
    return binding(profile);
  }

  async listModels(runtime: RuntimeView): Promise<ModelCatalogView> {
    const catalog = this.catalogs[runtime.entry];
    if (catalog instanceof Error) throw catalog;
    return catalog ?? EMPTY_CATALOG;
  }

  async openSession(runtime: RuntimeView, contract: ContractView): Promise<RawSession> {
    this.contracts.push({ runtime, contract });
    return this.raw;
  }

  async close(): Promise<void> {
    this.closed += 1;
  }
}

function withDiscovery(
  hub: FakeHub,
  entries: { runtime: RuntimeView; profiles: SessionProfileView[] }[],
  extras: Partial<DiscoveryView> = {},
): FakeHub {
  const view: DiscoveryView = {
    runtimes: entries.map((entry) => entry.runtime),
    notInstalled: [],
    probeFailed: [],
    probeFailedReasons: [],
    untrusted: [],
    untrustedReasons: [],
    adaptations: entries.map((entry) => ({
      entry: entry.runtime.entry,
      status: "ready",
      reason: "none",
      supportedProfiles: entry.profiles,
      profileBindings: [],
      catalogAvailable: true,
      catalogSource: "omp_rpc_available_models",
      catalogTier: "catalog",
      catalogReason: null,
    })),
    spellings: entries.map((entry) => ({ spelling: entry.runtime.entry, entry: entry.runtime.entry })),
    ...extras,
  };
  hub.discover = async () => view;
  return hub;
}

test("selectTier prefers Tier 1 with seal, destination attestation and one exact model", async () => {
  const report = mapped(OMP, ["pure_reasoning"]);
  const choice = await selectTier(new FakeHub({ omp: ONE_EXACT }), report);
  expect(choice.kind).toBe("selected");
  if (choice.kind !== "selected" || choice.plan.tier !== "pure_reasoning") return;
  expect(choice.plan.candidate.harness).toBe("omp");
  expect(choice.plan.destination).toEqual(DESTINATION);
  expect(choice.plan.target).toEqual({
    tier: "pure_reasoning",
    harness: "omp",
    host: "first.invalid",
    provider: "loopback",
    id: "synthetic-model",
    api: "openai-completions",
  });
  expect(choice.plan.catalog.choices.length).toBe(1);
});

test("Tier 2 is selected only when Tier 1 is unproven or explicitly chosen", async () => {
  const both = mapped(CLAUDE, ["pure_reasoning", "structured_shot"], {
    pureReasoningSupport: {
      zeroToolSeal: "protocol_unsupported",
      destinationAttestation: "protocol_unsupported",
    },
  });
  const hub = new FakeHub({ claude: ONE_STRUCTURED_CUSTOMIZABLE });
  const fallback = await selectTier(hub, both);
  expect(fallback.kind).toBe("selected");
  if (fallback.kind === "selected" && fallback.plan.tier === "structured_shot") {
    expect(fallback.plan.target).toEqual({
      tier: "structured_shot",
      harness: "claude",
      model: { provider: "openai", modelId: "gpt-5-codex" },
      permissionMode: "denyAll",
    });
    expect("host" in fallback.plan.target).toBe(false);
    expect("baseUrl" in fallback.plan.target).toBe(false);
  } else {
    throw new Error("expected a Tier 2 plan");
  }

  const explicitTier1 = await selectTier(hub, both, { tier: "pure_reasoning" });
  expect(explicitTier1).toEqual({
    kind: "refused",
    code: "CAPABILITY_UNPROVEN",
    message: "the pure-reasoning seal or destination attestation is not supported",
  });

  const selectedTier2 = await selectTier(
    new FakeHub({ claude: ONE_STRUCTURED }),
    mapped(CLAUDE, ["pure_reasoning", "structured_shot"]),
    { tier: "structured_shot" },
  );
  expect(selectedTier2.kind).toBe("selected");
  if (selectedTier2.kind === "selected") expect(selectedTier2.plan.tier).toBe("structured_shot");
});

test("selection fails closed for unproven capabilites, missing profiles and unavailable auth", async () => {
  const sealMissing = mapped(OMP, ["pure_reasoning"], {
    pureReasoningSupport: { zeroToolSeal: "protocol_unsupported", destinationAttestation: "supported" },
  });
  expect(await selectTier(new FakeHub({ omp: ONE_EXACT }), sealMissing)).toEqual({
    kind: "refused",
    code: "CAPABILITY_UNPROVEN",
    message: "the pure-reasoning seal or destination attestation is not supported",
  });

  const attestationMissing = mapped(OMP, ["pure_reasoning"], {
    pureReasoningSupport: { zeroToolSeal: "supported", destinationAttestation: "unobserved" },
  });
  expect((await selectTier(new FakeHub({ omp: ONE_EXACT }), attestationMissing)).kind).toBe("refused");

  const structuredUnproven = mapped(CODEX, ["structured_shot"], {
    structuredShotSupport: { outputSchema: "unobserved" },
  });
  expect(await selectTier(new FakeHub({ codex: ONE_STRUCTURED }), structuredUnproven, { tier: "structured_shot" })).toEqual({
    kind: "refused",
    code: "CAPABILITY_UNPROVEN",
    message: "the structured-shot output schema support is not proven",
  });

  const unsupported = mapped(CLAUDE, ["structured_shot"]);
  expect(await selectTier(new FakeHub({ claude: ONE_STRUCTURED }), unsupported, { tier: "pure_reasoning" })).toEqual({
    kind: "refused",
    code: "UNSUPPORTED",
    message: "the pure_reasoning profile is not ready on claude",
  });

  const noAuth = mapped(CLAUDE, ["structured_shot"], { hostAuth: "unavailable" });
  expect(await selectTier(new FakeHub({ claude: ONE_STRUCTURED }), noAuth)).toEqual({
    kind: "refused",
    code: "HOST_AUTH_UNAVAILABLE",
    message: "the harness host authentication is unavailable",
  });

  expect(await selectTier(new FakeHub(), emptyDiscovery({ untrusted: ["omp"] }))).toEqual({
    kind: "refused",
    code: "UNTRUSTED_FILE",
    message: "a discovered harness file is not trusted",
  });
  expect(await selectTier(new FakeHub(), emptyDiscovery({ notInstalled: ["codex"] }))).toEqual({
    kind: "refused",
    code: "NOT_INSTALLED",
    message: "no usable harness is installed",
  });
  expect(await selectTier(new FakeHub(), emptyDiscovery())).toEqual({
    kind: "refused",
    code: "UNSUPPORTED",
    message: "no ready harness supports the requested tier",
  });
});

test("multi-model catalogs auto-select one exact model and expose ambiguity to the picker", async () => {
  const report = mapped(OMP, ["pure_reasoning"]);
  const hub = new FakeHub({ omp: TWO_EXACT });
  const ambiguous = await selectTier(hub, report);
  expect(ambiguous.kind).toBe("needs_model");
  if (ambiguous.kind === "needs_model") {
    expect(ambiguous.tier).toBe("pure_reasoning");
    expect(ambiguous.harness).toBe("omp");
    expect(ambiguous.choices.map((choice) => choice.modelId)).toEqual(["synthetic-model", "other-model"]);
  }

  const chosen = await selectTier(hub, report, { preferred: { provider: "loopback", modelId: "other-model" } });
  expect(chosen.kind).toBe("selected");
  if (chosen.kind === "selected" && chosen.plan.tier === "pure_reasoning") {
    expect(chosen.plan.destination).toEqual({
      provider: "loopback",
      modelId: "other-model",
      api: "openai-completions",
      baseUrl: "https://second.invalid/v1",
    });
  }
  expect(await selectTier(hub, report, { preferred: { provider: "loopback", modelId: "missing" } })).toEqual({
    kind: "refused",
    code: "UNKNOWN_MODEL",
    message: "the selected model has no exact destination in the catalog",
  });
  // One exact destination remains auto-selectable even when a partial row exists.
  const partial = await selectTier(
    new FakeHub({
      omp: {
        providers: [providerView("loopback", [
          modelView("synthetic-model", { api: "openai-completions", baseUrl: DESTINATION.baseUrl }),
          modelView("partial", { api: "openai-completions" }),
        ])],
        source: "omp_rpc_available_models",
        customizable: true,
        readonlyReason: null,
        harnessId: "omp",
        droppedCount: 0,
      },
    }),
    report,
  );
  expect(partial.kind).toBe("selected");
});

test("Tier 2 read-only catalogs expose selectable models and only non-selecting bindings refuse overrides", async () => {
  const report = mapped(CODEX, ["structured_shot"]);
  const hub = new FakeHub({ codex: TWO_STRUCTURED });
  const defaultChoice = await selectTier(hub, report);
  expect(defaultChoice.kind).toBe("selected");
  if (defaultChoice.kind === "selected" && defaultChoice.plan.tier === "structured_shot") {
    expect(defaultChoice.plan.model).toBeNull();
    expect(defaultChoice.plan.target.model).toBeNull();
    expect(defaultChoice.plan.catalog?.choices.length).toBe(3);
  }
  const picked = await selectTier(hub, report, {
    tier: "structured_shot",
    preferred: { provider: "openai", modelId: "gpt-5-mini" },
  });
  expect(picked.kind).toBe("selected");
  if (picked.kind === "selected" && picked.plan.tier === "structured_shot") {
    expect(picked.plan.model).toEqual({ provider: "openai", modelId: "gpt-5-mini", api: null, baseUrl: null, providerKind: "real" });
    expect(picked.plan.target.model).toEqual({ provider: "openai", modelId: "gpt-5-mini" });
  }
  expect(await selectTier(hub, report, {
    tier: "structured_shot",
    preferred: { provider: "openai", modelId: "missing" },
  })).toEqual({
    kind: "refused",
    code: "UNKNOWN_MODEL",
    message: "the selected model is not in the harness catalog",
  });

  // A one-model catalog still auto-selects that exact model when selection is supported.
  const single = await selectTier(new FakeHub({ codex: ONE_STRUCTURED }), report);
  expect(single.kind).toBe("selected");
  if (single.kind === "selected" && single.plan.tier === "structured_shot") {
    expect(single.plan.model).toEqual({ provider: "openai", modelId: "gpt-5-codex", api: null, baseUrl: null, providerKind: "real" });
    expect(single.plan.target.model).toEqual({ provider: "openai", modelId: "gpt-5-codex" });
  }
  const noSelection = mapped(CODEX, ["structured_shot"], { supportsModelSelection: false });
  expect(await selectTier(new FakeHub({ codex: TWO_STRUCTURED_CUSTOMIZABLE }), noSelection, {
    tier: "structured_shot",
    preferred: { provider: "openai", modelId: "gpt-5-mini" },
  })).toEqual({
    kind: "refused",
    code: "UNSUPPORTED",
    message: "the harness catalog does not allow model selection",
  });
  const uncatalogued = await selectTier(new FakeHub({ codex: EMPTY_CATALOG }), report);
  expect(uncatalogued.kind).toBe("selected");
  if (uncatalogued.kind === "selected" && uncatalogued.plan.tier === "structured_shot") {
    expect(uncatalogued.plan.model).toBeNull();
    expect(uncatalogued.plan.target.model).toBeNull();
  }
});

test("a read-only codex catalog exposes gpt-6-luna in the picker and allows selecting it", async () => {
  const report = mapped(CODEX, ["structured_shot"]);
  const readOnlyCodex: ModelCatalogView = {
    providers: [providerView("openai", [modelView("gpt-6-luna"), modelView("gpt-5-codex")])],
    source: "codex_model_list",
    customizable: false,
    readonlyReason: "runtime_managed_destination",
    harnessId: "codex",
    droppedCount: 0,
  };
  const hub = withDiscovery(new FakeHub({ codex: readOnlyCodex }), [
    { runtime: CODEX, profiles: ["structured_shot"] },
  ]);
  const picked = await selectTier(hub, report, {
    tier: "structured_shot",
    preferred: { provider: "openai", modelId: "gpt-6-luna" },
  });
  expect(picked.kind).toBe("selected");
  if (picked.kind === "selected" && picked.plan.tier === "structured_shot") {
    expect(picked.plan.model?.modelId).toBe("gpt-6-luna");
    expect(picked.plan.target.model).toEqual({ provider: "openai", modelId: "gpt-6-luna" });
  }

  const found = await discoverTargets(hub);
  expect(found.targets.map((target) => target.target.tier === "structured_shot"
    ? target.target.model?.modelId ?? "default"
    : "pure")).toEqual(["default", "gpt-6-luna", "gpt-5-codex"]);
});

test("a non-provider binding omits provider from ContractView.model while a provider binding includes it", async () => {
  const readOnlyCodex: ModelCatalogView = {
    providers: [providerView("openai", [modelView("gpt-6-luna"), modelView("gpt-5-codex")])],
    source: "codex_model_list",
    customizable: false,
    readonlyReason: "runtime_managed_destination",
    harnessId: "codex",
    droppedCount: 0,
  };
  for (const supportsModelProvider of [false, true]) {
    const hub = new FakeHub({ codex: readOnlyCodex });
    const report = mapped(CODEX, ["structured_shot"], { supportsModelProvider });
    const choice = await selectTier(hub, report, {
      tier: "structured_shot",
      preferred: { provider: "openai", modelId: "gpt-6-luna" },
    });
    if (choice.kind !== "selected" || choice.plan.tier !== "structured_shot") {
      throw new Error("expected a structured-shot plan");
    }
    const host = await openTierSessionHost(hub, choice.plan);
    expect(hub.contracts[0].contract.model).toEqual(
      supportsModelProvider
        ? { provider: "openai", modelId: "gpt-6-luna" }
        : { modelId: "gpt-6-luna" },
    );
    if (!supportsModelProvider) expect("provider" in (hub.contracts[0].contract.model ?? {})).toBe(false);
    await host.close();
  }
});

test("a host-managed catalog omits provider from the Tier 2 contract", async () => {
  const hostManaged: ModelCatalogView = {
    providers: [providerView(
      "host_managed",
      [modelView("account-model")],
      { kind: "host_managed", canEdit: false },
    )],
    source: "cli_recipe",
    customizable: false,
    readonlyReason: "host_managed_destination",
    harnessId: "codex",
    droppedCount: 0,
  };
  const hub = new FakeHub({ codex: hostManaged });
  const report = mapped(CODEX, ["structured_shot"], { supportsModelProvider: true });
  const choice = await selectTier(hub, report, {
    tier: "structured_shot",
    preferred: { provider: "host_managed", modelId: "account-model" },
  });
  expect(choice.kind).toBe("selected");
  if (choice.kind !== "selected" || choice.plan.tier !== "structured_shot") return;
  expect(choice.plan.model?.providerKind).toBe("host_managed");
  await openTierSessionHost(hub, choice.plan);
  expect(hub.contracts[0].contract.model).toEqual({ modelId: "account-model" });
});

test("a host-managed provider never supplies an exact Tier 1 destination", async () => {
  const hostManaged: ModelCatalogView = {
    providers: [providerView(
      "host_managed",
      [modelView("account-model", { api: "openai-completions", baseUrl: DESTINATION.baseUrl })],
      { kind: "host_managed", canEdit: false },
    )],
    source: "cli_recipe",
    customizable: false,
    readonlyReason: "host_managed_destination",
    harnessId: "omp",
    droppedCount: 0,
  };
  expect(await selectTier(new FakeHub({ omp: hostManaged }), mapped(OMP, ["pure_reasoning"]))).toEqual({
    kind: "refused",
    code: "CAPABILITY_UNPROVEN",
    message: "the harness catalog names no exact destination",
  });
});

test("Tier 2 selectable catalogs auto-select one model and expose exact overrides only when allowed", async () => {
  const report = mapped(CODEX, ["structured_shot"]);
  const hub = new FakeHub({ codex: TWO_STRUCTURED_CUSTOMIZABLE });
  const defaultChoice = await selectTier(hub, report);
  expect(defaultChoice.kind).toBe("selected");
  if (defaultChoice.kind === "selected" && defaultChoice.plan.tier === "structured_shot") {
    expect(defaultChoice.plan.model).toBeNull();
    expect(defaultChoice.plan.target.model).toBeNull();
  }
  const picked = await selectTier(hub, report, { preferred: { provider: "openai", modelId: "gpt-5-mini" } });
  expect(picked.kind).toBe("selected");
  if (picked.kind === "selected" && picked.plan.tier === "structured_shot") {
    expect(picked.plan.model?.provider).toBe("openai");
    expect(picked.plan.model?.modelId).toBe("gpt-5-mini");
    expect(picked.plan.target.model).toEqual({ provider: "openai", modelId: "gpt-5-mini" });
  }
  expect(await selectTier(hub, report, { preferred: { provider: "openai", modelId: "missing" } })).toEqual({
    kind: "refused",
    code: "UNKNOWN_MODEL",
    message: "the selected model is not in the harness catalog",
  });

  const single = await selectTier(new FakeHub({ codex: ONE_STRUCTURED_CUSTOMIZABLE }), report);
  expect(single.kind).toBe("selected");
  if (single.kind === "selected" && single.plan.tier === "structured_shot") {
    expect(single.plan.model?.modelId).toBe("gpt-5-codex");
    expect(single.plan.target.model).toEqual({ provider: "openai", modelId: "gpt-5-codex" });
  }
});

test("catalog refusals are mapped and never guessed past", async () => {
  const report = mapped(OMP, ["pure_reasoning"]);
  const hub = new FakeHub({ omp: new HubRefusal("HOST_AUTH_UNAVAILABLE", "private path") });
  expect(await selectTier(hub, report)).toEqual({
    kind: "refused",
    code: "HOST_AUTH_UNAVAILABLE",
    message: "the harness catalog could not be read",
  });
  const unreadable = new FakeHub({ omp: new Error("private path") });
  expect(await selectTier(unreadable, report)).toEqual({
    kind: "refused",
    code: "CAPABILITY_UNPROVEN",
    message: "the model catalog could not be read",
  });
});

test("structured-shot targets reject fabricated endpoints and non-denyAll modes", () => {
  expect(structuredShotTarget({
    tier: "structured_shot",
    harness: "codex",
    model: null,
    permissionMode: "denyAll",
  })).toEqual({
    tier: "structured_shot",
    harness: "codex",
    model: null,
    permissionMode: "denyAll",
  });
  for (const invalid of [
    { tier: "structured_shot", harness: "", model: null, permissionMode: "denyAll" },
    { tier: "structured_shot", harness: "codex", model: null, permissionMode: "allowAll" },
    { tier: "structured_shot", harness: "codex", model: null, permissionMode: "denyAll", host: "first.invalid" },
    { tier: "structured_shot", harness: "codex", model: null, permissionMode: "denyAll", baseUrl: "https://first.invalid/v1" },
    { tier: "structured_shot", harness: "codex", model: { provider: "openai", modelId: "" }, permissionMode: "denyAll" },
    { tier: "structured_shot", harness: "codex", model: { provider: "openai", modelId: "gpt-5-codex", baseUrl: "https://first.invalid/v1" }, permissionMode: "denyAll" },
  ]) {
    expect(structuredShotTarget(invalid)).toBeNull();
  }
});

test("strict output schemas are closed, fully required and free of unions, refs and const", () => {
  const strict = {
    type: "object",
    properties: {
      decisions: {
        type: "array",
        items: {
          type: "object",
          properties: {
            action: { type: "string", enum: ["accept", "reject", "revise"] },
            content: {
              type: ["object", "null"],
              properties: { text: { type: "string", minLength: 1 } },
              required: ["text"],
              additionalProperties: false,
            },
          },
          required: ["action", "content"],
          additionalProperties: false,
        },
      },
    },
    required: ["decisions"],
    additionalProperties: false,
  };
  expect(strictOutputSchema(strict)).toBe(true);
  const loosers = [
    { type: "object", properties: { answer: { type: "string" } }, required: ["answer"] },
    { type: "object", properties: { answer: { type: "string" } }, required: [], additionalProperties: false },
    { type: "object", properties: { answer: { type: "string" } }, additionalProperties: false },
    { type: "object", properties: { answer: { oneOf: [{ type: "string" }] } }, required: ["answer"], additionalProperties: false },
    { type: "object", properties: { answer: { anyOf: [{ type: "string" }, { type: "null" }] } }, required: ["answer"], additionalProperties: false },
    { type: "object", properties: { answer: { anyOf: [{ oneOf: [{ type: "string" }] }] } }, required: ["answer"], additionalProperties: false },
    { type: "object", properties: { answer: { allOf: [{ type: "object" }] } }, required: ["answer"], additionalProperties: false },
    { type: "object", properties: { answer: { $ref: "#/definitions/answer" } }, required: ["answer"], additionalProperties: false },
    { type: "object", properties: { answer: { const: "x" } }, required: ["answer"], additionalProperties: false },
    { type: "array", items: { type: "string" } },
    { type: "string" },
    "not a schema",
  ];
  for (const schema of loosers) expect(strictOutputSchema(schema)).toBe(false);
});

test("turn input passes instructions only for pure_reasoning and never for structured_shot", () => {
  const frame = {
    systemPrompt: "the library's fixed prompt",
    outputSchema: { type: "object" },
    payload: '{"leg":"access"}',
  };
  const structured = turnInputForTier("structured_shot", frame);
  expect(structured).toEqual({
    prompt: "the library's fixed prompt\n\n{\"leg\":\"access\"}",
    outputSchema: frame.outputSchema,
  });
  expect("instructions" in structured).toBe(false);
  expect("consent" in structured).toBe(false);
  expect(structuredShotPrompt(frame)).toBe("the library's fixed prompt\n\n{\"leg\":\"access\"}");

  const pure = turnInputForTier("pure_reasoning", frame, DESTINATION);
  expect(pure).toEqual({
    instructions: frame.systemPrompt,
    prompt: frame.payload,
    outputSchema: frame.outputSchema,
    consent: DESTINATION,
  });
  expect(() => turnInputForTier("pure_reasoning", frame)).toThrow(HubRefusal);
});

test("openTierSessionHost opens denyAll sessions, frames both tiers and never sets instructions", async () => {
  const structuredPlan = await selectTier(
    new FakeHub({ codex: ONE_STRUCTURED_CUSTOMIZABLE }),
    mapped(CODEX, ["structured_shot"]),
  );
  if (structuredPlan.kind !== "selected" || structuredPlan.plan.tier !== "structured_shot") {
    throw new Error("expected a structured-shot plan");
  }
  const raw = new FakeRaw();
  const hub = new FakeHub({ codex: ONE_STRUCTURED_CUSTOMIZABLE }, raw);
  const structuredHost = await openTierSessionHost(hub, structuredPlan.plan, { timeoutMs: 4321 });
  expect(hub.contracts[0].contract).toEqual({
    profile: "structured_shot",
    permissionMode: "denyAll",
    timeoutMs: 4321,
    model: { provider: "openai", modelId: "gpt-5-codex" },
  });
  expect(structuredHost.structured?.harness).toBe("codex");
  const reply = await structuredHost.prompt({
    systemPrompt: "fixed system prompt",
    outputSchema: { type: "object" },
    payload: "{}",
  });
  expect(reply.delivery).toBe("sent");
  expect(reply.text).toBe('{"answer":"x"}');
  expect(raw.requests[0]).toEqual({
    profile: "structured_shot",
    prompt: "fixed system prompt\n\n{}",
    outputSchema: { type: "object" },
  });
  expect("instructions" in raw.requests[0]).toBe(false);
  await structuredHost.cancel?.();
  expect(raw.cancels).toBe(1);
  await structuredHost.close();
  expect(raw.closes).toBe(1);

  const purePlan = await selectTier(new FakeHub({ omp: ONE_EXACT }), mapped(OMP, ["pure_reasoning"]));
  if (purePlan.kind !== "selected" || purePlan.plan.tier !== "pure_reasoning") {
    throw new Error("expected a pure-reasoning plan");
  }
  const pureRaw = new FakeRaw();
  const pureHub = new FakeHub({ omp: ONE_EXACT }, pureRaw);
  const pureHost = await openTierSessionHost(pureHub, purePlan.plan, { timeoutMs: 1234 });
  expect(pureHub.contracts[0].contract).toEqual({
    profile: "pure_reasoning",
    permissionMode: "denyAll",
    timeoutMs: 1234,
  });
  expect(pureHost.harness).toBe("omp");
  expect(pureHost.structured).toBeUndefined();
  await pureHost.prompt({
    systemPrompt: "fixed system prompt",
    outputSchema: { type: "object" },
    payload: '{"leg":"access"}',
  });
  expect(pureRaw.requests[0]).toEqual({
    profile: "pure_reasoning",
    consent: DESTINATION,
    prompt: '{"leg":"access"}',
    outputSchema: { type: "object" },
    instructions: "fixed system prompt",
  });
  await pureHost.cancel?.();
  expect(pureRaw.cancels).toBe(1);
  await pureHost.close();
  expect(pureRaw.closes).toBe(1);
});

test("discoverTargets enumerates every ready harness and selectable model, including read-only catalogs", async () => {
  const entries = [
    { runtime: OMP, profiles: ["pure_reasoning" as const] },
    { runtime: CODEX, profiles: ["structured_shot" as const] },
  ];
  const hub = withDiscovery(new FakeHub({ omp: TWO_EXACT, codex: TWO_STRUCTURED }), entries);
  const found = await discoverTargets(hub);
  expect(found.refusal).toBeNull();
  expect(found.targets.map((target) => [target.entry, target.tier, target.target.tier])).toEqual([
    ["omp", "pure_reasoning", "pure_reasoning"],
    ["omp", "pure_reasoning", "pure_reasoning"],
    ["codex", "structured_shot", "structured_shot"],
    ["codex", "structured_shot", "structured_shot"],
    ["codex", "structured_shot", "structured_shot"],
    ["codex", "structured_shot", "structured_shot"],
  ]);
  expect(found.targets[0].destination).toEqual(DESTINATION);
  expect(found.targets[1].destination).toEqual({
    provider: "loopback",
    modelId: "other-model",
    api: "openai-completions",
    baseUrl: "https://second.invalid/v1",
  });
  expect(found.targets[0].target).toMatchObject({ tier: "pure_reasoning", harness: "omp" });
  expect(found.targets[2].destination).toBeUndefined();
  expect(found.targets[2].target).toEqual({
    tier: "structured_shot",
    harness: "codex",
    model: null,
    permissionMode: "denyAll",
  });
  expect(found.targets.slice(2).map((target) => target.target.tier === "structured_shot"
    ? target.target.model?.modelId ?? "default"
    : "pure")).toEqual(["default", "gpt-5-codex", "gpt-5-mini", "claude-sonnet"]);

  const selectable = await discoverTargets(
    withDiscovery(new FakeHub({ omp: ONE_EXACT, codex: TWO_STRUCTURED_CUSTOMIZABLE }), entries),
  );
  expect(selectable.targets.filter((target) => target.tier === "structured_shot").map((target) => target.target)).toEqual([
    { tier: "structured_shot", harness: "codex", model: null, permissionMode: "denyAll" },
    {
      tier: "structured_shot",
      harness: "codex",
      model: { provider: "openai", modelId: "gpt-5-codex" },
      permissionMode: "denyAll",
    },
    {
      tier: "structured_shot",
      harness: "codex",
      model: { provider: "openai", modelId: "gpt-5-mini" },
      permissionMode: "denyAll",
    },
    {
      tier: "structured_shot",
      harness: "codex",
      model: { provider: "anthropic", modelId: "claude-sonnet" },
      permissionMode: "denyAll",
    },
  ]);
  const refused = await discoverTargets(withDiscovery(new FakeHub(), [], { untrusted: ["omp"] }));
  expect(refused.targets).toEqual([]);
  expect(refused.refusal?.code).toBe("UNTRUSTED_FILE");
});

test("discoverTargets reads candidate catalogs concurrently so one slow runtime does not block ready ones", async () => {
  const started: string[] = [];
  const bothStarted = Promise.withResolvers<void>();
  const releaseSlow = Promise.withResolvers<void>();
  class SlowHub extends FakeHub {
    override async listModels(runtime: RuntimeView): Promise<ModelCatalogView> {
      started.push(runtime.entry);
      if (started.length === 2) bothStarted.resolve();
      if (runtime.entry === "omp") {
        await releaseSlow.promise;
        throw new HubRefusal("HOST_AUTH_UNAVAILABLE", "empty home");
      }
      return ONE_STRUCTURED;
    }
  }
  const hub = withDiscovery(new SlowHub(), [
    { runtime: OMP, profiles: ["pure_reasoning"] },
    { runtime: CODEX, profiles: ["structured_shot"] },
  ]);
  const pending = discoverTargets(hub);
  await bothStarted.promise;
  expect(started.sort()).toEqual(["codex", "omp"]);
  releaseSlow.resolve();
  const found = await pending;
  expect(found.refusal).toBeNull();
  expect(found.targets.map((target) => target.entry)).toEqual(["codex"]);
  expect(found.targets[0].target).toMatchObject({ tier: "structured_shot", harness: "codex" });
});

test("resolveTierTarget refuses any target drift before a session opens", async () => {
  const hub = withDiscovery(
    new FakeHub({ omp: ONE_EXACT, codex: TWO_STRUCTURED }),
    [
      { runtime: OMP, profiles: ["pure_reasoning"] },
      { runtime: CODEX, profiles: ["structured_shot"] },
    ],
  );
  const pure = await resolveTierTarget(hub, {
    tier: "pure_reasoning",
    harness: "omp",
    host: "first.invalid",
    provider: "loopback",
    id: "synthetic-model",
    api: "openai-completions",
  });
  expect(pure.tier).toBe("pure_reasoning");

  let drift: unknown;
  try {
    await resolveTierTarget(hub, {
      tier: "pure_reasoning",
      harness: "omp",
      host: "second.invalid",
      provider: "loopback",
      id: "synthetic-model",
      api: "openai-completions",
    });
  } catch (error) {
    drift = error;
  }
  expect(drift instanceof DestinationChanged).toBe(true);

  const structured = await resolveTierTarget(hub, {
    tier: "structured_shot",
    harness: "codex",
    model: null,
    permissionMode: "denyAll",
  });
  expect(structured.tier).toBe("structured_shot");

  let unsupported: unknown;
  try {
    await resolveTierTarget(hub, {
      tier: "structured_shot",
      harness: "codex",
      model: { provider: "openai", modelId: "missing-model" },
      permissionMode: "denyAll",
    });
  } catch (error) {
    unsupported = error;
  }
  expect(unsupported instanceof HubRefusal).toBe(true);
  expect((unsupported as HubRefusal).code).toBe("UNKNOWN_MODEL");
});

test("resolveTier reads discovery once and selects without sending", async () => {
  const report = mapped(OMP, ["pure_reasoning"]);
  const hub = new FakeHub({ omp: ONE_EXACT });
  hub.discover = async () => ({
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
        profileBindings: [],
        catalogAvailable: true,
        catalogSource: "omp_rpc_available_models",
        catalogTier: "catalog",
        catalogReason: null,
      },
    ],
    spellings: [{ spelling: "omp", entry: "omp" }],
  });
  hub.inspectProfile = () => binding("pure_reasoning");
  const choice = await resolveTier(hub);
  expect(choice.kind).toBe("selected");
  expect(report.candidates.length).toBe(1);
  expect(hub.contracts.length).toBe(0);
});

test("omp pure_reasoning with unobserved hostAuth selects Tier 1 cleanly", async () => {
  const report = mapped(OMP, ["pure_reasoning"], { hostAuth: "unobserved" });
  expect(report.candidates[0].hostAuth).toBe("unobserved");
  const choice = await selectTier(new FakeHub({ omp: ONE_EXACT }), report);
  expect(choice.kind).toBe("selected");
  if (choice.kind === "selected") {
    expect(choice.plan.tier).toBe("pure_reasoning");
    expect(choice.plan.candidate.harness).toBe("omp");
    expect(choice.plan.candidate.hostAuth).toBe("unobserved");
  }
});

test("selectTier preserves sanitized DiscoveryFailureReason on untrusted and probeFailed refusals", async () => {
  const untrusted = emptyDiscovery({
    untrusted: ["omp"],
    untrustedReasons: [{ entry: "omp", reason: "untrusted_executable" }],
  });
  expect(await selectTier(new FakeHub(), untrusted, { harness: "omp" })).toEqual({
    kind: "refused",
    code: "UNTRUSTED_FILE",
    message: "the harness file is not trusted",
    reason: "untrusted_executable",
  });
  expect(await selectTier(new FakeHub(), untrusted)).toEqual({
    kind: "refused",
    code: "UNTRUSTED_FILE",
    message: "a discovered harness file is not trusted",
    reason: "untrusted_executable",
  });

  const timedOut = emptyDiscovery({
    probeFailed: ["codex"],
    probeFailedReasons: [{ entry: "codex", reason: "probe_timeout" }],
  });
  expect(await selectTier(new FakeHub(), timedOut, { harness: "codex" })).toEqual({
    kind: "refused",
    code: "PROBE_FAILED",
    message: "the harness runtime probe failed",
    reason: "probe_timeout",
  });
  expect(await selectTier(new FakeHub(), timedOut)).toEqual({
    kind: "refused",
    code: "PROBE_FAILED",
    message: "no harness runtime probe succeeded",
    reason: "probe_timeout",
  });
});
