import { signal } from "nsh";
import type { IngestStatusView, MindHandle, MindInfo, ProfileView } from "mindcore";
import { batchDigest, bindConsent, consentSentence, pinnedDigest, sameBinding } from "../analysis/consent";
import type { ConsentBinding } from "../analysis/consent";
import { sanitizeDestination } from "../analysis/destination";
import { driveRun, type DrivePlan, type RunOutcome } from "../analysis/driver";
import {
  discoverTargets,
  openTierSessionHost,
  resolveTierTarget,
  type ConsentTarget,
  type PureReasoningTarget,
} from "../analysis/tiers";
import type { TurnHost } from "../analysis/turn";
import {
  closeHub,
  completeDestination,
  DestinationChanged,
  HubRefusal,
  isDiscoveryFailureReason,
  openHub,
  type DiscoveryFailureReason,
  type HubLike,
  type ResolvedDestination,
} from "../reasoning/hub";
import type { Identify, Preview } from "../intake/preview";
import {
  choiceKey,
  failureSentence,
  normalizeChoice,
  selectorOf,
  UNKNOWN_DESTINATION,
  type ConsentBatch,
  type ConsentChoice,
  type ConsentOffer,
} from "./consent";
import type { PreferenceStore } from "./harness";
import { isReadOnlySecondary, READ_ONLY_WRITE_REFUSED } from "./minds";
import type { MindEntry, UseClient } from "./minds";
import { alreadyAnalyzedBar, readRun, runBarOf, unreadableBar } from "./run";
import type { RunBarInput, RunBarModel } from "./run";

/** One selectable target returned by a host, with the exact launch destination for Tier 1. */
export interface HostChoice extends ConsentChoice {
  destination?: ResolvedDestination;
}

/** A richer discovery result: offered targets or a refusal code for the UI to sanitize. */
export interface HostDiscovery {
  choices: readonly HostChoice[];
  failure?: string | null;
  failureReason?: DiscoveryFailureReason | null;
}

export type WindowDiscovery = ResolvedDestination | HostDiscovery | null;

export interface WindowHost {
  pick(source: "folder" | "zip", identify: Identify): Promise<Preview | null>;
  discover(): Promise<WindowDiscovery>;
  /** Legacy single-destination entry; production uses `startTarget` for every tier. */
  start?(destination: ResolvedDestination, runId: string, target?: ConsentTarget): Promise<TurnHost>;
  /** Entry for every discovered Tier 1 or Tier 2 target. */
  startTarget?(target: ConsentTarget, runId: string): Promise<TurnHost>;
}

export interface WindowHostOptions {
  /** Working directory for the hub boundary; empty uses the host's temporary directory. */
  cwd: string;
  pick: WindowHost["pick"];
  /** Opens one hub boundary; tests may supply a fake. */
  connect?: (cwd: string) => Promise<HubLike>;
}

function discoveryFailure(error: unknown): string {
  if (error instanceof HubRefusal) {
    if (
      error.code === "HOST_AUTH_UNAVAILABLE" || error.code === "UNTRUSTED_FILE" ||
      error.code === "DESTINATION_CHANGED" || error.code === "UPSTREAM_CHANGED"
    ) {
      return error.code;
    }
  }
  return "REFUSED";
}

/**
 * The production window host: discovery enumerates every ready harness, tier
 * and selectable model through the tier layer, and start opens one tier session
 * host for the exact target the user approved. The hub boundary lives for the
 * session and closes with it.
 */
