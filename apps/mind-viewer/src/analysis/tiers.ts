// The two execution tiers: Tier 1 pure reasoning keeps the sealed, attested
// exact destination; Tier 2 structured shot runs a zero-tool schema-bound
// session whose endpoint and default model belong to the harness itself.
// Selection is fail-closed: an unproven seal, attestation, output schema or
// ambiguous multi-model catalog never falls back to a guessed destination.
import type { ModelCatalogView } from "agents-hub";
import {
  DEFAULT_TURN_TIMEOUT_MS,
  DestinationChanged,
  HubRefusal,
  completeDestination,
  discoverHarnesses,
  exactDestination,
  listModels,
  openSession,
  type HarnessCandidate,
  type HarnessDiscovery,
  type DiscoveryFailureReason,
  type DiscoveryFailureView,
  type HostDestination,
  type HubLike,
  type HubTurnInput,
  type ModelCatalogResult,
  type ModelChoice,
  type ProfileBindingInfo,
  type ResolvedDestination,
  type RoleFrameRequest,
} from "../reasoning/hub";
import { sanitizeDestination } from "./destination";
import type { TurnHost } from "./turn";

export type Tier = "pure_reasoning" | "structured_shot";

/** One exact model a harness catalog names, or the harness's own default when null. */
export interface StructuredModel {
  provider: string | null;
  modelId: string;
}

/** A Tier 1 target: the exact, sealed destination the consent sentence names. */
export interface PureReasoningTarget extends HostDestination {
  tier: "pure_reasoning";
  harness?: string;
}

/** A Tier 2 target: honest harness/managed endpoint attribution with no host or base URL. */
export interface StructuredShotTarget {
  tier: "structured_shot";
  harness: string;
  /** The chosen model, or null when the harness's default model applies. */
  model: StructuredModel | null;
  /** Every structured shot runs under the closed zero-tool permission mode. */
  permissionMode: "denyAll";
}

export type ConsentTarget = PureReasoningTarget | StructuredShotTarget;

function recordOf(value: unknown): Record<string, unknown> | null {
  return value !== null && typeof value === "object" && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : null;
}

/** Validates a Tier 2 target, refusing any fabricated endpoint or incomplete disclosure. */
export function structuredShotTarget(value: unknown): StructuredShotTarget | null {
  const record = recordOf(value);
  if (record === null || record.tier !== "structured_shot") return null;
  if (typeof record.harness !== "string" || record.harness.trim().length === 0) return null;
  if (record.permissionMode !== "denyAll") return null;
  // A structured shot never carries a host or base URL; its endpoint is harness-managed.
  if ("host" in record || "baseUrl" in record) return null;
  const model = record.model;
  if (model !== null) {
    const entry = recordOf(model);
    if (entry === null) return null;
    if (typeof entry.modelId !== "string" || entry.modelId.length === 0) return null;
    if (entry.provider !== null && (typeof entry.provider !== "string" || entry.provider.length === 0)) {
      return null;
    }
    if ("host" in entry || "baseUrl" in entry) return null;
    return {
      tier: "structured_shot",
      harness: record.harness,
      model: { provider: entry.provider as string | null, modelId: entry.modelId },
      permissionMode: "denyAll",
    };
  }
  return {
    tier: "structured_shot",
    harness: record.harness,
    model: null,
    permissionMode: "denyAll",
  };
}

// Closed schemas only: structured-output providers reject oneOf/const, open
// objects, and optional declared properties. Reject them before any send.
export function strictOutputSchema(schema: unknown): boolean {
  return strictSchema(schema, true);
}

