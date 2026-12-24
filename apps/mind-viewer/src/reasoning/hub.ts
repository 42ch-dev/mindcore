// The one harness boundary for the application: discovery, capability rows,
// model catalogs, consent-bound sessions, streaming turns, refusal parsing and
// reclaim validation all come from the generated `agents-hub` module. No
// harness process, RPC framing, overlay or prelude check lives in this app.
import { AgentsHub } from "agents-hub";
import type {
  CapabilitySupportView,
  CapabilityView,
  ContractView,
  DiscoveryView,
  FrameView,
  HostAuthStatus,
  ModelCatalogView,
  ProfileBindingView,
  PureReasoningSupportView,
  ReclaimProofView,
  RuntimeView,
  SessionProfileView,
  StructuredShotSupportView,
  TurnOutcomeView,
  TurnRequestView,
  UsageView,
} from "agents-hub";

export type SessionProfile = SessionProfileView;
export type HostAuth = HostAuthStatus;
export type Delivery = "blocked" | "sent";

/** The destination the app consented to; held in memory for the preflight alone. */
export interface ResolvedDestination {
  provider: string;
  modelId: string;
  api: string;
  baseUrl: string;
}

/** What the consent may show: a host, a provider, a model and an API, nothing else. */
export interface HostDestination {
  host: string;
  provider: string;
  id: string;
  api: string;
}

/** One role call request forwarded to the harness; the library authored it. */
export interface RoleFrameRequest {
  systemPrompt: string;
  outputSchema: unknown;
  payload: string;
}

/** A streamed frame reduced to safe display facts; thought, tool input and tool output stay inside the kernel. */
export type SafeFrame =
  | { kind: "text"; seq: number; delta: string }
  | { kind: "thought"; seq: number }
  | { kind: "tool_call"; seq: number; name: string }
  | { kind: "tool_call_update"; seq: number }
  | { kind: "status"; seq: number; message: string }
  | { kind: "other"; seq: number };

/** One completed turn: only the text deltas form the reply. */
export interface HostTurn {
  text: string;
  delivery: Delivery;
  stopReason?: string;
  usage?: UsageView;
  frames?: SafeFrame[];
}

/** A stable refusal raised by the hub boundary or a harness kernel refusal. */
export class HubRefusal extends Error {
  readonly code: string;
  delivery: Delivery = "blocked";

  constructor(code: string, message: string) {
    super(message);
    this.name = "HubRefusal";
    this.code = code;
  }
}

/** A verified destination change: the session must ask for consent again. */
export class DestinationChanged extends HubRefusal {
  constructor(code: string, message: string) {
    super(code, message);
    this.name = "DestinationChanged";
  }
}

/** The raw session surface the adapter depends on; `agents-hub`'s Session satisfies it. */
export interface RawSession {
  turn(
    request: TurnRequestView,
    onFrame?: ((frame: FrameView) => void) | null,
  ): Promise<TurnOutcomeView>;
  cancel(): Promise<void>;
  close(): Promise<ReclaimProofView>;
}

/** The hub surface the adapter depends on; the generated AgentsHub satisfies it. */
export interface HubLike {
  discover(): Promise<DiscoveryView>;
  inspectProfile(runtime: RuntimeView, profile: SessionProfile): ProfileBindingView;
  listModels(runtime: RuntimeView): Promise<ModelCatalogView>;
  openSession(runtime: RuntimeView, contract: ContractView): Promise<RawSession>;
  close(): Promise<void>;
}

/** One opened hub boundary. */
export interface OpenHubOptions {
  cwd?: string;
}

export const DEFAULT_TURN_TIMEOUT_MS = 600_000;

const UNOBSERVED_SUPPORT: CapabilitySupportView = {
  streaming: "unobserved",
  cancel: "unobserved",
  permissionPolicy: "unobserved",
  mcpInjection: "unobserved",
  resume: "unobserved",
};

const UNOBSERVED_PURE: PureReasoningSupportView = {
  zeroToolSeal: "unobserved",
  destinationAttestation: "unobserved",
};

