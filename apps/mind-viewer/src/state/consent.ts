import { batch, computed, effect, signal } from "nsh";
import { consentSentence } from "../analysis/consent";
import {
  structuredShotTarget,
  type ConsentTarget,
  type PureReasoningTarget,
  type StructuredModel,
  type StructuredShotTarget,
  type Tier,
} from "../analysis/tiers";
import type { Identify, Preview, PreviewDocument } from "../intake/preview";
import { isDiscoveryFailureReason, type DiscoveryFailureReason } from "../reasoning/hub";

/** One harness/model target the import drawer may offer. */
export interface ConsentChoice {
  /** Canonical harness entry, such as omp, claude or codex. */
  entry: string;
  tier: Tier;
  /** The exact destination or managed harness target the sentence names. */
  target: ConsentTarget;
}

/** What host discovery offered: ready choices, or a refusal code to sanitize. */
export interface ConsentOffer {
  choices: readonly ConsentChoice[];
  /** The refusal code reported by the host layer; never rendered verbatim. */
  failure?: string | null;
  /** Optional sanitized discovery failure category; never rendered verbatim. */
  failureReason?: DiscoveryFailureReason | null;
}

export type FailureCode =
  | "HOST_AUTH_UNAVAILABLE"
  | "UNTRUSTED_FILE"
  | "DESTINATION_CHANGED"
  | "UPSTREAM_CHANGED";

/** Sanitized sentences for stable refusal codes; host paths and details never enter the UI. */
export const FAILURE_SENTENCES: Readonly<Record<FailureCode, string>> = {
  HOST_AUTH_UNAVAILABLE:
    "本机 harness 的认证当前不可用，这次请求没有发出。请先在本机 harness 中完成登录后再试。",
  UNTRUSTED_FILE: "本机的 harness 文件未通过信任校验，因而没有使用它。这次请求没有发出。",
  DESTINATION_CHANGED: "分析去向已变更，这次请求没有发出。请重新确认后再试。",
  UPSTREAM_CHANGED: "上游端点已变更，这次请求没有发出。请重新确认后再试。",
};

const DISCOVERY_REASON_SENTENCES: Readonly<Record<DiscoveryFailureReason, string>> = {
  untrusted_executable: "本机的 harness 可执行文件未通过信任校验，因而没有使用它。这次请求没有发出。",
  probe_batches_failed: "本机 harness 探测未能完成，这次请求没有发出。请检查本机 harness 后再试。",
  probe_timeout: "检测本机 harness 超时，这次请求没有发出。请稍后重新检测。",
  probe_exited: "检测本机 harness 时进程异常退出，这次请求没有发出。请检查本机 harness 后再试。",
  probe_output_limit: "本机 harness 返回的探测信息超出上限，这次请求没有发出。请检查本机 harness 后再试。",
  probe_spawn_failed: "无法启动本机 harness 进行检测，这次请求没有发出。请检查本机 harness 后再试。",
  probe_failed: "本机 harness 探测失败，这次请求没有发出。请检查本机 harness 后再试。",
};

export const DEFAULT_REFUSAL = "没有可用的分析去向，这次请求没有发出。请检查本机 harness 后再试。";

/** Maps a stable refusal code (and optional sanitized discovery reason) to its fixed sentence. */
export function failureSentence(
  code: string | null | undefined,
  reason?: DiscoveryFailureReason | null,
): string {
  switch (code) {
    case "HOST_AUTH_UNAVAILABLE":
    case "DESTINATION_CHANGED":
    case "UPSTREAM_CHANGED":
      return FAILURE_SENTENCES[code];
    case "UNTRUSTED_FILE":
      return reason === "untrusted_executable"
        ? DISCOVERY_REASON_SENTENCES.untrusted_executable
        : FAILURE_SENTENCES.UNTRUSTED_FILE;
    case "PROBE_FAILED":
      return reason != null && isDiscoveryFailureReason(reason)
        ? DISCOVERY_REASON_SENTENCES[reason]
        : DISCOVERY_REASON_SENTENCES.probe_failed;
    default:
      return reason != null && isDiscoveryFailureReason(reason)
        ? DISCOVERY_REASON_SENTENCES[reason]
        : DEFAULT_REFUSAL;
  }
}