function strictSchema(value: unknown, root: boolean): boolean {
  const rule = recordOf(value);
  if (rule === null) return false;
  if (root && rule.type !== "object") return false;
  // Closed vocabulary only: unions, references and constants are refused at every depth.
  if ("oneOf" in rule || "anyOf" in rule || "allOf" in rule || "$ref" in rule || "const" in rule) {
    return false;
  }
  const rawType = rule.type;
  const types = typeof rawType === "string" ? [rawType] : Array.isArray(rawType) ? rawType : [];
  if (types.length === 0 || types.some((entry) => typeof entry !== "string")) return false;
  const objectAllowed = types.includes("object");
  const objectMembers = rule.properties !== undefined ||
    rule.required !== undefined ||
    rule.additionalProperties !== undefined;
  if (objectMembers && !objectAllowed) return false;
  if (objectAllowed) {
    if (rule.additionalProperties !== false) return false;
    const properties = recordOf(rule.properties);
    if (properties === null) return false;
    const required = rule.required;
    if (!Array.isArray(required) || required.some((key) => typeof key !== "string")) return false;
    const keys = Object.keys(properties);
    if (keys.some((key) => !required.includes(key))) return false;
    if (required.some((key) => !Object.hasOwn(properties, key))) return false;
    for (const member of Object.values(properties)) {
      if (!strictSchema(member, false)) return false;
    }
  }
  if (rule.items !== undefined) {
    if (Array.isArray(rule.items) || !strictSchema(rule.items, false)) return false;
  }
  return true;
}

export type TierRefusalCode =
  | "HOST_AUTH_UNAVAILABLE"
  | "UNTRUSTED_FILE"
  | "NOT_INSTALLED"
  | "PROBE_FAILED"
  | "CAPABILITY_UNPROVEN"
  | "UNKNOWN_MODEL"
  | "UNSUPPORTED";

export interface TierRefusal {
  kind: "refused";
  code: TierRefusalCode;
  message: string;
  /** Sanitized discovery failure category when reported by discovery. */
  reason?: DiscoveryFailureReason;
}

function refused(
  code: TierRefusalCode,
  message: string,
  reason?: DiscoveryFailureReason,
): TierRefusal {
  return reason === undefined ? { kind: "refused", code, message } : { kind: "refused", code, message, reason };
}

function failureReasonFor(
  rows: readonly DiscoveryFailureView[],
  entry?: string,
): DiscoveryFailureReason | undefined {
  const match = entry === undefined ? rows[0] : rows.find((row) => row.entry === entry);
  return match?.reason;
}

export interface PureReasoningPlan {
  tier: "pure_reasoning";
  candidate: HarnessCandidate;
  binding: ProfileBindingInfo;
  destination: ResolvedDestination;
  target: PureReasoningTarget;
  catalog: ModelCatalogResult;
}

export interface StructuredShotPlan {
  tier: "structured_shot";
  candidate: HarnessCandidate;
  binding: ProfileBindingInfo;
  /** The chosen model, or null for the harness default when >1 models exist. */
  model: ModelChoice | null;
  /** Catalog choices for the picker; null when the harness exposes no catalog. */
  catalog: ModelCatalogResult | null;
  target: StructuredShotTarget;
}

export type TierPlan = PureReasoningPlan | StructuredShotPlan;

export type TierChoice =
  | { kind: "selected"; plan: TierPlan }
  | { kind: "needs_model"; tier: Tier; harness: string; choices: ModelChoice[] }
  | TierRefusal;

export interface TierRequest {
  /** Preferred tier; omit to prefer Tier 1 and fall back to Tier 2. */
  tier?: Tier;
  /** Canonical harness entry when the user selected one. */
  harness?: string;
  /** Exact model to use; a single-model catalog auto-selects without it. */
  preferred?: { provider?: string | null; modelId: string };
}

/** The ready profile row when the candidate may use this tier, or the fail-closed reason. */
export function tierRejection(candidate: HarnessCandidate, tier: Tier): TierRefusal | null {
  const binding = candidate.bindings.find((row) => row.profile === tier && row.status === "ready");
  if (binding === undefined) {
    return refused("UNSUPPORTED", `the ${tier} profile is not ready on ${candidate.harness}`);
  }
  if (tier === "pure_reasoning") {
    if (
      candidate.pureReasoningSupport.zeroToolSeal !== "supported" ||
      candidate.pureReasoningSupport.destinationAttestation !== "supported"
    ) {
      return refused("CAPABILITY_UNPROVEN", "the pure-reasoning seal or destination attestation is not supported");
    }
  } else if (binding.structuredShotSupport.outputSchema !== "supported") {
    return refused("CAPABILITY_UNPROVEN", "the structured-shot output schema support is not proven");
  }
  if (candidate.hostAuth === "unavailable" || binding.hostAuth === "unavailable") {
    return refused("HOST_AUTH_UNAVAILABLE", "the harness host authentication is unavailable");
  }
  return null;
}