export function createWindowHost(options: WindowHostOptions): WindowHost {
  const connect = options.connect ?? ((cwd: string) => openHub({ cwd }));
  async function discover(): Promise<HostDiscovery> {
    let hub: HubLike | null = null;
    try {
      hub = await connect(options.cwd);
      const found = await discoverTargets(hub);
      if (found.targets.length === 0) {
        return {
          choices: [],
          failure: found.refusal?.code ?? "REFUSED",
          ...(found.refusal?.reason === undefined ? {} : { failureReason: found.refusal.reason }),
        };
      }
      return {
        choices: found.targets.map(({ entry, tier, target, destination }) => ({
          entry,
          tier,
          target,
          ...(destination === undefined ? {} : { destination }),
        })),
      };
    } catch (error) {
      return { choices: [], failure: discoveryFailure(error) };
    } finally {
      if (hub !== null) {
        try {
          await closeHub(hub);
        } catch {
          // Reading discovery never leaks a disposal failure.
        }
      }
    }
  }
  async function startTarget(target: ConsentTarget): Promise<TurnHost> {
    const hub = await connect(options.cwd);
    let opened: TurnHost | null = null;
    try {
      const plan = await resolveTierTarget(hub, target);
      opened = await openTierSessionHost(hub, plan, { cwd: options.cwd });
      const worker = opened;
      // The initial preflight reuses the destination just resolved for this
      // target; every later preflight asks the hub again before a send.
      let initial = plan.tier === "pure_reasoning" ? { ...plan.destination } : null;
      return {
        ...(worker.harness === undefined ? {} : { harness: worker.harness }),
        ...(worker.structured === undefined ? {} : { structured: worker.structured }),
        async prepare() {
          if (initial !== null) {
            const destination = initial;
            initial = null;
            return destination;
          }
          return worker.prepare();
        },
        prompt: (frame, id, onWritten) => worker.prompt(frame, id, onWritten),
        cancel: async () => {
          await worker.cancel?.();
        },
        async close() {
          let failure: unknown = NO_FAILURE;
          try {
            await worker.close();
          } catch (error) {
            failure = error;
          }
          try {
            await closeHub(hub);
          } catch (error) {
            if (failure === NO_FAILURE) failure = error;
          }
          if (failure !== NO_FAILURE) throw failure;
        },
      };
    } catch (error) {
      if (opened !== null) {
        try {
          await opened.close();
        } catch {
          // Keep the original failure; the hub boundary is released below.
        }
      }
      try {
        await closeHub(hub);
      } catch {
        // Keep the original failure.
      }
      throw error;
    }
  }
  return { pick: options.pick, discover, startTarget };
}

const NO_FAILURE = Symbol("no-failure");

type Defined = MindEntry & { definition: ProfileView };
interface Page {
  id: string;
  run: IngestStatusView | null;
  runs: number;
  bar: RunBarModel | null;
  revision: number;
  trusted: boolean;
}
interface LaunchOption {
  choice: ConsentChoice;
  destination: ResolvedDestination | null;
}
interface NormalizedDiscovery {
  offer: ConsentOffer | null;
  launch: Map<string, LaunchOption>;
}
interface Confirmation {
  mind: Defined;
  runId: string;
  plan: DrivePlan;
  count: number;
  launch: LaunchOption;
  binding: ConsentBinding;
}
interface Notice {
  sentence: string;
  approval?: Confirmation;
}

const CHANGED = "分析去向、定义或材料已变更，请重新确认。";
const FAILED = "未能开始分析，请重新导入材料。";
const RESUME_FAILED = "未能继续分析，请再试一次。";
const REFUSED = "无法确认分析去向，这次请求没有发出。已完成的分析不受影响。";

function matches(a: ResolvedDestination, b: ResolvedDestination) {
  return a.provider === b.provider && a.modelId === b.modelId && a.api === b.api && a.baseUrl === b.baseUrl;
}

function sameLaunch(left: LaunchOption, right: LaunchOption): boolean {
  if (choiceKey(left.choice) !== choiceKey(right.choice)) return false;
  if (left.destination === null || right.destination === null) {
    return left.destination === null && right.destination === null;
  }
  return matches(left.destination, right.destination);
}

/**
 * Maps either the legacy single destination or a multi-target discovery report
 * into sanitized UI choices and launchable targets. Invalid targets are frozen
 * out; any refusal code is kept only for mapping to a fixed sentence.
 */