function nonEmpty(value: unknown): value is string {
  return typeof value === "string" && value.trim().length > 0;
}

/** Validates one choice with the analysis layer's consent target shapes. */
export function normalizeChoice(value: unknown): ConsentChoice | null {
  if (value === null || typeof value !== "object" || Array.isArray(value)) return null;
  const raw = value as Partial<ConsentChoice>;
  if (!nonEmpty(raw.entry)) return null;
  if (raw.tier === "pure_reasoning") {
    const target = raw.target as Partial<PureReasoningTarget> | null | undefined;
    if (
      target === null || target === undefined ||
      target.tier !== "pure_reasoning" ||
      !nonEmpty(target.host) || !nonEmpty(target.provider) ||
      !nonEmpty(target.id) || !nonEmpty(target.api)
    ) {
      return null;
    }
    if (target.harness !== undefined && target.harness !== raw.entry) return null;
    const pure: PureReasoningTarget = {
      tier: "pure_reasoning",
      ...(target.harness === undefined ? {} : { harness: target.harness }),
      host: target.host,
      provider: target.provider,
      id: target.id,
      api: target.api,
    };
    return { entry: raw.entry, tier: "pure_reasoning", target: pure };
  }
  if (raw.tier === "structured_shot") {
    const target = structuredShotTarget(raw.target);
    if (target === null || target.harness !== raw.entry) return null;
    // A host-managed destination names no provider override; its sentinel never enters labels.
    const model = target.model === null
      ? null
      : {
          provider: target.model.provider === "host_managed" ? null : target.model.provider,
          modelId: target.model.modelId,
        };
    return { entry: raw.entry, tier: "structured_shot", target: { ...target, model } };
  }
  return null;
}

/** Stable identity for one normalized choice; empty when the choice is invalid. */
export function choiceKey(value: ConsentChoice | null | undefined): string {
  const choice = normalizeChoice(value);
  if (choice === null) return "";
  if (choice.tier === "pure_reasoning") {
    const target = choice.target as PureReasoningTarget;
    return JSON.stringify([
      "pure_reasoning", choice.entry, target.host, target.provider, target.id, target.api,
      target.harness ?? null,
    ]);
  }
  const target = choice.target as StructuredShotTarget;
  return JSON.stringify([
    "structured_shot", choice.entry, target.harness, target.model?.provider ?? null,
    target.model?.modelId ?? null, target.permissionMode,
  ]);
}

function tierRank(tier: Tier): number {
  return tier === "pure_reasoning" ? 0 : 1;
}

function modelOf(choice: ConsentChoice): StructuredModel | null {
  if (choice.tier === "pure_reasoning") {
    const target = choice.target as PureReasoningTarget;
    return { provider: target.provider, modelId: target.id };
  }
  return (choice.target as StructuredShotTarget).model;
}

function isDefaultModel(choice: ConsentChoice): boolean {
  return choice.tier === "structured_shot" &&
    (choice.target as StructuredShotTarget).model === null;
}

function modelLabel(model: StructuredModel | null): string {
  if (model === null) return "默认模型";
  return model.provider === null || model.provider.trim() === ""
    ? model.modelId
    : `${model.provider} / ${model.modelId}`;
}

function harnessLabel(entry: string, tier: Tier): string {
  return `${entry} · ${tier === "pure_reasoning" ? "纯推理" : "零工具结构化"}`;
}

export interface SelectorHarness {
  entry: string;
  label: string;
  /** The choice this harness selects when picked without a model preference. */
  defaultKey: string;
}

export interface SelectorModel {
  key: string;
  label: string;
  /** Provider name, or null for a harness's locally configured default model. */
  provider: string | null;
  modelId: string;
  tier: Tier;
  /** Canonical harness entry this model belongs to. */
  harness: string;
  /** Secondary line under the model id: `host · api` for Tier 1, permission source for Tier 2. */
  sub: string;
}