function matchesPreferred(choice: ModelChoice, preferred: NonNullable<TierRequest["preferred"]>): boolean {
  if (choice.modelId !== preferred.modelId) return false;
  if (preferred.provider === undefined || preferred.provider === null) return true;
  return choice.provider === preferred.provider;
}

function catalogRefusal(error: unknown): TierRefusal | null {
  if (error instanceof HubRefusal) {
    if (error.code === "HOST_AUTH_UNAVAILABLE" || error.code === "UNTRUSTED_FILE") {
      return refused(error.code, "the harness catalog could not be read");
    }
  }
  return null;
}

async function attemptPureReasoning(
  hub: HubLike,
  candidate: HarnessCandidate,
  binding: ProfileBindingInfo,
  preferred: TierRequest["preferred"],
): Promise<TierChoice> {
  let catalog: ModelCatalogResult;
  try {
    catalog = await listModels(hub, candidate.runtime);
  } catch (error) {
    return catalogRefusal(error) ?? refused("CAPABILITY_UNPROVEN", "the model catalog could not be read");
  }
  const exact: { choice: ModelChoice; destination: ResolvedDestination }[] = [];
  for (const choice of catalog.choices) {
    const destination = exactDestination(choice);
    if (destination !== null) exact.push({ choice, destination });
  }
  let chosen: { choice: ModelChoice; destination: ResolvedDestination } | null = null;
  if (preferred !== undefined) {
    const matches = exact.filter(({ choice }) => matchesPreferred(choice, preferred));
    if (matches.length === 0) {
      return refused("UNKNOWN_MODEL", "the selected model has no exact destination in the catalog");
    }
    if (matches.length > 1) {
      return {
        kind: "needs_model",
        tier: "pure_reasoning",
        harness: candidate.harness,
        choices: matches.map(({ choice }) => choice),
      };
    }
    chosen = matches[0];
  } else if (exact.length === 1) {
    chosen = exact[0];
  } else if (exact.length > 1) {
    return {
      kind: "needs_model",
      tier: "pure_reasoning",
      harness: candidate.harness,
      choices: exact.map(({ choice }) => choice),
    };
  }
  if (chosen === null) {
    return refused("CAPABILITY_UNPROVEN", "the harness catalog names no exact destination");
  }
  const safe = sanitizeDestination(chosen.destination);
  if (safe === null) {
    return refused("CAPABILITY_UNPROVEN", "the destination has no origin host");
  }
  const target: PureReasoningTarget = {
    tier: "pure_reasoning",
    harness: candidate.harness,
    ...safe,
  };
  return {
    kind: "selected",
    plan: {
      tier: "pure_reasoning",
      candidate,
      binding,
      destination: chosen.destination,
      target,
      catalog,
    },
  };
}