const UNOBSERVED_STRUCTURED: StructuredShotSupportView = { outputSchema: "unobserved" };

/** Decodes a harness refusal through the generated boundary, without throwing on other values. */
export function parseRefusal(error: unknown): { code: string; message: string } | null {
  const parsed = AgentsHub.parseRefusal(error);
  return parsed === null ? null : { code: parsed.code, message: parsed.message };
}

/** Maps any thrown value into a typed refusal when the kernel marked one. */
export function hubError(error: unknown): Error {
  if (error instanceof HubRefusal) return error;
  const refusal = parseRefusal(error);
  if (refusal === null) {
    return error instanceof Error ? error : new Error(String(error));
  }
  if (refusal.code === "DESTINATION_CHANGED" || refusal.code === "UPSTREAM_CHANGED") {
    return new DestinationChanged(refusal.code, refusal.message);
  }
  return new HubRefusal(refusal.code, refusal.message);
}

// Refusals raised before any prompt byte is written; anything else is a turn failure the library retries.
const PREFLIGHT_REFUSALS: Record<string, true> = {
  CONSENT_MISSING: true,
  PRELUDE_STATE_MISSING: true,
  SEAL_SYSTEM_PROMPT_NOT_EMPTY: true,
  SEAL_TOOLS_NOT_EMPTY: true,
  SEAL_HISTORY_NOT_EMPTY: true,
  PRELUDE_MODEL_UNREADABLE: true,
  PRELUDE_MODEL_LIST_NOT_PINNED: true,
  HOST_AUTH_UNAVAILABLE: true,
  UNTRUSTED_FILE: true,
  NOT_INSTALLED: true,
  PROBE_FAILED: true,
  UNKNOWN_RUNTIME: true,
  UNSUPPORTED: true,
  CAPABILITY_UNPROVEN: true,
  INVALID_INPUT: true,
  SPAWN_FAILED: true,
  HANDLE_CLOSED: true,
};

export function isPreflightRefusalCode(code: string): boolean {
  return PREFLIGHT_REFUSALS[code] === true;
}

export async function openHub(options: OpenHubOptions = {}): Promise<AgentsHub> {
  const cwd = typeof options.cwd === "string" && options.cwd.length > 0 ? options.cwd : null;
  try {
    return await AgentsHub.open(cwd === null ? null : { cwd });
  } catch (error) {
    throw hubError(error);
  }
}

export async function closeHub(hub: Pick<HubLike, "close">): Promise<void> {
  try {
    await hub.close();
  } catch (error) {
    throw hubError(error);
  }
}

/** One inspectable `(binding, profile)` row for an app candidate. */
export interface ProfileBindingInfo {
  binding: string;
  profile: SessionProfile;
  status: string;
  reason: string;
  driver: string | null;
  capabilities: CapabilityView;
  supportsModelSelection: boolean;
  supportsModelProvider: boolean;
  support: CapabilitySupportView;
  pureReasoningSupport: PureReasoningSupportView;
  structuredShotSupport: StructuredShotSupportView;
  hostAuth: HostAuth;
}

/** One verified runtime with its app-ready capability summary. */
export interface HarnessCandidate {
  /** Opaque runtime token used to open sessions and inspect profiles. */
  runtime: RuntimeView;
  /** Canonical harness entry name, such as `omp`, `claude` or `codex`. */
  harness: string;
  status: string;
  reason: string;
  ready: boolean;
  hostAuth: HostAuth;
  supportedProfiles: SessionProfile[];
  supportsModelSelection: boolean;
  supportsModelProvider: boolean;
  support: CapabilitySupportView;
  pureReasoningSupport: PureReasoningSupportView;
  structuredShotSupport: StructuredShotSupportView;
  bindings: ProfileBindingInfo[];
  catalogAvailable: boolean;
  catalogSource: string | null;
}

/** What one discovery pass found: app-ready candidates plus unready entry ids. */
export interface HarnessDiscovery {
  candidates: HarnessCandidate[];
  notInstalled: string[];
  untrusted: string[];
  probeFailed: string[];
  spellings: { spelling: string; entry: string }[];
}

