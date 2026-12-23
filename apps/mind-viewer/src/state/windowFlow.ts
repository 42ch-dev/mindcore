import { signal } from "nsh";
import type { IngestStatusView, MindHandle, MindInfo, ProfileView } from "mindcore";
import { batchDigest, bindConsent, consentSentence, pinnedDigest, sameBinding } from "../analysis/consent";
import type { ConsentBinding } from "../analysis/consent";
import { sanitizeDestination } from "../analysis/destination";
import { driveRun, type DrivePlan, type RunOutcome } from "../analysis/driver";
import type { TurnHost } from "../analysis/turn";
import { DestinationChanged, type ResolvedDestination } from "../reasoning/hub";
import type { Identify, Preview } from "../intake/preview";
import { UNKNOWN_DESTINATION, type ConsentBatch, type Destination } from "./consent";
import type { MindEntry, UseClient } from "./minds";
import { alreadyAnalyzedBar, readRun, runBarOf, unreadableBar } from "./run";
import type { RunBarInput, RunBarModel } from "./run";

export interface WindowHost {
  pick(source: "folder" | "zip", identify: Identify): Promise<Preview | null>;
  discover(): Promise<ResolvedDestination | null>;
  start(destination: ResolvedDestination, runId: string): Promise<TurnHost>;
}

type Defined = MindEntry & { definition: ProfileView };
interface Page {
  id: string;
  run: IngestStatusView | null;
  runs: number;
  bar: RunBarModel | null;
  revision: number;
  trusted: boolean;
}
interface Confirmation {
  mind: Defined;
  runId: string;
  plan: DrivePlan;
  count: number;
  destination: ResolvedDestination;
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

export function windowFlow(
  useClient: UseClient,
  host: WindowHost,
  updateProduction: (info: MindInfo) => void,
) {
  const active = signal<ReadonlySet<string>>(new Set());
  const page = signal<Page | null>(null);
  const notice = signal<Notice | null>(null);
  const destination = signal<Destination | null>(null);
  const importing = signal(false);
  // The persisted 'uncertain' state alone says nothing about the transport.
  const interruptions = new Map<string, Pick<RunBarInput, "cause" | "delivery">>();
  const dismissed = new Map<string, string>();
  const starting = new Set<string>();
  const awaitingRead = new Set<string>();
  let selected: Defined | null = null;
  let target: ResolvedDestination | null = null;
  let visit = 0;
  // Browsing another local preview invalidates pickers, not the outcome of an approved launch.
  let intent = 0;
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
    importing.set(false);
    notice.set(null);
    destination.set(null);
    target = null;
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
    if (notice() || previousBatch()) intent++;
    if (duplicate && importing() && !blocked() && !previousBatch()) {
      page.update((value) => value && { ...value, bar: alreadyAnalyzedBar() });
    }
    close();
    previousBatch.set(null);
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
    const resolved = preview.documents.some((doc) => doc.eligible) ? await host.discover() : null;
    if (turn !== visit) return null;
    const safe = resolved && sanitizeDestination(resolved);
    target = resolved;
    destination.set(safe && { host: safe.host, provider: safe.provider, model: safe.id });
    return preview;
  }

  function blocked() {
    const current = page();
    return !current || !current.trusted || active().has(current.id) ||
      (current.run !== null && !["completed", "partial", "failed"].includes(current.run.state));
  }

  function confirm(batch: ConsentBatch) {
    const mind = selected;
    const resolved = target;
    const safe = resolved && sanitizeDestination(resolved);
    if (!mind || !importing() || blocked() || !safe || !resolved || !batch.documents.length ||
        batch.destination.provider !== safe.provider || batch.destination.host !== safe.host ||
        batch.destination.model !== safe.id) return;
    const binding = bindConsent(safe, batchDigest(batch.documents, batch.note), mind.definition.profileDigest);
    return launch({
      mind, binding, runId: crypto.randomUUID(), count: batch.documents.length, destination: resolved,
      plan: { kind: "fresh", documents: batch.documents, sourceNote: batch.note },
    });
  }

  async function requestApproval(mind: Defined, runId: string, plan: DrivePlan, changed: boolean) {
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
    present({ sentence: "正在确认分析去向…" });
    const resolved = await host.discover();
    if (turn !== intent) return;
    const safe = resolved && sanitizeDestination(resolved);
    if (!safe || !resolved) {
      present({ sentence: plan.kind === "resume" ? REFUSED : UNKNOWN_DESTINATION });
      return;
    }
    const binding = bindConsent(safe, digest, mind.definition.profileDigest);
    const sentence = consentSentence(safe, {
      documents: count, name: mind.name, sourceNote: plan.kind === "fresh" ? plan.sourceNote : undefined,
    });
    present({
      sentence: changed ? `分析去向已变更，这次请求没有发出。请重新确认。${sentence}` : sentence,
      approval: { mind, binding, count, runId, destination: resolved, plan },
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
    const { mind, destination, runId, plan, count, binding } = approved;
    const now = await host.discover();
    if (!now || !sanitizeDestination(now)) return { kind: "unknown_destination" };
    if (!matches(now, destination)) throw new DestinationChanged("DESTINATION_CHANGED", "The discovered destination changed");
    const worker = await host.start(now, runId);
    return driveRun({
      mind: handle, runId, plan,
      host: {
        async prepare() {
          const resolved = await worker.prepare();
          if (!matches(resolved, now) && sanitizeDestination(resolved)) {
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
    try {
      outcome = await withMind(mind.id, (handle) => drive(approved, handle));
    } catch (error) {
      // A refused start can still have committed a run. Reconcile from the authority below.
      if (error instanceof DestinationChanged) {
        outcome = { kind: "needs_consent", reason: "the destination changed", status: null };
      } else if (approved.plan.kind === "resume") {
        startFailed = true;
      }
    }
    const beforeFirstStep = starting.delete(mind.id);
    if (outcome?.kind === "finished") {
      interruptions.delete(runId);
    } else if (!beforeFirstStep || approved.plan.kind === "resume") {
      const timedOut = outcome?.kind === "interrupted" && outcome.timedOut;
      interruptions.set(runId, {
        cause: timedOut ? "timeout" : "request",
        delivery: beforeFirstStep ? interruptions.get(runId)?.delivery
          : outcome?.kind === "interrupted" && outcome.written ? "sent"
          : outcome?.kind === "unknown_destination" || outcome?.kind === "needs_consent" ? "blocked"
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
    else if (outcome?.kind === "needs_consent" && outcome.reason === "the destination changed") {
      await requestApproval(mind, runId, admitted ? { kind: "resume" } : approved.plan, true);
    } else if (outcome?.kind === "declined" || outcome?.kind === "needs_consent") present({ sentence: CHANGED });
    else if (!outcome || outcome.kind === "no_profile") {
      if (!blocked() && !admitted) present({ sentence: FAILED });
      else if (startFailed) present({ sentence: RESUME_FAILED });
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

  return { active, page, notice, previousBatch, importing, destination, select, openImport, closePreview, identify, pickSource,
    confirm, resume, approve, blocked, retry, dismiss };
}