async function attemptStructuredShot(
  hub: HubLike,
  candidate: HarnessCandidate,
  binding: ProfileBindingInfo,
  preferred: TierRequest["preferred"],
): Promise<TierChoice> {
  let catalog: ModelCatalogResult | null = null;
  try {
    catalog = await listModels(hub, candidate.runtime);
  } catch (error) {
    const refusal = catalogRefusal(error);
    if (refusal !== null) return refusal;
  }
  const choices = catalog === null
    ? []
    : catalog.choices.filter((choice) => choice.provider.length > 0 && choice.modelId.length > 0);
  // A read-only catalog only means the consumer cannot edit the endpoint; a
  // binding that accepts a model override still exposes every listed model.
  const selectable = catalog !== null && binding.supportsModelSelection;
  let chosen: ModelChoice | null = null;
  if (preferred !== undefined) {
    if (!selectable) {
      return refused("UNSUPPORTED", "the harness catalog does not allow model selection");
    }
    const matches = choices.filter((choice) => matchesPreferred(choice, preferred));
    if (matches.length === 0) {
      return refused("UNKNOWN_MODEL", "the selected model is not in the harness catalog");
    }
    if (matches.length > 1) {
      return {
        kind: "needs_model",
        tier: "structured_shot",
        harness: candidate.harness,
        choices: matches,
      };
    }
    chosen = matches[0];
  } else if (selectable && choices.length === 1) {
    chosen = choices[0];
  }
  // More than one selectable model: the picker exposes the catalog and the harness
  // default remains the honest, disclosed choice until the user picks an exact
  // model. A binding without model selection never names an override.
  const target = structuredShotTarget({
    tier: "structured_shot",
    harness: candidate.harness,
    model: chosen === null ? null : { provider: chosen.provider, modelId: chosen.modelId },
    permissionMode: "denyAll",
  });
  if (target === null) {
    return refused("UNSUPPORTED", "the structured-shot target is incomplete");
  }
  return {
    kind: "selected",
    plan: {
      tier: "structured_shot",
      candidate,
      binding,
      model: chosen,
      catalog,
      target,
    },
  };
}

function rankRefusal(refusal: TierRefusal): number {
  switch (refusal.code) {
    case "UNKNOWN_MODEL":
      return 7;
    case "UNTRUSTED_FILE":
      return 6;
    case "HOST_AUTH_UNAVAILABLE":
      return 5;
    case "CAPABILITY_UNPROVEN":
      return 4;
    case "PROBE_FAILED":
      return 3;
    case "NOT_INSTALLED":
      return 2;
    default:
      return 1;
  }
}

function bestRefusal(current: TierRefusal | null, next: TierRefusal): TierRefusal {
  return current === null || rankRefusal(next) > rankRefusal(current) ? next : current;
}

/**
 * Selects one execution plan from a discovery report: Tier 1 is preferred when
 * its seal and destination attestation are supported, else Tier 2; an explicit
 * tier is honored. Unsupported, ambiguous or unverified combinations return a
 * refusal and let no destination be fabricated.
 */
export async function selectTier(
  hub: HubLike,
  discovery: HarnessDiscovery,
  request: TierRequest = {},
): Promise<TierChoice> {
  const wantedHarness = request.harness;
  const candidates = wantedHarness === undefined
    ? discovery.candidates
    : discovery.candidates.filter((candidate) => candidate.harness === wantedHarness);
  if (wantedHarness !== undefined && candidates.length === 0) {
    if (discovery.untrusted.includes(wantedHarness)) {
      return refused(
        "UNTRUSTED_FILE",
        "the harness file is not trusted",
        failureReasonFor(discovery.untrustedReasons, wantedHarness),
      );
    }
    if (discovery.notInstalled.includes(wantedHarness)) {
      return refused("NOT_INSTALLED", "the harness is not installed");
    }
    if (discovery.probeFailed.includes(wantedHarness)) {
      return refused(
        "PROBE_FAILED",
        "the harness runtime probe failed",
        failureReasonFor(discovery.probeFailedReasons, wantedHarness),
      );
    }
    return refused("UNSUPPORTED", "the harness is not ready");
  }
  const tiers: Tier[] = request.tier === undefined
    ? ["pure_reasoning", "structured_shot"]
    : [request.tier];
  let refusal: TierRefusal | null = null;
  for (const tier of tiers) {
    for (const candidate of candidates) {
      const rejected = tierRejection(candidate, tier);
      if (rejected !== null) {
        refusal = bestRefusal(refusal, rejected);
        continue;
      }
      const binding = candidate.bindings.find((row) => row.profile === tier && row.status === "ready");
      if (binding === undefined) continue;
      const attempt = tier === "pure_reasoning"
        ? await attemptPureReasoning(hub, candidate, binding, request.preferred)
        : await attemptStructuredShot(hub, candidate, binding, request.preferred);
      if (attempt.kind === "selected" || attempt.kind === "needs_model") return attempt;
      refusal = bestRefusal(refusal, attempt);
    }
  }
  if (refusal !== null) return refusal;
  if (candidates.length === 0) {
    if (discovery.untrusted.length > 0) {
      return refused(
        "UNTRUSTED_FILE",
        "a discovered harness file is not trusted",
        failureReasonFor(discovery.untrustedReasons),
      );
    }
    if (discovery.notInstalled.length > 0) {
      return refused("NOT_INSTALLED", "no usable harness is installed");
    }
    if (discovery.probeFailed.length > 0) {
      return refused(
        "PROBE_FAILED",
        "no harness runtime probe succeeded",
        failureReasonFor(discovery.probeFailedReasons),
      );
    }
  }
  return refused("UNSUPPORTED", "no ready harness supports the requested tier");
}