function normalizeDiscovery(discovery: WindowDiscovery, host: WindowHost): NormalizedDiscovery {
  const launch = new Map<string, LaunchOption>();
  if (discovery === null) return { offer: null, launch };
  if ("choices" in discovery) {
    const choices: ConsentChoice[] = [];
    const rawFailure = discovery.failure ?? null;
    const rawReason = discovery.failureReason ?? null;
    const failureReason = isDiscoveryFailureReason(rawReason) ? rawReason : null;
    const failure = rawFailure === "HOST_AUTH_UNAVAILABLE" || rawFailure === "UNTRUSTED_FILE" ||
        rawFailure === "DESTINATION_CHANGED" || rawFailure === "UPSTREAM_CHANGED" ||
        rawFailure === "PROBE_FAILED"
      ? rawFailure
      : rawFailure === null ? null : "REFUSED";
    for (const raw of discovery.choices ?? []) {
      const choice = normalizeChoice(raw);
      if (choice === null) continue;
      let destination: ResolvedDestination | null = null;
      if (choice.tier === "pure_reasoning") {
        if (raw.destination !== undefined) {
          if (!completeDestination(raw.destination) || sanitizeDestination(raw.destination) === null) continue;
          const target = choice.target as PureReasoningTarget;
          const safe = sanitizeDestination(raw.destination)!;
          if (
            safe.host !== target.host || safe.provider !== target.provider ||
            safe.id !== target.id || safe.api !== target.api
          ) {
            continue;
          }
          if (host.startTarget === undefined && host.start === undefined) continue;
          destination = raw.destination;
        } else if (host.startTarget === undefined) {
          continue;
        }
      } else if (host.startTarget === undefined) {
        continue;
      }
      const key = choiceKey(choice);
      if (key === "" || launch.has(key)) continue;
      launch.set(key, { choice, destination });
      choices.push(choice);
    }
    if (choices.length === 0) {
      return {
        offer: {
          choices: [],
          failure: failure ?? "UNSUPPORTED",
          ...(failureReason === null ? {} : { failureReason }),
        },
        launch,
      };
    }
    return { offer: { choices, failure: null }, launch };
  }
  if (host.start === undefined && host.startTarget === undefined) return { offer: null, launch };
  if (!completeDestination(discovery)) return { offer: null, launch };
  const safe = sanitizeDestination(discovery);
  if (safe === null) return { offer: null, launch };
  const target: PureReasoningTarget = { tier: "pure_reasoning", ...safe };
  const choice = normalizeChoice({ entry: "local", tier: "pure_reasoning", target });
  if (choice === null) return { offer: null, launch };
  const key = choiceKey(choice);
  launch.set(key, { choice, destination: { ...discovery } });
  return { offer: { choices: [choice], failure: null }, launch };
}

async function startWorker(host: WindowHost, option: LaunchOption, runId: string): Promise<TurnHost> {
  if (host.startTarget !== undefined) {
    return host.startTarget(option.choice.target, runId);
  }
  if (option.choice.tier === "structured_shot" || option.destination === null || host.start === undefined) {
    throw new Error("No host entry for this target");
  }
  return host.start(option.destination, runId, option.choice.target);
}

export interface WindowFlowOptions {
  /** Persists the one selected harness/model key across launches. */
  preference?: PreferenceStore;
}