function mapBinding(row: ProfileBindingView): ProfileBindingInfo {
  return {
    binding: row.binding,
    profile: row.profile,
    status: row.status,
    reason: row.reason,
    driver: row.driver ?? null,
    capabilities: row.capabilities,
    supportsModelSelection: row.supportsModelSelection,
    supportsModelProvider: row.supportsModelProvider,
    support: row.support,
    pureReasoningSupport: row.pureReasoningSupport,
    structuredShotSupport: row.structuredShotSupport,
    hostAuth: row.hostAuth,
  };
}

/** Maps one discovery view and its per-profile inspections into app candidates. */
export function mapDiscovery(
  discovery: DiscoveryView,
  inspect: (runtime: RuntimeView, profile: SessionProfile) => ProfileBindingView,
): HarnessDiscovery {
  const candidates: HarnessCandidate[] = [];
  for (const runtime of discovery.runtimes) {
    const adaptation = discovery.adaptations.find((row) => row.entry === runtime.entry);
    if (adaptation === undefined) continue;
    const profiles: SessionProfile[] = [];
    for (const profile of adaptation.supportedProfiles) {
      if (!profiles.includes(profile)) profiles.push(profile);
    }
    const bindings: ProfileBindingInfo[] = [];
    for (const profile of profiles) {
      try {
        const row = inspect(runtime, profile);
        if (row.status === "ready") bindings.push(mapBinding(row));
      } catch {
        // A profile that cannot be inspected is not app-ready.
      }
    }
    const pure = bindings.find((row) => row.profile === "pure_reasoning");
    const structured = bindings.find((row) => row.profile === "structured_shot");
    const hostAuth: HostAuth = bindings.some((row) => row.hostAuth === "unavailable")
      ? "unavailable"
      : bindings.some((row) => row.hostAuth === "ready")
        ? "ready"
        : "unobserved";
    candidates.push({
      runtime: { handle: runtime.handle, entry: runtime.entry },
      harness: runtime.entry,
      status: adaptation.status,
      reason: adaptation.reason,
      ready: adaptation.status === "ready" && bindings.length > 0,
      hostAuth,
      supportedProfiles: bindings.map((row) => row.profile),
      supportsModelSelection: bindings.some((row) => row.supportsModelSelection),
      supportsModelProvider: bindings.some((row) => row.supportsModelProvider),
      support: pure?.support ?? structured?.support ?? bindings[0]?.support ?? UNOBSERVED_SUPPORT,
      pureReasoningSupport: pure?.pureReasoningSupport ?? UNOBSERVED_PURE,
      structuredShotSupport: structured?.structuredShotSupport ?? UNOBSERVED_STRUCTURED,
      bindings,
      catalogAvailable: adaptation.catalogAvailable,
      catalogSource: adaptation.catalogSource ?? null,
    });
  }
  return {
    candidates,
    notInstalled: [...discovery.notInstalled],
    untrusted: [...discovery.untrusted],
    probeFailed: [...discovery.probeFailed],
    spellings: discovery.spellings.map((row) => ({ spelling: row.spelling, entry: row.entry })),
  };
}

export async function discoverHarnesses(hub: HubLike): Promise<HarnessDiscovery> {
  try {
    const discovery = await hub.discover();
    return mapDiscovery(discovery, (runtime, profile) => hub.inspectProfile(runtime, profile));
  } catch (error) {
    throw hubError(error);
  }
}

/** Ready runtimes whose pure-reasoning binding advertises the seal and destination attestation. */
export function tier1Candidates(discovery: HarnessDiscovery): HarnessCandidate[] {
  return discovery.candidates.filter(
    (candidate) =>
      candidate.ready &&
      candidate.bindings.some((row) => row.profile === "pure_reasoning" && row.status === "ready") &&
      candidate.pureReasoningSupport.zeroToolSeal === "supported" &&
      candidate.pureReasoningSupport.destinationAttestation === "supported",
  );
}