/** Opens a hub boundary read by the caller and selects one tier without sending a prompt. */
export async function resolveTier(
  hub: HubLike,
  request: TierRequest = {},
): Promise<TierChoice> {
  return selectTier(hub, await discoverHarnesses(hub), request);
}

/** One ready harness/tier/model choice with the exact launch plan behind it. */
export interface TierTargetPlan {
  entry: string;
  tier: Tier;
  target: ConsentTarget;
  /** The exact launch destination for Tier 1 choices. */
  destination?: ResolvedDestination;
  plan: TierPlan;
}

export interface TargetDiscovery {
  targets: TierTargetPlan[];
  refusal: TierRefusal | null;
}

function targetPlanOf(plan: TierPlan): TierTargetPlan {
  return {
    entry: plan.candidate.harness,
    tier: plan.tier,
    target: plan.target,
    ...(plan.tier === "pure_reasoning" ? { destination: plan.destination } : {}),
    plan,
  };
}

/**
 * Enumerates every ready harness/tier/model choice from one discovery pass.
 * Tier 1 choices carry their exact destination; Tier 2 choices carry their
 * honest structured target. A read-only catalog exposes every catalog model
 * when the binding's `supportsModelSelection` is true, alongside the harness default.
 */
export async function discoverTargets(
  hub: HubLike,
  request: Pick<TierRequest, "harness" | "tier"> = {},
): Promise<TargetDiscovery> {
  const discovery = await discoverHarnesses(hub);
  const wantedHarness = request.harness;
  const candidates = wantedHarness === undefined
    ? discovery.candidates
    : discovery.candidates.filter((candidate) => candidate.harness === wantedHarness);
  if (candidates.length === 0) {
    const choice = await selectTier(hub, discovery, request);
    return {
      targets: [],
      refusal: choice.kind === "refused"
        ? choice
        : refused("UNSUPPORTED", "no ready harness supports the requested tier"),
    };
  }
  const tiers: Tier[] = request.tier === undefined
    ? ["pure_reasoning", "structured_shot"]
    : [request.tier];
  // One listed catalog serves every tier and model offered for that runtime.
  const catalogs = new Map<string, Promise<ModelCatalogView>>();
  const cachedHub: HubLike = {
    discover: () => hub.discover(),
    inspectProfile: (runtime, profile) => hub.inspectProfile(runtime, profile),
    listModels(runtime) {
      const key = runtime.handle;
      let pending = catalogs.get(key);
      if (pending === undefined) {
        pending = hub.listModels(runtime);
        catalogs.set(key, pending);
      }
      return pending;
    },
    openSession: (runtime, contract) => hub.openSession(runtime, contract),
    close: () => hub.close(),
  };
  // Each candidate's catalog is read concurrently so an unconfigured runtime
  // that waits on its own timeout never stalls the ready harnesses behind it.
  const perCandidate = await Promise.all(candidates.map(async (candidate) => {
    const found: TierTargetPlan[] = [];
    let best: TierRefusal | null = null;
    const collect = (choice: TierChoice) => {
      if (choice.kind === "selected") {
        found.push(targetPlanOf(choice.plan));
        return;
      }
      if (choice.kind === "refused") best = bestRefusal(best, choice);
    };
    for (const tier of tiers) {
      const first = await selectTier(cachedHub, discovery, { tier, harness: candidate.harness });
      if (first.kind === "needs_model") {
        for (const model of first.choices) {
          collect(await selectTier(cachedHub, discovery, {
            tier,
            harness: candidate.harness,
            preferred: { provider: model.provider, modelId: model.modelId },
          }));
        }
        continue;
      }
      collect(first);
      if (
        first.kind === "selected" &&
        first.plan.tier === "structured_shot" &&
        first.plan.model === null &&
        first.plan.catalog !== null &&
        first.plan.binding.supportsModelSelection
      ) {
        const models = first.plan.catalog.choices.filter(
          (choice) => choice.provider.length > 0 && choice.modelId.length > 0,
        );
        if (models.length > 1) {
          for (const model of models) {
            collect(await selectTier(cachedHub, discovery, {
              tier,
              harness: candidate.harness,
              preferred: { provider: model.provider, modelId: model.modelId },
            }));
          }
        }
      }
    }
    return { found, best };
  }));
  const targets: TierTargetPlan[] = [];
  let refusal: TierRefusal | null = null;
  for (const row of perCandidate) {
    targets.push(...row.found);
    if (row.best !== null) refusal = bestRefusal(refusal, row.best);
  }
  return {
    targets,
    refusal: targets.length > 0
      ? null
      : refusal ?? refused("UNSUPPORTED", "no ready harness supports the requested tier"),
  };
}

