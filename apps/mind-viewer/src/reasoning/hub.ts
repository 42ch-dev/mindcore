// The one harness boundary for the application: discovery, capability rows,
// model catalogs, consent-bound sessions, streaming turns, refusal parsing and
// reclaim validation all come from the generated `agents-hub` module. No
// harness process, RPC framing, overlay or prelude check lives in this app.
import { AgentsHub } from "agents-hub";
import type {
  CapabilitySupportView,
  CapabilityView,
  CatalogReason,
  CatalogTier,
  ContractView,
  DiscoveryFailureReason,
  DiscoveryFailureView,
  DiscoveryView,
  FrameView,
  HarnessCatalogEntryView,
  HarnessIconView,
  HostAuthStatus,
  IconPathView,
  ModelCatalogView,
  ProfileBindingView,
  ProviderKind,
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
export type { DiscoveryFailureReason, DiscoveryFailureView };
export type HarnessCatalogEntry = HarnessCatalogEntryView;
export type HarnessIcon = HarnessIconView;
export type HarnessIconPath = IconPathView;

/** Sanitized failure causes propagated to run status UI without raw refusal codes. */
export type TurnFailureCause =
  | "timeout"
  | "rate_limited"
  | "quota_exceeded"
  | "model_not_found"
  | "context_overflow"
  | "protocol_error"
  | "request";

const DISCOVERY_FAILURE_REASONS: ReadonlySet<string> = new Set<DiscoveryFailureReason>([
  "untrusted_executable",
  "probe_batches_failed",
  "probe_timeout",
  "probe_exited",
  "probe_output_limit",
  "probe_spawn_failed",
  "probe_failed",
]);

export function isDiscoveryFailureReason(value: unknown): value is DiscoveryFailureReason {
  return typeof value === "string" && DISCOVERY_FAILURE_REASONS.has(value);
}

/** Maps a hub refusal code to a sanitized UI failure cause. */
export function turnFailureCause(code: string): TurnFailureCause {
  switch (code) {
    case "TIMEOUT":
      return "timeout";
    case "RATE_LIMITED":
      return "rate_limited";
    case "QUOTA_EXCEEDED":
      return "quota_exceeded";
    case "MODEL_NOT_FOUND":
      return "model_not_found";
    case "CONTEXT_OVERFLOW":
      return "context_overflow";
    case "PROTOCOL_ERROR":
      return "protocol_error";
    default:
      return "request";
  }
}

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

/** A streamed frame reduced to safe display facts; thought, plan text, tool input and tool output stay inside the kernel. */
export type SafeFrame =
  | { kind: "text"; seq: number; delta: string }
  | { kind: "thought"; seq: number }
  | { kind: "plan"; seq: number }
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
export function parseRefusal(
  error: unknown,
): { code: string; message: string; promptDispatched: boolean } | null {
  const parsed = AgentsHub.parseRefusal(error);
  return parsed === null
    ? null
    : { code: parsed.code, message: parsed.message, promptDispatched: parsed.promptDispatched };
}

/** Maps any thrown value into a typed refusal when the kernel marked one. */
export function hubError(error: unknown): Error {
  if (error instanceof HubRefusal) return error;
  const refusal = parseRefusal(error);
  if (refusal === null) {
    return error instanceof Error ? error : new Error(String(error));
  }
  const mapped = refusal.code === "DESTINATION_CHANGED" || refusal.code === "UPSTREAM_CHANGED"
    ? new DestinationChanged(refusal.code, refusal.message)
    : new HubRefusal(refusal.code, refusal.message);
  if (refusal.promptDispatched) mapped.delivery = "sent";
  return mapped;
}

// Refusals raised before any prompt byte is written; anything else is a turn failure the library retries.
// AgentsHub.refusalStage is stage-based and returns null for app-constructed, stage-less HubRefusal
// errors (e.g. new HubRefusal("PRELUDE_MODEL_UNREADABLE", ...) and HubRefusal("CONSENT_MISSING", ...)),
// so it is not equivalent to this code table; keep the table for preflight gating.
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
  catalogTier: CatalogTier;
  catalogReason: CatalogReason | null;
}

/** What one discovery pass found: app-ready candidates plus unready entry ids and sanitized failure reasons. */
export interface HarnessDiscovery {
  candidates: HarnessCandidate[];
  notInstalled: string[];
  untrusted: string[];
  untrustedReasons: DiscoveryFailureView[];
  probeFailed: string[];
  probeFailedReasons: DiscoveryFailureView[];
  spellings: { spelling: string; entry: string }[];
}