/** The first pure-reasoning candidate whose host authentication is not observed unavailable. */
export function selectTier1Candidate(discovery: HarnessDiscovery): HarnessCandidate | null {
  return tier1Candidates(discovery).find((candidate) => candidate.hostAuth !== "unavailable") ?? null;
}

export interface ModelChoice {
  provider: string;
  modelId: string;
  api: string | null;
  baseUrl: string | null;
}

export interface ModelCatalogResult {
  choices: ModelChoice[];
  source: string;
  customizable: boolean;
  readonlyReason: string | null;
}

export function mapModelCatalog(catalog: ModelCatalogView): ModelCatalogResult {
  const choices: ModelChoice[] = [];
  for (const provider of catalog.providers ?? []) {
    for (const model of provider.models ?? []) {
      choices.push({
        provider: provider.id,
        modelId: model.modelId,
        api: model.api ?? null,
        baseUrl: model.baseUrl ?? null,
      });
    }
  }
  return {
    choices,
    source: catalog.source,
    customizable: catalog.customizable,
    readonlyReason: catalog.readonlyReason ?? null,
  };
}

export async function listModels(
  hub: HubLike,
  runtime: RuntimeView,
): Promise<ModelCatalogResult> {
  try {
    return mapModelCatalog(await hub.listModels(runtime));
  } catch (error) {
    throw hubError(error);
  }
}

export function completeDestination(destination: unknown): destination is ResolvedDestination {
  if (destination === null || typeof destination !== "object") return false;
  const record = destination as Record<string, unknown>;
  return ["provider", "modelId", "api", "baseUrl"].every((key) => {
    const value = record[key];
    return typeof value === "string" && value.length > 0;
  });
}

export function exactDestination(choice: ModelChoice): ResolvedDestination | null {
  if (
    choice.provider.length === 0 ||
    choice.modelId.length === 0 ||
    choice.api === null ||
    choice.api.length === 0 ||
    choice.baseUrl === null ||
    choice.baseUrl.length === 0
  ) {
    return null;
  }
  return {
    provider: choice.provider,
    modelId: choice.modelId,
    api: choice.api,
    baseUrl: choice.baseUrl,
  };
}

/** Chooses one exact Tier 1 destination from a catalog; an ambiguous catalog without a match is no destination. */
export function selectDestination(
  choices: readonly ModelChoice[],
  preferred?: { provider: string; modelId: string },
): ResolvedDestination | null {
  const exact: ResolvedDestination[] = [];
  for (const choice of choices) {
    const destination = exactDestination(choice);
    if (destination !== null) exact.push(destination);
  }
  if (exact.length === 0) return null;
  if (preferred !== undefined) {
    const match = exact.find(
      (row) => row.provider === preferred.provider && row.modelId === preferred.modelId,
    );
    if (match !== undefined) return match;
    return exact.length === 1 ? exact[0] : null;
  }
  // shortcut: Task 3/4 adds explicit model selection; one model auto-selects and a multi-model catalog uses its first entry until then.
  return exact[0];
}

export interface Tier1Resolution {
  candidate: HarnessCandidate;
  destination: ResolvedDestination;
  catalog: ModelCatalogResult;
}

/** Resolves the exact destination of the first usable Tier 1 harness without sending a prompt. */
export async function resolveTier1(
  hub: HubLike,
  preferred?: { provider: string; modelId: string },
): Promise<Tier1Resolution | null> {
  const discovery = await discoverHarnesses(hub);
  const candidate = selectTier1Candidate(discovery);
  if (candidate === null) return null;
  const catalog = await listModels(hub, candidate.runtime);
  const destination = selectDestination(catalog.choices, preferred);
  return destination === null ? null : { candidate, destination, catalog };
}

function safeFrame(frame: FrameView): SafeFrame {
  switch (frame.kind) {
    case "text":
      return { kind: "text", seq: frame.seq, delta: frame.delta };
    case "thought":
      return { kind: "thought", seq: frame.seq };
    case "tool_call":
      return { kind: "tool_call", seq: frame.seq, name: frame.name };
    case "tool_call_update":
      return { kind: "tool_call_update", seq: frame.seq };
    case "status":
      return { kind: "status", seq: frame.seq, message: frame.message };
    default: {
      const unknown = frame as { seq?: unknown };
      return { kind: "other", seq: typeof unknown.seq === "number" ? unknown.seq : 0 };
    }
  }
}