function selectorModelOf(choice: ConsentChoice, key: string): SelectorModel {
  if (choice.tier === "pure_reasoning") {
    const target = choice.target as PureReasoningTarget;
    return {
      key,
      label: modelLabel(modelOf(choice)),
      provider: target.provider,
      modelId: target.id,
      tier: choice.tier,
      harness: choice.entry,
      sub: `${target.host} · ${target.api}`,
    };
  }
  const model = (choice.target as StructuredShotTarget).model;
  return {
    key,
    label: modelLabel(model),
    provider: model?.provider ?? null,
    modelId: model?.modelId ?? "默认模型",
    tier: choice.tier,
    harness: choice.entry,
    sub: model === null ? `由 ${choice.entry} 本地配置决定` : "零工具结构化（denyAll）",
  };
}

/** Provider chip/group name; models without a provider group under `其他`. */
export function modelProviderName(model: SelectorModel): string {
  return model.provider === null || model.provider.trim() === "" ? "其他" : model.provider;
}

/** Query-only match: whitespace-separated tokens all hit provider + modelId + label, case-insensitively. */
export function filterModelsByQuery(
  models: readonly SelectorModel[],
  query: string,
): SelectorModel[] {
  const tokens = query.trim().toLowerCase().split(/\s+/).filter((token) => token.length > 0);
  if (tokens.length === 0) return [...models];
  return models.filter((model) => {
    const hay = `${model.provider ?? ""} ${model.modelId} ${model.label}`.toLowerCase();
    return tokens.every((token) => hay.includes(token));
  });
}

/** Provider list and per-provider counts computed from the query-filtered set, in stable order. */
export function modelProviderCounts(
  models: readonly SelectorModel[],
  query = "",
): { provider: string; count: number }[] {
  const counts = new Map<string, number>();
  for (const model of filterModelsByQuery(models, query)) {
    const provider = modelProviderName(model);
    counts.set(provider, (counts.get(provider) ?? 0) + 1);
  }
  return [...counts.entries()].map(([provider, count]) => ({ provider, count }));
}

/** Provider chip filter: a null chip keeps every model, otherwise only that provider group. */
export function filterModelsByProvider(
  models: readonly SelectorModel[],
  provider: string | null,
): SelectorModel[] {
  if (provider === null) return [...models];
  return models.filter((model) => modelProviderName(model) === provider);
}

/** Groups models by provider in stable first-seen order so group members stay adjacent. */
export function groupModelsByProvider(
  models: readonly SelectorModel[],
): { provider: string; models: SelectorModel[] }[] {
  const groups = new Map<string, SelectorModel[]>();
  for (const model of models) {
    const provider = modelProviderName(model);
    const group = groups.get(provider);
    if (group === undefined) groups.set(provider, [model]);
    else group.push(model);
  }
  return [...groups.entries()].map(([provider, items]) => ({ provider, models: items }));
}

/** The restrained selector's resolved state: hidden for one ready runtime/model. */
export interface SelectorView {
  visible: boolean;
  harnesses: SelectorHarness[];
  models: SelectorModel[];
  selectedHarness: string | null;
  selectedModel: string | null;
  selectedKey: string | null;
  choice: ConsentChoice | null;
}

interface PreparedChoice {
  choice: ConsentChoice;
  key: string;
  model: StructuredModel | null;
}

interface HarnessBucket {
  entry: string;
  tier: Tier;
  choices: PreparedChoice[];
}

function bucketDefault(bucket: HarnessBucket): PreparedChoice {
  return bucket.choices.find((entry) => isDefaultModel(entry.choice)) ?? bucket.choices[0];
}

/**
 * Resolves the selector from offered choices: hidden when only one ready
 * runtime/model exists, Tier 1 preferred over Tier 2 by default, and one model
 * auto-selected (or the preferred choice kept while it is still offered).
 */