/** Resolves one previously discovered target back to its exact plan, refusing any drift. */
export async function resolveTierTarget(hub: HubLike, target: ConsentTarget): Promise<TierPlan> {
  const request: TierRequest = target.tier === "structured_shot"
    ? {
        tier: "structured_shot",
        harness: target.harness,
        ...(target.model === null
          ? {}
          : { preferred: { provider: target.model.provider, modelId: target.model.modelId } }),
      }
    : {
        tier: "pure_reasoning",
        ...(target.harness === undefined ? {} : { harness: target.harness }),
        preferred: { provider: target.provider, modelId: target.id },
      };
  const choice = await resolveTier(hub, request);
  if (choice.kind === "refused") throw new HubRefusal(choice.code, choice.message);
  if (choice.kind !== "selected") {
    throw new HubRefusal("UNSUPPORTED", "the selected target is ambiguous");
  }
  const plan = choice.plan;
  if (target.tier === "pure_reasoning") {
    if (plan.tier !== "pure_reasoning") {
      throw new DestinationChanged("DESTINATION_CHANGED", "the selected tier changed");
    }
    const current = plan.target;
    if (
      current.host !== target.host || current.provider !== target.provider ||
      current.id !== target.id || current.api !== target.api ||
      (target.harness !== undefined && current.harness !== target.harness)
    ) {
      throw new DestinationChanged("DESTINATION_CHANGED", "the selected destination changed");
    }
    return plan;
  }
  const expected = structuredShotTarget(target);
  const current = plan.tier === "structured_shot" ? structuredShotTarget(plan.target) : null;
  if (
    expected === null || current === null ||
    current.harness !== expected.harness || current.permissionMode !== expected.permissionMode ||
    (current.model === null || expected.model === null
      ? current.model !== expected.model
      : current.model.provider !== expected.model.provider ||
        current.model.modelId !== expected.model.modelId)
  ) {
    throw new DestinationChanged("DESTINATION_CHANGED", "the selected target changed");
  }
  return plan;
}

/** The Tier 2 prompt: the fixed system prompt is embedded, never sent as instructions. */
export function structuredShotPrompt(
  request: Pick<RoleFrameRequest, "systemPrompt" | "payload">,
): string {
  return `${request.systemPrompt}\n\n${request.payload}`;
}