export interface HubTurnInput {
  prompt: string;
  outputSchema?: unknown;
  /** Caller-supplied instructions; meaningful for pure_reasoning only. */
  instructions?: string;
  /** Required for a pure-reasoning turn; the kernel checks the seal against it. */
  consent?: ResolvedDestination;
}

export interface HubTurnResult {
  text: string;
  stopReason: string;
  usage?: UsageView;
  delivery: "sent";
  frames: SafeFrame[];
}

export function validateReclaimProof(proof: unknown): ReclaimProofView {
  if (proof === null || proof === undefined || typeof proof !== "object") {
    throw new HubRefusal("RECLAIM_UNVERIFIED", "the session returned no reclaim proof");
  }
  const record = proof as { survivors?: unknown };
  if (typeof record.survivors !== "number") {
    throw new HubRefusal("RECLAIM_UNVERIFIED", "the reclaim proof does not report survivors");
  }
  if (record.survivors !== 0) {
    throw new HubRefusal("DESCENDANTS_ALIVE", "the session left surviving processes");
  }
  return proof as ReclaimProofView;
}

function turnRequestFor(profile: SessionProfile, input: HubTurnInput): TurnRequestView {
  if (typeof input.prompt !== "string" || input.prompt.trim().length === 0) {
    throw new HubRefusal("INVALID_INPUT", "the turn prompt is empty");
  }
  if (profile === "pure_reasoning") {
    if (!completeDestination(input.consent)) {
      throw new HubRefusal("CONSENT_MISSING", "the consent destination is incomplete");
    }
    return {
      profile: "pure_reasoning",
      consent: {
        provider: input.consent.provider,
        modelId: input.consent.modelId,
        api: input.consent.api,
        baseUrl: input.consent.baseUrl,
      },
      prompt: input.prompt,
      outputSchema: input.outputSchema ?? null,
      ...(input.instructions === undefined ? {} : { instructions: input.instructions }),
    };
  }
  if (profile === "structured_shot") {
    if (input.outputSchema === undefined || input.outputSchema === null) {
      throw new HubRefusal("INVALID_INPUT", "a structured shot needs an output schema");
    }
    return { profile: "structured_shot", prompt: input.prompt, outputSchema: input.outputSchema };
  }
  return { profile: "agentic", prompt: input.prompt };
}

/** One live session with honest delivery tracking and validated reclaim. */
export class HubSession {
  private currentDelivery: Delivery = "blocked";
  private closePromise: Promise<ReclaimProofView> | null = null;

  constructor(
    private readonly raw: RawSession,
    private readonly profile: SessionProfile,
  ) {}

  /** Whether the latest turn's prompt write was observed accepted. */
  get delivery(): Delivery {
    return this.currentDelivery;
  }

  /**
   * Streams one turn. Text deltas form the reply; non-text frames are surfaced
   * only as safe summaries. Delivery becomes `sent` only after a frame arrives
   * or the turn resolves, never merely because the call was made.
   */
  async turn(
    input: HubTurnInput,
    onFrame?: (frame: SafeFrame) => void,
    onWritten?: () => void,
  ): Promise<HubTurnResult> {
    this.currentDelivery = "blocked";
    let request: TurnRequestView;
    try {
      request = turnRequestFor(this.profile, input);
    } catch (error) {
      throw hubError(error);
    }
    const frames: SafeFrame[] = [];
    const textParts: string[] = [];
    let notified = false;
    const markSent = () => {
      if (this.currentDelivery === "sent") return;
      this.currentDelivery = "sent";
      if (!notified) {
        notified = true;
        onWritten?.();
      }
    };
    let outcome: TurnOutcomeView;
    try {
      outcome = await this.raw.turn(request, (frame) => {
        if (frame.kind === "text") textParts.push(frame.delta);
        const safe = safeFrame(frame);
        frames.push(safe);
        markSent();
        onFrame?.(safe);
      });
    } catch (error) {
      const mapped = hubError(error);
      if (mapped instanceof HubRefusal) mapped.delivery = this.currentDelivery;
      throw mapped;
    }
    markSent();
    if (outcome.stop.reason !== "end_turn") {
      throw new Error(`the turn ended ${outcome.stop.reason}`);
    }
    return {
      text: textParts.join(""),
      stopReason: outcome.stop.reason,
      usage: outcome.usage ?? undefined,
      delivery: "sent",
      frames,
    };
  }