export function selectorOf(
  choices: readonly ConsentChoice[],
  preferredKey?: string | null,
): SelectorView {
  const seen = new Set<string>();
  const buckets = new Map<string, HarnessBucket>();
  const order: string[] = [];
  for (const raw of choices) {
    const choice = normalizeChoice(raw);
    if (choice === null) continue;
    const key = choiceKey(choice);
    if (key === "" || seen.has(key)) continue;
    seen.add(key);
    let bucket = buckets.get(choice.entry);
    if (bucket === undefined) {
      bucket = { entry: choice.entry, tier: choice.tier, choices: [] };
      buckets.set(choice.entry, bucket);
      order.push(choice.entry);
    } else if (tierRank(choice.tier) < tierRank(bucket.tier)) {
      bucket.tier = choice.tier;
      bucket.choices = [];
    } else if (tierRank(choice.tier) > tierRank(bucket.tier)) {
      continue;
    }
    bucket.choices.push({ choice, key, model: modelOf(choice) });
  }
  const active = order
    .map((entry) => buckets.get(entry))
    .filter((bucket): bucket is HarnessBucket => bucket !== undefined && bucket.choices.length > 0);
  if (active.length === 0) {
    return {
      visible: false, harnesses: [], models: [],
      selectedHarness: null, selectedModel: null, selectedKey: null, choice: null,
    };
  }
  const all = active.flatMap((bucket) => bucket.choices);
  const preferred = preferredKey ? all.find((entry) => entry.key === preferredKey) : undefined;
  let selectedBucket: HarnessBucket;
  let selected: PreparedChoice;
  if (preferred !== undefined) {
    selected = preferred;
    selectedBucket = active.find((bucket) => bucket.choices.includes(preferred))!;
  } else {
    selectedBucket = active.reduce(
      (best, bucket) => tierRank(bucket.tier) < tierRank(best.tier) ? bucket : best,
      active[0],
    );
    selected = bucketDefault(selectedBucket);
  }
  const visible = active.length > 1 || active.some((bucket) => bucket.choices.length > 1);
  return {
    visible,
    harnesses: active.map((bucket) => ({
      entry: bucket.entry,
      label: harnessLabel(bucket.entry, bucket.tier),
      defaultKey: bucketDefault(bucket).key,
    })),
    models: selectedBucket.choices.map((entry) => selectorModelOf(entry.choice, entry.key)),
    selectedHarness: selectedBucket.entry,
    selectedModel: selected.key,
    selectedKey: selected.key,
    choice: selected.choice,
  };
}

/** A stable fingerprint of what the host offered, used to detect changes while a preview is open. */
export function offerSignature(offer: ConsentOffer | null): string {
  if (offer === null) return "";
  const keys: string[] = [];
  for (const choice of offer.choices) {
    const key = choiceKey(choice);
    if (key !== "") keys.push(key);
  }
  return JSON.stringify([offer.failure ?? null, offer.failureReason ?? null, keys]);
}

/** What one confirm covers: these documents, this note and this chosen target. */
export interface ConsentBatch {
  /** The documents this Mind has not already settled, in the preview's order. */
  documents: PreviewDocument[];
  /** The optional source note, trimmed; `null` when nothing was written. */
  note: string | null;
  /** The validated harness/model choice this consent names. */
  choice: ConsentChoice;
}

/** The tail's one state. Only `ready` carries something a confirm may send. */
export type ConsentPlan =
  | {
    kind: "ready";
    count: number;
    sentence: string;
    batch: ConsentBatch;
    selector: SelectorView;
  }
  | { kind: "discovering"; sentence: string }
  | { kind: "refused"; sentence: string }
  | { kind: "running" | "analyzed" | "empty" | "unknown" | "changed" | "refreshing" | "stale"; sentence: string };

/**
 * An unresolved destination: the host has no usable model destination to name.
 */
export const UNKNOWN_DESTINATION =
  "还不知道分析会发送到哪里：本机 harness 没有给出可用的模型去向。没有发送任何内容。";

/** The read-only harness check runs asynchronously while the local preview is already shown. */
export const DISCOVERING_SENTENCE = "正在检测本机 harness…";