/**
 * The turn input for one tier. Tier 2 embeds the system prompt in `prompt`
 * without setting `instructions` for uniform framing (even when the upstream
 * module accepts `instructions` on `structured_shot`); Tier 1 sends the
 * payload as `prompt` and the system prompt as `instructions`.
 */
export function turnInputForTier(
  tier: Tier,
  request: RoleFrameRequest,
  consent?: ResolvedDestination,
): HubTurnInput {
  if (tier === "structured_shot") {
    return { prompt: structuredShotPrompt(request), outputSchema: request.outputSchema };
  }
  if (!completeDestination(consent)) {
    throw new HubRefusal("CONSENT_MISSING", "the consent destination is incomplete");
  }
  return {
    instructions: request.systemPrompt,
    prompt: request.payload,
    outputSchema: request.outputSchema,
    consent,
  };
}

export interface TierHostOptions {
  timeoutMs?: number;
  cwd?: string;
}

/**
 * Opens the hub session for one selected tier and wraps it as the driver's
 * host. The caller keeps ownership of `hub`; `host.close()` closes only the
 * session and validates its reclaim proof.
 */
export async function openTierSessionHost(
  hub: HubLike,
  plan: TierPlan,
  options: TierHostOptions = {},
): Promise<TurnHost> {
  if (plan.tier === "structured_shot" && structuredShotTarget(plan.target) === null) {
    throw new HubRefusal("INVALID_INPUT", "the structured-shot target is incomplete");
  }
  if (plan.tier === "pure_reasoning" && !completeDestination(plan.destination)) {
    throw new HubRefusal("CONSENT_MISSING", "the consent destination is incomplete");
  }
  // A host-managed provider is the host account's destination, never a provider override.
  const model = plan.tier === "structured_shot" && plan.model !== null
    ? {
        ...(plan.binding.supportsModelProvider && plan.model.providerKind === "real"
          ? { provider: plan.model.provider }
          : {}),
        modelId: plan.model.modelId,
      }
    : undefined;
  const session = await openSession(hub, plan.candidate.runtime, {
    profile: plan.tier,
    permissionMode: "denyAll",
    timeoutMs: options.timeoutMs ?? DEFAULT_TURN_TIMEOUT_MS,
    ...(model === undefined ? {} : { model }),
    ...(options.cwd === undefined || options.cwd.length === 0 ? {} : { cwd: options.cwd }),
  });
  const structured = plan.tier === "structured_shot" ? plan.target : undefined;
  const prepare = plan.tier === "pure_reasoning"
    ? async (): Promise<ResolvedDestination> => {
        const choice = await resolveTier(hub, {
          tier: "pure_reasoning",
          harness: plan.candidate.harness,
          preferred: { provider: plan.destination.provider, modelId: plan.destination.modelId },
        });
        if (choice.kind === "refused") throw new HubRefusal(choice.code, choice.message);
        if (
          choice.kind !== "selected" ||
          choice.plan.tier !== "pure_reasoning" ||
          choice.plan.target.host !== plan.target.host ||
          choice.plan.target.provider !== plan.target.provider ||
          choice.plan.target.id !== plan.target.id ||
          choice.plan.target.api !== plan.target.api
        ) {
          throw new HubRefusal("PRELUDE_MODEL_UNREADABLE", "the destination could not be verified");
        }
        return { ...choice.plan.destination };
      }
    : undefined;
  return {
    harness: plan.candidate.harness,
    ...(structured === undefined ? {} : { structured }),
    prepare: prepare ?? (async () => {
      throw new HubRefusal("UNSUPPORTED", "a structured shot attests no host destination");
    }),
    async prompt(request, _callId, onWritten) {
      const input = turnInputForTier(
        plan.tier,
        request,
        plan.tier === "pure_reasoning" ? plan.destination : undefined,
      );
      const result = await session.turn(input, undefined, onWritten);
      return {
        text: result.text,
        delivery: result.delivery,
        stopReason: result.stopReason,
        usage: result.usage,
        frames: result.frames,
      };
    },
    cancel: () => session.cancel(),
    close: () => session.close().then(() => undefined),
  };
}