  async cancel(): Promise<void> {
    try {
      await this.raw.cancel();
    } catch (error) {
      const mapped = hubError(error);
      if (mapped instanceof HubRefusal) mapped.delivery = this.currentDelivery;
      throw mapped;
    }
  }

  /** Closes the raw session once and proves zero surviving descendants. */
  close(): Promise<ReclaimProofView> {
    if (this.closePromise === null) {
      this.closePromise = (async () => {
        let proof: unknown;
        try {
          proof = await this.raw.close();
        } catch (error) {
          throw hubError(error);
        }
        return validateReclaimProof(proof);
      })();
    }
    return this.closePromise;
  }
}

export interface OpenSessionOptions {
  profile: SessionProfile;
  timeoutMs?: number;
  /** Always `denyAll`; any other mode is refused before reaching the hub. */
  permissionMode?: "denyAll";
  model?: { provider?: string | null; modelId: string };
  binding?: string;
  cwd?: string;
}

export async function openSession(
  hub: HubLike,
  runtime: RuntimeView,
  options: OpenSessionOptions,
): Promise<HubSession> {
  const timeoutMs = options.timeoutMs ?? DEFAULT_TURN_TIMEOUT_MS;
  if (!Number.isInteger(timeoutMs) || timeoutMs <= 0) {
    throw new HubRefusal("INVALID_INPUT", "timeoutMs must be a positive integer");
  }
  if (options.permissionMode !== undefined && options.permissionMode !== "denyAll") {
    throw new HubRefusal("INVALID_INPUT", "permissionMode must be denyAll");
  }
  const contract: ContractView = {
    profile: options.profile,
    permissionMode: "denyAll",
    timeoutMs,
  };
  if (options.model !== undefined) contract.model = options.model;
  if (options.binding !== undefined) contract.binding = options.binding;
  if (options.cwd !== undefined && options.cwd.length > 0) contract.cwd = options.cwd;
  let raw: RawSession;
  try {
    raw = await hub.openSession(runtime, contract);
  } catch (error) {
    throw hubError(error);
  }
  return new HubSession(raw, options.profile);
}

/** The app's session host over one pure-reasoning harness. */
export interface HarnessHost {
  readonly harness: string;
  readonly runtime: RuntimeView;
  readonly destination: ResolvedDestination;
  readonly delivery: Delivery;
  prepare(): Promise<ResolvedDestination>;
  prompt(
    request: RoleFrameRequest,
    callId?: string,
    onWritten?: () => void,
  ): Promise<HostTurn>;
  cancel(): Promise<void>;
  close(): Promise<void>;
}

export interface StartHarnessHostOptions {
  /** The destination the user will consent to; every turn is bound to it. */
  destination: ResolvedDestination;
  timeoutMs?: number;
}

export interface StartHubHostOptions extends StartHarnessHostOptions {
  /** Working directory for the hub boundary; empty uses the host's temporary directory. */
  cwd: string;
}

function objectPayload(payload: string): boolean {
  if (typeof payload !== "string") return false;
  try {
    const parsed: unknown = JSON.parse(payload);
    return parsed !== null && typeof parsed === "object" && !Array.isArray(parsed);
  } catch {
    return false;
  }
}

class HubHarnessHost implements HarnessHost {
  private closing: Promise<void> | null = null;

  constructor(
    private readonly hub: HubLike,
    private readonly session: HubSession,
    readonly runtime: RuntimeView,
    readonly harness: string,
    readonly destination: ResolvedDestination,
  ) {}