/** A run is in progress on this Mind: the sheet previews, but offers no start. */
export const RUNNING_SENTENCE = "等当前分析完成后再开始。";

/** Every document in the batch already settled: there is nothing to import. */
export const ANALYZED_SENTENCE = "这批材料已经分析过：没有新的证据，没有新增或修改任何条目。";

/** The batch's short status line above the sentence. */
export const ANALYZED_LABEL = "已分析过";

/** Nothing in the selection read as text. */
export const EMPTY_SENTENCE = "没有找到可读取的 .md / .txt 文档。";

/** The optional note's label and the module's bound for it. */
export const NOTE_LABEL = "本批备注";
export const NOTE_LIMIT = 500;

/** The note as the module takes it: trimmed, or `null` when nothing was written. */
export function noteOf(text: string): string | null {
  const trimmed = text.trim();
  return trimmed === "" ? null : trimmed;
}

/** One parsed batch's line: what it read and how much it kept out. */
export function previewSentence(preview: Preview): string {
  const parsed = `解析为 ${preview.documents.length} 份 Markdown 文档 · ${preview.excluded.length} 项未纳入`;
  return preview.truncated ? `${parsed} · 仅列出部分条目` : parsed;
}

/**
 * The one state the tail is in, from what the host observed and nothing else.
 * A refusal or an empty offer sends nothing; a multi-choice offer resolves its
 * default or preferred choice before its consent sentence is formed.
 */
export function consentPlan(input: {
  name: string;
  preview: Preview | null;
  offer: ConsentOffer | null;
  running: boolean;
  note: string;
  choiceKey?: string | null;
}): ConsentPlan {
  if (input.offer === null) {
    return { kind: "unknown", sentence: UNKNOWN_DESTINATION };
  }
  if (input.offer.failure !== null && input.offer.failure !== undefined) {
    return { kind: "refused", sentence: failureSentence(input.offer.failure, input.offer.failureReason) };
  }
  const selector = selectorOf(input.offer.choices, input.choiceKey);
  if (selector.choice === null) {
    return { kind: "refused", sentence: failureSentence(null) };
  }
  const preview = input.preview;
  if (preview === null || preview.documents.length === 0) {
    return { kind: "empty", sentence: EMPTY_SENTENCE };
  }
  const documents = preview.documents.filter((document) => document.eligible);
  if (documents.length === 0) {
    return { kind: "analyzed", sentence: ANALYZED_SENTENCE };
  }
  if (input.running) {
    return { kind: "running", sentence: RUNNING_SENTENCE };
  }
  const count = documents.length;
  const note = noteOf(input.note);
  return {
    kind: "ready",
    count,
    sentence: consentSentence(selector.choice.target, {
      documents: count, name: input.name, sourceNote: note,
    }),
    batch: { documents, note, choice: selector.choice },
    selector,
  };
}

/** What a confirm hands the host, or `null` when this state may not send anything. */
export function confirmBatch(plan: ConsentPlan): ConsentBatch | null {
  return plan.kind === "ready" ? plan.batch : null;
}

/** What one parsed batch shows: the documents whose full Markdown is open, and the note. */
interface SheetSelection {
  /** Paths whose full text is open; the first document starts open, the rest closed. */
  open: string[];
  /** The note as typed, before it becomes the batch's `sourceNote`. */
  note: string;
  /** The chosen harness/model key, or null to use the highest-trust ready default. */
  choiceKey: string | null;
}

/** A freshly opened or reselected batch: its first document open, nothing else. */
export function initialSelection(preview: Preview): SheetSelection {
  return {
    open: preview.documents.length > 0 ? [preview.documents[0].path] : [],
    note: "",
    choiceKey: null,
  };
}

/** Opens or closes one document; every other row keeps the state it had. */
export function toggleDocument(selection: SheetSelection, path: string): SheetSelection {
  const open = selection.open.includes(path)
    ? selection.open.filter((candidate) => candidate !== path)
    : [...selection.open, path];
  return { ...selection, open };
}