export function windowFlow(
  useClient: UseClient,
  host: WindowHost,
  updateProduction: (info: MindInfo) => void,
  options: WindowFlowOptions = {},
) {
  const active = signal<ReadonlySet<string>>(new Set());
  const page = signal<Page | null>(null);
  const notice = signal<Notice | null>(null);
  // Shared by onboarding, the rail and the import sheet; also the sheet's offer.
  const destination = signal<ConsentOffer | null>(null);
  const discovering = signal(true);
  const selectedKey = signal<string | null>(null);
  const importing = signal(false);
  const preference = options.preference ?? null;
  let discoveryToken = 0;
  let discoveryTask: Promise<void> = Promise.resolve();
  let chosen = false;
  // The persisted 'uncertain' state alone says nothing about the transport.
  const interruptions = new Map<string, Pick<RunBarInput, "cause" | "delivery">>();
  const dismissed = new Map<string, string>();
  const launchFailures = new Map<string, string>();
  const starting = new Set<string>();
  const awaitingRead = new Set<string>();
  let selected: Defined | null = null;
  let launchOptions = new Map<string, LaunchOption>();
  let visit = 0;
  // Browsing another local preview invalidates pickers, not the outcome of an approved launch.
  let intent = 0;
  let approvalToken = 0;
  const previousBatch = signal<string | null>(null);
  let reading = 0;

  async function withMind<T>(id: string, work: (handle: MindHandle) => Promise<T>) {
    return useClient(async (client) => {
      const handle = await client.openMind(id);
      try {
        return await work(handle);
      } finally {
        handle.close();
      }
    });
  }

  function close() {
    visit++;
    approvalToken++;
    importing.set(false);
    notice.set(null);
  }

  function persist(key: string) {
    if (preference === null) return;
    void preference.set(key).catch(() => {
      // A storage refusal keeps the in-memory selection; nothing is disclosed.
    });
  }

  async function runDiscovery(): Promise<void> {
    const token = ++discoveryToken;
    discovering.set(true);
    let discovered: WindowDiscovery = null;
    try {
      discovered = await host.discover();
    } catch {
      discovered = { choices: [], failure: "REFUSED" };
    }
    if (token !== discoveryToken) return;
    const normalized = normalizeDiscovery(discovered, host);
    destination.set(normalized.offer);
    launchOptions = normalized.launch;
    const selector = selectorOf(normalized.offer?.choices ?? [], selectedKey());
    if (selector.selectedKey !== null && selector.selectedKey !== selectedKey()) {
      selectedKey.set(selector.selectedKey);
      persist(selector.selectedKey);
    }
    discovering.set(false);
  }

  function refreshHarnessDiscovery(): Promise<void> {
    const task = runDiscovery();
    discoveryTask = task;
    return task;
  }

  /** Reads the persisted preference, then runs the mount-time read-only discovery. */
  async function startHarnessDiscovery(): Promise<void> {
    if (preference !== null) {
      let stored: string | null = null;
      try {
        stored = await preference.get();
      } catch {
        stored = null;
      }
      if (!chosen && stored !== null && stored !== "") selectedKey.set(stored);
    }
    await refreshHarnessDiscovery();
  }

  /** Preference only: validates against the offered choices, persists it, and sends nothing. */
  function choose(key: string): boolean {
    const offer = destination();
    if (offer === null || selectorOf(offer.choices, key).selectedKey !== key) return false;
    chosen = true;
    if (selectedKey() !== key) {
      selectedKey.set(key);
      persist(key);
    }
    return true;
  }

  function select(mind: Defined | null) {
    intent++;
    previousBatch.set(null);
    close();
    selected = mind;
    page.set(null);
    if (!mind || mind.production.kind === "unavailable") return;
    // A failed final read can leave a previously blank rail summary stale.
    if (mind.production.kind === "blank" && !mind.production.run && !awaitingRead.has(mind.id)) {
      page.set({ id: mind.id, run: null, runs: 0, revision: 0, bar: null, trusted: true });
    } else {
      void refresh(mind, active().has(mind.id));
    }
  }

  function showError(id: string) {
    if (selected?.id !== id) return;
    const current = page();
    page.set(current ? { ...current, trusted: false, bar: unreadableBar() } : {
      id, runs: 0, revision: 0, run: null, trusted: false, bar: unreadableBar(),
    });
  }

  async function refresh(mind: Defined, live: boolean) {
    const turn = ++reading;
    try {
      const next = await withMind(mind.id, async (handle) => {
        const info = handle.info();
        const runs = await handle.listIngestRuns();
        const latest = runs[0];
        const read = latest ? await readRun(handle, latest.runId) : null;
        const result = read ? runBarOf(read, mind.name, {
          live, cause: "closed", ...interruptions.get(read.status.runId),
        }) : null;
        const hidden = (result?.kind === "completed" || result?.kind === "failed") &&
          dismissed.get(mind.id) === latest.runId;
        return { info, runs: runs.length, run: read?.status ?? null, bar: hidden ? null : result };
      });
      if (turn !== reading || selected?.id !== mind.id) return;
      const trusted = !live && next.bar?.kind !== "unreadable";
      if (trusted && awaitingRead.delete(mind.id)) updateProduction(next.info);
      const bar = starting.has(mind.id) || (live && next.bar?.kind !== "running") ? null : next.bar;
      page.set({ id: mind.id, runs: next.runs, run: next.run, bar, trusted, revision: (page()?.revision ?? 0) + 1 });
      return trusted;
    } catch {
      if (turn === reading && !live) showError(mind.id);
    }
  }

  function retry() {
    const mind = selected;
    const current = page();
    if (!mind || current?.bar?.kind !== "unreadable") return;
    page.set({ ...current, bar: null });
    void refresh(mind, false);
  }

  function present(result: Notice) {
    if (!result.approval && (result.sentence === FAILED || result.sentence === RESUME_FAILED) && selected) {
      launchFailures.set(selected.id, result.sentence);
    }
    if (!importing()) {
      notice.set(result);
      return;
    }
    // The open sheet owns the only approval. Never retain a competing batch or its note.
    if (result.sentence === FAILED) previousBatch.set("上一批未能开始分析。");
    else if (result.approval) previousBatch.set("上一批的分析去向已变更，未继续分析。");
    else previousBatch.set(`上一批：${result.sentence}`);
  }

  function closePreview(duplicate: boolean) {
    const closingSheet = importing();
    const dismissedNotice = closingSheet ? null : notice();
    if (notice() || previousBatch()) intent++;
    if (duplicate && importing() && !blocked() && !previousBatch()) {
      page.update((value) => value && { ...value, bar: alreadyAnalyzedBar() });
    }
    close();
    previousBatch.set(null);
    if (closingSheet) {
      const failure = selected && launchFailures.get(selected.id);
      if (failure && !notice()) notice.set({ sentence: failure });
    } else if (dismissedNotice && !dismissedNotice.approval && selected) {
      launchFailures.delete(selected.id);
    }
  }

  function openImport() {
    if (!selected) return;
    close();
    importing.set(true);
  }

  const identify: Identify = async (input) => {
    const mind = selected;
    if (!mind || !importing()) throw new Error("The selection was closed");
    return withMind(mind.id, (handle) => handle.sourceIdentities(input));
  };

  async function pickSource(source: "folder" | "zip") {
    const turn = ++visit;
    const mind = selected;
    if (!mind || !importing()) return null;
    const preview = await host.pick(source, (input) => {
      if (turn !== visit) throw new Error("The selection changed");
      return identify(input);
    });
    if (!preview || turn !== visit) return null;
    // Only a batch with eligible documents needs a fresh harness check. An empty
    // or already-analyzed preview is local to the sheet and must not disturb the
    // shared harness status shown on the rail and onboarding.
    if (preview.documents.some((doc) => doc.eligible)) {
      // Return the local preview at once; the read-only harness check finishes
      // asynchronously in the consent tail and the launch path re-verifies live.
      destination.set(null);
      launchOptions = new Map();
      void refreshHarnessDiscovery();
    }
    return preview;
  }

  function blocked() {
    const current = page();
    return !current || !current.trusted || active().has(current.id) ||
      (current.run !== null && !["completed", "partial", "failed"].includes(current.run.state));
  }

  function confirm(batch: ConsentBatch) {
    const mind = selected;
    const offer = destination();
    if (!mind || !importing() || blocked() || batch.documents.length === 0) return;
    const choice = normalizeChoice(batch.choice);
    if (choice === null) return;
    const key = choiceKey(choice);
    if (offer === null || selectorOf(offer.choices, key).selectedKey !== key) return;
    const option = launchOptions.get(key);
    if (option === undefined) return;
    const binding = bindConsent(choice.target, batchDigest(batch.documents, batch.note), mind.definition.profileDigest);
    return launch({
      mind, binding, runId: crypto.randomUUID(), count: batch.documents.length,
      launch: option,
      plan: { kind: "fresh", documents: batch.documents, sourceNote: batch.note },
    });
  }

  async function requestApproval(
    mind: Defined,
    runId: string,
    plan: DrivePlan,
    changed: boolean,
    code: "DESTINATION_CHANGED" | "UPSTREAM_CHANGED" | null = null,
  ) {
    let count: number;
    let digest: string;
    if (plan.kind === "resume") {
      const run = page()?.run;
      if (!run || run.runId !== runId || page()?.bar?.kind !== "interrupted") return;
      count = run.documents.length;
      digest = pinnedDigest(run.documents);
    } else {
      count = plan.documents.length;
      digest = batchDigest(plan.documents, plan.sourceNote);
    }
    const turn = ++intent;
    const approvalTurn = ++approvalToken;
    present({ sentence: "正在确认分析去向…" });
    const discovered = await host.discover();
    if (turn !== intent || approvalTurn !== approvalToken) return;
    const normalized = normalizeDiscovery(discovered, host);
    if (normalized.offer?.failure) {
      present({ sentence: failureSentence(normalized.offer.failure, normalized.offer.failureReason) });
      return;
    }
    const selector = selectorOf(normalized.offer?.choices ?? [], selectedKey());
    const option = selector.selectedKey === null ? undefined : normalized.launch.get(selector.selectedKey);
    if (selector.choice === null || option === undefined) {
      present({ sentence: plan.kind === "resume" ? REFUSED : UNKNOWN_DESTINATION });
      return;
    }
    const binding = bindConsent(selector.choice.target, digest, mind.definition.profileDigest);
    const sentence = consentSentence(selector.choice.target, {
      documents: count, name: mind.name, sourceNote: plan.kind === "fresh" ? plan.sourceNote : undefined,
    });
    const prefix = changed ? failureSentence(code ?? "DESTINATION_CHANGED") : "";
    present({
      sentence: prefix === "" ? sentence : `${prefix}${sentence}`,
      approval: { mind, binding, count, runId, launch: option, plan },
    });
  }

  function resume() {
    const mind = selected;
    const run = page()?.run;
    if (mind && run && !active().has(mind.id)) void requestApproval(mind, run.runId, { kind: "resume" }, false);
  }

  function approve() {
    const confirmation = notice()?.approval;
    if (!confirmation || selected?.id !== confirmation.mind.id) return;
    if (confirmation.plan.kind === "fresh" ? blocked() : page()?.run?.runId !== confirmation.runId) return;
    void launch(confirmation);
  }

  async function drive(approved: Confirmation, handle: MindHandle): Promise<RunOutcome> {
    const { mind, runId, plan, count, binding, launch: selectedLaunch } = approved;
    const discovered = await host.discover();
    if (discovered === null) return { kind: "unknown_destination", delivery: "blocked" };
    const fresh = normalizeDiscovery(discovered, host);
    const failure = fresh.offer?.failure ?? null;
    if (failure === "DESTINATION_CHANGED" || failure === "UPSTREAM_CHANGED") {
      throw new DestinationChanged(failure, "The discovered destination changed");
    }
    if (failure === "HOST_AUTH_UNAVAILABLE" || failure === "UNTRUSTED_FILE") {
      return { kind: "refused", code: failure, delivery: "blocked" };
    }
    if (failure !== null) return { kind: "unknown_destination", delivery: "blocked" };
    const key = choiceKey(selectedLaunch.choice);
    const next = key === "" ? undefined : fresh.launch.get(key);
    if (next === undefined) {
      if (fresh.offer !== null && fresh.offer.choices.length > 0) {
        throw new DestinationChanged("DESTINATION_CHANGED", "The discovered destination changed");
      }
      return { kind: "unknown_destination", delivery: "blocked" };
    }
    if (!sameLaunch(selectedLaunch, next)) {
      throw new DestinationChanged("DESTINATION_CHANGED", "The discovered destination changed");
    }
    const worker = await startWorker(host, next, runId);
    return driveRun({
      mind: handle, runId, plan,
      host: {
        ...(worker.harness === undefined ? {} : { harness: worker.harness }),
        ...(worker.structured === undefined ? {} : { structured: worker.structured }),
        async prepare() {
          const resolved = await worker.prepare();
          if (next.destination !== null && !matches(resolved, next.destination) && sanitizeDestination(resolved)) {
            throw new DestinationChanged("DESTINATION_CHANGED", "The prepared destination changed");
          }
          return resolved;
        },
        prompt: (frame, id, onWritten) => worker.prompt(frame, id, onWritten),
        close: () => worker.close(),
      },
      approve: (request) => handle.info().id === mind.id && request.documents === count &&
        sameBinding(request.binding, binding),
      async onStep(status) {
        starting.delete(mind.id);
        if (selected?.id !== mind.id) return;
        const current = page();
        if (current?.run?.runId !== runId || current.bar?.kind !== "running") {
          await refresh(mind, true);
          return;
        }
        const progress = status ?? await handle.ingestStatus(runId);
        if (page() !== current || current.run.settledDocuments === progress.settledDocuments) return;
        page.set({
          ...current, run: progress, revision: current.revision + 1,
          bar: runBarOf({ status: progress, contributions: null }, mind.name, { live: true }),
        });
      },
    });
  }

  async function launch(approved: Confirmation) {
    const { mind, runId } = approved;
    if (active().has(mind.id)) return;
    launchFailures.delete(mind.id);
    previousBatch.set(null);
    close();
    const turn = ++intent;
    active.set(new Set(active()).add(mind.id));
    starting.add(mind.id);
    awaitingRead.add(mind.id);
    reading++;
    page.update((current) => current && { ...current, bar: null, trusted: false });
    let outcome: RunOutcome | undefined;
    let startFailed = false;
    let readOnlyRefusal = false;
    try {
      outcome = await withMind(mind.id, (handle) => drive(approved, handle));
    } catch (error) {
      // A refused start can still have committed a run. Reconcile from the authority below.
      if (error instanceof DestinationChanged) {
        const code = error.code === "UPSTREAM_CHANGED" ? "UPSTREAM_CHANGED" : "DESTINATION_CHANGED";
        outcome = {
          kind: "needs_consent",
          reason: code === "UPSTREAM_CHANGED" ? "the upstream changed" : "the destination changed",
          code,
          status: null,
        };
      } else if (isReadOnlySecondary(error)) {
        readOnlyRefusal = true;
      } else if (approved.plan.kind === "resume") {
        startFailed = true;
      }
    }
    const beforeFirstStep = starting.delete(mind.id);
    if (outcome?.kind === "finished") {
      interruptions.delete(runId);
    } else if (!beforeFirstStep || approved.plan.kind === "resume") {
      const cause = outcome?.kind === "interrupted"
        ? (outcome.cause ?? (outcome.timedOut ? "timeout" : "request"))
        : "request";
      interruptions.set(runId, {
        cause,
        delivery: outcome?.kind === "interrupted"
          ? (outcome.written || outcome.delivery === "sent" ? "sent" : undefined)
          : outcome?.kind === "unknown_destination" || outcome?.kind === "needs_consent" || outcome?.kind === "refused"
            ? "blocked"
            : undefined,
      });
    }
    const remaining = new Set(active());
    remaining.delete(mind.id);
    active.set(remaining);
    if (selected?.id !== mind.id) {
      try {
        const info = await useClient((client) => client.getMind(mind.id));
        if (selected?.id !== mind.id) updateProduction(info);
      } catch {
        // Returning to this Mind will read its authority again, never the cached blank state.
      }
      return;
    }
    const reconciled = await refresh(mind, false);
    if (!reconciled || turn !== intent) return;
    const admitted = page()?.run?.runId === runId;
    if (!admitted && outcome?.kind !== "already_analyzed") dismiss();
    if (outcome?.kind === "unknown_destination") present({ sentence: admitted ? REFUSED : UNKNOWN_DESTINATION });
    else if (outcome?.kind === "refused") present({ sentence: failureSentence(outcome.code) });
    else if (outcome?.kind === "needs_consent") {
      const code = outcome.code ??
        (outcome.reason === "the destination changed" ? "DESTINATION_CHANGED"
          : outcome.reason === "the upstream changed" ? "UPSTREAM_CHANGED" : null);
      if (code === "DESTINATION_CHANGED" || code === "UPSTREAM_CHANGED") {
        await requestApproval(mind, runId, admitted ? { kind: "resume" } : approved.plan, true, code);
      } else {
        present({ sentence: CHANGED });
      }
    } else if (outcome?.kind === "declined") present({ sentence: CHANGED });
    else if (!outcome || outcome.kind === "no_profile") {
      if (readOnlyRefusal) present({ sentence: READ_ONLY_WRITE_REFUSED });
      else if (!blocked() && !admitted) present({ sentence: FAILED });
      else if (startFailed && page()?.bar?.kind === "interrupted") present({ sentence: RESUME_FAILED });
    } else if (outcome.kind === "already_analyzed") {
      page.update((value) => value && { ...value, bar: alreadyAnalyzedBar() });
    }
  }

  function dismiss() {
    const current = page();
    if (!current?.bar?.actions.some((action) => action.id === "close")) return;
    if (current.run && current.bar.kind !== "already") dismissed.set(current.id, current.run.runId);
    page.set({ ...current, bar: null });
  }

  return { active, page, notice, previousBatch, importing, destination, discovering, selectedKey, select, openImport, closePreview, identify, pickSource,
    confirm, resume, approve, blocked, retry, dismiss, choose, refreshHarnessDiscovery, startHarnessDiscovery, settled: () => discoveryTask };
}