  get delivery(): Delivery {
    return this.session.delivery;
  }

  async prepare(): Promise<ResolvedDestination> {
    const resolved = await resolveTier1(this.hub, {
      provider: this.destination.provider,
      modelId: this.destination.modelId,
    });
    if (resolved === null) {
      throw new HubRefusal("PRELUDE_MODEL_UNREADABLE", "the destination could not be verified");
    }
    return resolved.destination;
  }

  async prompt(
    request: RoleFrameRequest,
    _callId?: string,
    onWritten?: () => void,
  ): Promise<HostTurn> {
    if (!objectPayload(request.payload)) {
      throw new Error("the role payload is not a JSON object");
    }
    const result = await this.session.turn(
      {
        instructions: request.systemPrompt,
        prompt: request.payload,
        outputSchema: request.outputSchema,
        consent: this.destination,
      },
      undefined,
      onWritten,
    );
    return {
      text: result.text,
      delivery: result.delivery,
      stopReason: result.stopReason,
      usage: result.usage,
      frames: result.frames,
    };
  }

  cancel(): Promise<void> {
    return this.session.cancel();
  }

  /** Closes the session with reclaim validation, then releases the hub boundary. */
  close(): Promise<void> {
    if (this.closing === null) {
      this.closing = (async () => {
        let failure: unknown = NO_FAILURE;
        try {
          await this.session.close();
        } catch (error) {
          failure = error;
        }
        try {
          await closeHub(this.hub);
        } catch (error) {
          if (failure === NO_FAILURE) failure = error;
        }
        if (failure !== NO_FAILURE) throw hubError(failure);
      })();
    }
    return this.closing;
  }
}

const NO_FAILURE = Symbol("no-failure");

/** Opens a session for the first usable Tier 1 harness; takes ownership of `hub`. */
export async function startHarnessHost(
  hub: HubLike,
  options: StartHarnessHostOptions,
): Promise<HarnessHost> {
  let session: HubSession | null = null;
  try {
    if (!completeDestination(options.destination)) {
      throw new HubRefusal("CONSENT_MISSING", "the consent destination is incomplete");
    }
    const discovery = await discoverHarnesses(hub);
    const candidates = tier1Candidates(discovery);
    if (candidates.length === 0) {
      if (discovery.untrusted.length > 0) {
        throw new HubRefusal("UNTRUSTED_FILE", "the harness file is not trusted");
      }
      if (discovery.notInstalled.length > 0) {
        throw new HubRefusal("NOT_INSTALLED", "no supported harness is installed");
      }
      throw new HubRefusal("UNSUPPORTED", "no ready pure-reasoning harness found");
    }
    const candidate = candidates.find((row) => row.hostAuth !== "unavailable");
    if (candidate === undefined) {
      throw new HubRefusal("HOST_AUTH_UNAVAILABLE", "the harness host authentication is unavailable");
    }
    session = await openSession(hub, candidate.runtime, {
      profile: "pure_reasoning",
      timeoutMs: options.timeoutMs ?? DEFAULT_TURN_TIMEOUT_MS,
    });
    const target: ResolvedDestination = {
      provider: options.destination.provider,
      modelId: options.destination.modelId,
      api: options.destination.api,
      baseUrl: options.destination.baseUrl,
    };
    return new HubHarnessHost(hub, session, candidate.runtime, candidate.harness, target);
  } catch (error) {
    if (session !== null) {
      try {
        await session.close();
      } catch {
        // Keep the original failure; the hub boundary is released below.
      }
    }
    try {
      await closeHub(hub);
    } catch {
      // Keep the original failure.
    }
    throw hubError(error);
  }
}

/** Opens a hub boundary and starts the app's Tier 1 harness host. */
export async function startHubHost(options: StartHubHostOptions): Promise<HarnessHost> {
  const hub = await openHub({ cwd: options.cwd });
  return startHarnessHost(hub, {
    destination: options.destination,
    timeoutMs: options.timeoutMs,
  });
}