export interface SheetProps {
  open: boolean;
  mindName: string;
  /** The selected Mind's generated identity read, bound by the shell. */
  identify: Identify;
  /** The harness/model choices the host offered, or null when none was resolved. */
  destination: ConsentOffer | null;
  /** The shared read-only harness check is still running. */
  discovering?: boolean;
  /** The one selection shared with onboarding and the rail; omitted in isolated tests. */
  choiceKey?: string | null;
  /** Persists a valid selection through the shell; omitted in isolated tests. */
  onChoose?: (key: string) => void;
  running: boolean;
  onClose: (duplicate: boolean) => void;
  onConfirm: (batch: ConsentBatch) => void;
}

export function importSession(props: SheetProps) {
  const viewState = signal<"choose" | "preview" | "failed">("choose");
  const picking = signal(false);
  const previewState = signal<Preview | null>(null);
  const selection = signal<SheetSelection>({ open: [], note: "", choiceKey: null });
  const excludedOpen = signal(false);
  const refreshDone = signal<{ turn: number; run: number; status: "current" | "stale" } | null>(null);
  const preferredKey = computed(() =>
    props.choiceKey !== undefined ? props.choiceKey : selection().choiceKey);
  const selector = computed(() => selectorOf(props.destination?.choices ?? [], preferredKey()));
  let owner: { name: string; identify: Identify } | null = null;
  // Keep the offered targets shown for this preview, never an authorization.
  let shown: string | null = null;
  let visit = 0;

  function sameMind() {
    return owner?.name === props.mindName && owner.identify === props.identify;
  }

  // importSession keeps state across close; currentOwner() masks stale view/preview while closed or for another Mind.
  function currentOwner() {
    return props.open && (owner === null || sameMind());
  }

  const view = computed<"choose" | "preview" | "failed">(() =>
    currentOwner() ? viewState() : "choose");
  const preview = computed<Preview | null>(() =>
    currentOwner() ? previewState() : null);

  // Counts runs that finished for the current batch without writing signals inside an effect.
  type RunWatch = { active: boolean; finished: number; startFinished: number; turn: number };
  let runWatch: RunWatch = { active: props.running, finished: 0, startFinished: 0, turn: visit };
  function trackRun(): RunWatch {
    const active = props.running && currentOwner();
    if (runWatch.turn !== visit) {
      runWatch = { active, finished: runWatch.finished, startFinished: runWatch.finished, turn: visit };
    } else if (runWatch.active && !active) {
      runWatch = { active, finished: runWatch.finished + 1, startFinished: runWatch.startFinished, turn: visit };
    } else {
      runWatch = { active, finished: runWatch.finished, startFinished: runWatch.startFinished, turn: visit };
    }
    return runWatch;
  }

  const freshness = computed<"current" | "refreshing" | "stale">(() => {
    const running = props.running;
    if (!currentOwner()) return "current";
    const w = trackRun();
    if (running) return "refreshing";
    const current = previewState();
    if (!current || !current.documents.length) return "current";
    if (w.finished === w.startFinished) return "current";
    const done = refreshDone();
    return done !== null && done.turn === visit && done.run === w.finished ? done.status : "refreshing";
  });

  // A run may finish during either the picker or the preview. Never expose the
  // old eligibility between unlocking the sheet and receiving the new answer.
  // The effect only starts async work; every signal write happens after `await`.
  effect(() => {
    const current = preview();
    if (freshness() !== "refreshing" || props.running || !current || !current.documents.length) return;
    let cancelled = false;
    const turn = visit;
    const finishedRun = runWatch.finished;
    const valid = () => !cancelled && turn === visit && props.open && !props.running && sameMind() && previewState() === current;
    async function refresh(snapshot: Preview) {
      try {
        const identities = await props.identify({
          documents: snapshot.documents.map(({ path, text }) => ({ path, bytes: text })),
        });
        if (!valid()) return;
        if (identities.length !== snapshot.documents.length ||
            snapshot.documents.some((document, index) => identities[index].digest !== document.digest)) {
          refreshDone.set({ turn, run: finishedRun, status: "stale" });
          return;
        }
        const documents = snapshot.documents.map((document, index) => {
          const { present, analyzed } = identities[index];
          return { ...document, present, analyzed, eligible: !(present && analyzed) };
        });
        batch(() => {
          previewState.set({ ...snapshot, documents });
          refreshDone.set({ turn, run: finishedRun, status: "current" });
        });
      } catch {
        if (valid()) refreshDone.set({ turn, run: finishedRun, status: "stale" });
      }
    }
    void refresh(current);
    return () => { cancelled = true; };
  });

  // An async discovery fills the offer after pick(); bind the baseline once it
  // first arrives so a later change to that offer still trips `changed`.
  effect(() => {
    const offer = props.destination;
    if (preview() !== null && shown === null && offer !== null) {
      shown = offerSignature(offer);
    }
  });

  function currentPlan(): ConsentPlan {
    const offer = props.destination;
    const local = preview();
    // Empty and duplicate selections are local outcomes, not destination failures.
    if (local && local.documents.length === 0) return { kind: "empty", sentence: EMPTY_SENTENCE };
    if (local && !local.documents.some((doc) => doc.eligible) && freshness() === "current") {
      return { kind: "analyzed", sentence: ANALYZED_SENTENCE };
    }
    if (local && props.running) return { kind: "running", sentence: RUNNING_SENTENCE };
    if (preview() && props.discovering === true) {
      return { kind: "discovering", sentence: DISCOVERING_SENTENCE };
    }
    if (preview() && offer !== null && shown !== null && shown !== offerSignature(offer)) {
      return { kind: "changed", sentence: "分析去向或可选模型已变更，请重新选择材料并确认。没有发送任何内容。" };
    }
    if (preview() && offer !== null && !props.running) {
      if (!sameMind() || freshness() === "stale") {
        return { kind: "stale", sentence: "无法确认哪些文档已经分析过，请重新选择材料。" };
      }
      if (freshness() === "refreshing") {
        return { kind: "refreshing", sentence: "正在核对已分析的文档…" };
      }
    }
    return consentPlan({
      name: props.mindName,
      preview: preview(),
      offer,
      running: props.running,
      note: selection().note,
      choiceKey: preferredKey(),
    });
  }

  function reset() {
    visit += 1;
    shown = null;
    owner = null;
    viewState.set("choose");
    picking.set(false);
    previewState.set(null);
    selection.set({ open: [], note: "", choiceKey: null });
    excludedOpen.set(false);
    refreshDone.set(null);
    trackRun();
  }

  function close() {
    const duplicate = currentPlan().kind === "analyzed";
    reset();
    props.onClose(duplicate);
  }

  async function pick(read: () => Promise<Preview | null>) {
    if (!props.open || picking()) return;
    const turn = ++visit;
    owner = { name: props.mindName, identify: props.identify };
    trackRun();
    picking.set(true);
    try {
      const next = await read();
      if (!props.open || turn !== visit || !sameMind() || next === null) return;
      shown = props.destination ? offerSignature(props.destination) : null;
      previewState.set(next);
      selection.set(initialSelection(next));
      excludedOpen.set(false);
      viewState.set("preview");
    } catch {
      if (turn === visit && props.open) viewState.set("failed");
    } finally {
      if (turn === visit) picking.set(false);
    }
  }

  function choose(key: string) {
    if (!props.open || view() !== "preview") return;
    if (selectorOf(props.destination?.choices ?? [], key).selectedKey !== key) return;
    if (props.onChoose !== undefined) props.onChoose(key);
    else selection.update((current) => ({ ...current, choiceKey: key }));
  }

  function confirm() {
    if (!props.open || view() !== "preview") return;
    const batch = confirmBatch(currentPlan());
    if (batch === null) return;
    reset();
    props.onConfirm(batch);
  }

  return {
    view, picking, preview, selection, excludedOpen, selector, choose,
    plan: computed(currentPlan), reset, close, pick, confirm,
  };
}