function mapFailureReasons(
  rows: readonly DiscoveryFailureView[] | undefined,
  fallback: DiscoveryFailureReason,
): DiscoveryFailureView[] {
  if (!Array.isArray(rows)) return [];
  return rows.map((row) => ({
    entry: row.entry,
    reason: isDiscoveryFailureReason(row.reason) ? row.reason : fallback,
    ...(typeof row.trustReason === "string" ? { trustReason: row.trustReason } : {}),
  }));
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
      catalogTier: adaptation.catalogTier,
      catalogReason: adaptation.catalogReason ?? null,
    });
  }
  return {
    candidates,
    notInstalled: [...discovery.notInstalled],
    untrusted: [...discovery.untrusted],
    untrustedReasons: mapFailureReasons(discovery.untrustedReasons, "untrusted_executable"),
    probeFailed: [...discovery.probeFailed],
    probeFailedReasons: mapFailureReasons(discovery.probeFailedReasons, "probe_failed"),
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

export interface ModelChoice {
  provider: string;
  modelId: string;
  api: string | null;
  baseUrl: string | null;
  providerKind: ProviderKind;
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
        providerKind: provider.kind,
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
    choice.providerKind !== "real" ||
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
    return exact.find(
      (row) => row.provider === preferred.provider && row.modelId === preferred.modelId,
    ) ?? null;
  }
  // A single exact model auto-selects; an ambiguous catalog is exposed to the picker or refused.
  return exact.length === 1 ? exact[0] : null;
}

function safeFrame(frame: FrameView): SafeFrame {
  switch (frame.kind) {
    case "text":
      return { kind: "text", seq: frame.seq, delta: frame.delta };
    case "thought":
      return { kind: "thought", seq: frame.seq };
    case "plan":
      return { kind: "plan", seq: frame.seq };
    case "tool_call":
      return { kind: "tool_call", seq: frame.seq, name: frame.name };
    case "tool_call_update":
      return { kind: "tool_call_update", seq: frame.seq };
    case "status":
      return { kind: "status", seq: frame.seq, message: frame.message };
    case "usage":
      return { kind: "other", seq: frame.seq };
    default: {
      const unknown = frame as { seq?: unknown };
      return { kind: "other", seq: typeof unknown.seq === "number" ? unknown.seq : 0 };
    }
  }
}

export interface HubTurnInput {
  prompt: string;
  outputSchema?: unknown;
  /** Caller-supplied instructions; Mind Viewer forwards them for pure_reasoning only. */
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

function turnRequestFor(profile: OpenSessionProfile, input: HubTurnInput): TurnRequestView {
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
  if (input.outputSchema === undefined || input.outputSchema === null) {
    throw new HubRefusal("INVALID_INPUT", "a structured shot needs an output schema");
  }
  return { profile: "structured_shot", prompt: input.prompt, outputSchema: input.outputSchema };
}

/** One live session with honest delivery tracking and validated reclaim. */
export class HubSession {
  private currentDelivery: Delivery = "blocked";
  private closePromise: Promise<ReclaimProofView> | null = null;

  constructor(
    private readonly raw: RawSession,
    private readonly profile: OpenSessionProfile,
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
      if (mapped instanceof HubRefusal) {
        if (mapped.delivery === "sent") markSent();
        mapped.delivery = this.currentDelivery;
      }
      if (this.delivery === "sent") markSent();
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
      if (mapped instanceof HubRefusal) {
        if (mapped.delivery === "sent") this.currentDelivery = "sent";
        mapped.delivery = this.currentDelivery;
      }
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

/** The two reasoning profiles this application may open; no agentic session exists. */
export type OpenSessionProfile = "pure_reasoning" | "structured_shot";

export interface OpenSessionOptions {
  profile: OpenSessionProfile;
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

// Static brand wrappers: resolved from the generated manifest without opening or discovering a hub.
function copyHarnessEntry(entry: HarnessCatalogEntryView): HarnessCatalogEntry {
  return {
    ...entry,
    aliases: [...entry.aliases],
    transports: [...entry.transports],
    profiles: [...entry.profiles],
    accentColor: { ...entry.accentColor },
  };
}

function copyHarnessIcon(icon: HarnessIconView): HarnessIcon {
  return {
    ...icon,
    paths: icon.paths.map((path) => ({ ...path })),
  };
}

/** Returns a defensive copy of the static harness presentation catalog. */
export function harnessCatalog(): HarnessCatalogEntry[] {
  return AgentsHub.harnessCatalog().map(copyHarnessEntry);
}

/** Returns a defensive copy of one harness entry resolved by id or alias, or null when unknown. */
export function harnessMeta(idOrAlias: string): HarnessCatalogEntry | null {
  const meta = AgentsHub.harnessMeta(idOrAlias);
  return meta === null ? null : copyHarnessEntry(meta);
}

/** Returns a defensive copy of one harness icon resolved by id or alias, or null when unknown. */
export function harnessIcon(idOrAlias: string): HarnessIcon | null {
  const icon = AgentsHub.harnessIcon(idOrAlias);
  return icon === null ? null : copyHarnessIcon(icon);
}

/** Returns a defensive copy of a harness icon, falling back to a monogram for unknown ids. */
export function harnessIconOrFallback(idOrAlias: string, displayName?: string | null): HarnessIcon {
  return copyHarnessIcon(AgentsHub.harnessIconOrFallback(idOrAlias, displayName ?? null));
}
