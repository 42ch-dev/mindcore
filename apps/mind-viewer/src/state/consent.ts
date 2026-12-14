import { batch, computed, effect, signal, untracked } from "nsh";
import { consentSentence } from "../analysis/consent";
import type { Identify, Preview, PreviewDocument } from "../intake/preview";

/** Where the host's omp sends analysis, read from the process; a field it cannot name is empty. */
export interface Destination {
  host: string;
  provider: string;
  model: string;
}

/** What one confirm covers: these documents, this note and this destination, and nothing else. */
export interface ConsentBatch {
  /** The documents this Mind has not already settled, in the preview's order. */
  documents: PreviewDocument[];
  /** The optional source note, trimmed; `null` when nothing was written. */
  note: string | null;
  /** The destination this consent names; the host binds a run to it. */
  destination: Destination;
}

/** The tail's one state. Only `ready` carries something a confirm may send. */
export type ConsentPlan =
  | { kind: "ready"; count: number; sentence: string; batch: ConsentBatch }
  | { kind: "running" | "analyzed" | "empty" | "unknown" | "changed" | "refreshing" | "stale"; sentence: string };

/** An unresolved destination: the host has no usable model destination to name. */
export const UNKNOWN_DESTINATION =
  "还不知道分析会发送到哪里：本机的 omp 没有给出可用的模型去向。没有发送任何内容。";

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

/** Whether the host named a complete destination: host, provider and model together. */
function resolvedDestination(destination: Destination | null): destination is Destination {
  return (
    destination !== null &&
    destination.host.trim() !== "" &&
    destination.provider.trim() !== "" &&
    destination.model.trim() !== ""
  );
}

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

/** The one state the tail is in, from what the host observed and nothing else. */
export function consentPlan(input: {
  name: string;
  preview: Preview | null;
  destination: Destination | null;
  running: boolean;
  note: string;
}): ConsentPlan {
  if (!resolvedDestination(input.destination)) {
    return { kind: "unknown", sentence: UNKNOWN_DESTINATION };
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
  const { host, provider, model } = input.destination;
  return {
    kind: "ready",
    count,
    sentence: consentSentence({ host, provider, id: model }, { documents: count, name: input.name, sourceNote: note }),
    batch: { documents, note, destination: { ...input.destination } },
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
}

/** A freshly opened or reselected batch: its first document open, nothing else. */
export function initialSelection(preview: Preview): SheetSelection {
  return {
    open: preview.documents.length > 0 ? [preview.documents[0].path] : [],
    note: "",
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
  destination: Destination | null;
  running: boolean;
  onClose: (duplicate: boolean) => void;
  onConfirm: (batch: ConsentBatch) => void;
}

export function importSession(props: SheetProps) {
  const view = signal<"choose" | "preview" | "failed">("choose");
  const picking = signal(false);
  const preview = signal<Preview | null>(null);
  const selection = signal<SheetSelection>({ open: [], note: "" });
  const excludedOpen = signal(false);
  const freshness = signal<"current" | "refreshing" | "stale">("current");
  let owner: { name: string; identify: Identify } | null = null;
  // Keep the destination shown for this preview, never an authorization.
  let shown: Destination | null = null;
  let visit = 0;

  function sameMind() {
    return owner?.name === props.mindName && owner.identify === props.identify;
  }

  // A run may finish during either the picker or the preview. Never expose the
  // old eligibility between unlocking the sheet and receiving the new answer.
  effect(() => {
    const running = props.running;
    const current = preview();
    if (!props.open || (owner && !sameMind())) {
      reset();
    } else if (running) {
      freshness.set("refreshing");
    } else if (current && untracked(freshness) === "refreshing") {
      let cancelled = false;
      const turn = visit;
      const valid = () => !cancelled && turn === visit && props.open && !props.running && sameMind();
      async function refresh(snapshot: Preview) {
        try {
          const identities = await props.identify({
            documents: snapshot.documents.map(({ path, text }) => ({ path, bytes: text })),
          });
          if (!valid()) return;
          if (identities.length !== snapshot.documents.length ||
              snapshot.documents.some((document, index) => identities[index].digest !== document.digest)) {
            freshness.set("stale");
            return;
          }
          const documents = snapshot.documents.map((document, index) => {
            const { present, analyzed } = identities[index];
            return { ...document, present, analyzed, eligible: !(present && analyzed) };
          });
          batch(() => {
            preview.set({ ...snapshot, documents });
            freshness.set("current");
          });
        } catch {
          if (valid()) freshness.set("stale");
        }
      }
      if (current.documents.length) void refresh(current);
      else freshness.set("current");
      return () => { cancelled = true; };
    }
  });

  function currentPlan(): ConsentPlan {
    const destination = props.destination;
    const local = preview();
    // Empty and duplicate selections are local outcomes, not destination failures.
    if (local && local.documents.length === 0) return { kind: "empty", sentence: EMPTY_SENTENCE };
    if (local && !local.documents.some((doc) => doc.eligible) && freshness() === "current") {
      return { kind: "analyzed", sentence: ANALYZED_SENTENCE };
    }
    if (local && props.running) return { kind: "running", sentence: RUNNING_SENTENCE };
    if (preview() && resolvedDestination(destination) && (
      shown?.host !== destination.host ||
      shown.provider !== destination.provider ||
      shown.model !== destination.model
    )) {
      return { kind: "changed", sentence: "分析去向已变更，请重新选择材料并确认。没有发送任何内容。" };
    }
    if (preview() && resolvedDestination(destination) && !props.running) {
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
      destination,
      running: props.running,
      note: selection().note,
    });
  }

  function reset() {
    visit += 1;
    shown = null;
    owner = null;
    freshness.set("current");
    view.set("choose");
    picking.set(false);
    preview.set(null);
    selection.set({ open: [], note: "" });
    excludedOpen.set(false);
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
    freshness.set(props.running ? "refreshing" : "current");
    picking.set(true);
    try {
      const next = await read();
      if (!props.open || turn !== visit || !sameMind() || next === null) return;
      shown = props.destination && { ...props.destination };
      preview.set(next);
      selection.set(initialSelection(next));
      excludedOpen.set(false);
      view.set("preview");
    } catch {
      if (turn === visit && props.open) view.set("failed");
    } finally {
      if (turn === visit) picking.set(false);
    }
  }

  function confirm() {
    if (!props.open || view() !== "preview") return;
    const batch = confirmBatch(currentPlan());
    if (batch === null) return;
    reset();
    props.onConfirm(batch);
  }

  return { view, picking, preview, selection, excludedOpen, plan: computed(currentPlan), reset, close, pick, confirm };
}
