// The reading column of one Mind: 记忆 / 知识 / 认知 over one list, the scope of a later run,
// live search, toggleable Agent context preview, pending candidate review queue, and a scroll of
// items whose passages open in place. Every load reads this Mind again; a result that arrives after
// another Mind or family was chosen is dropped.
import { computed, effect, linkedSignal, Scroll, signal, Text, untracked, View } from "nsh";
import type { Signal } from "nsh";
import { Tab, Tabs } from "nsh/base";
import { MindcoreClient } from "mindcore";
import {
  BLANK_SENTENCE,
  isReadOnlySecondary,
  READ_ONLY_WRITE_REFUSED,
  SHARED_SQLITE_WRITE_REFUSED,
  type AccessMode,
  type UseClient,
} from "../state/minds";
import {
  belongsToLatestRun,
  countCrossTabHits,
  emptySentence,
  FAMILY_LABELS,
  filterReadingItems,
  loadFamily,
  READING_FAILED,
  type FamilyKind,
  type FamilyView,
  type ReadingItem,
} from "../state/reading";
import {
  isRevisionConflict,
  loadContextPreview,
  loadPendingCandidates,
  loadWithdrawnKnowledge,
  reviewCandidate,
  revokeKnowledgeItem,
  supersedeKnowledgeItem,
  type ContextBudgetPreset,
  type ContextPreviewView,
  type PendingCandidate,
  type WithdrawnKnowledgeItem,
} from "../state/workbench";
import { CandidateQueue } from "./CandidateQueue";
import { ContextPreview } from "./ContextPreview";
import { Item } from "./Item";
import { RevokeKnowledgeDialog, SupersedeKnowledgeDialog } from "./KnowledgeModals";
import { ScopeRow } from "./ScopeRow";
import type { ReadingScope } from "./ScopeRow";
import { SearchBar } from "./SearchBar";
import { focusRing, hoverWash, tokens } from "./Window";

const KINDS: readonly FamilyKind[] = ["memory", "knowledge", "cognition"];

// `supersede_entry_in` / `revoke_entry_in` check `superseded_by` / `revoked_at` before
// `expected_base_revision`, so concurrent supersede/revoke returns `INVALID_INPUT`
// ("already superseded" / "already revoked") alongside `STORED_REVISION_STALE`.
function isKnowledgeConflict(error: unknown): boolean {
  if (isRevisionConflict(error)) return true;
  const refusal = MindcoreClient.parseRefusal(error);
  if (!refusal) return false;
  const message = refusal.message.toLowerCase();
  return (
    refusal.code === "INVALID_INPUT" &&
    (message.includes("already superseded") || message.includes("already revoked"))
  );
}

type LoadState =
  | { status: "loading" }
  | { status: "ready"; view: FamilyView }
  | { status: "failed" };

type ContextLoadState =
  | { status: "loading" }
  | { status: "ready"; preview: ContextPreviewView }
  | { status: "failed" };

type CandidatesLoadState =
  | { status: "loading" }
  | { status: "ready"; items: PendingCandidate[]; restricted: boolean }
  | { status: "failed" };

interface WorkbenchNotice {
  text: string;
  actionLabel?: string;
  onAction?: () => void;
}

/**
 * The reading column of `mindId`, mounted by the window under its header.
 *
 * `latestRunId` is the completed latest run whose settled items 本次导入 shows; `runs` is how many
 * batches the Mind has, which shows the switch from the second batch on. `client` is the window's
 * own open client while an analysis holds the store; without one each load opens and closes its own.
 */
export interface FamiliesProps {
  mindId: string;
  name: string;
  latestRunId: string | null;
  runs: number;
  client?: MindcoreClient | null;
  /** The same signal the window sets to cognition for 看判断. */
  family?: Signal<FamilyKind>;
  /** Change only after a new settlement or a terminal transition of this run. */
  revision?: number;
  /** Effective access mode for Option 2a candidate review gating. */
  accessMode?: AccessMode;
  /** Client runner carrying optional `.review` for pure-SQLite candidate review. */
  reviewClient?: UseClient;
  /** Optional non-display authority namespace for the local withdrawn disclosure ledger. */
  ledgerNamespace?: string;
  /** Optional callback invoked when a write hits `READ_ONLY_SECONDARY`. May return resolved copy. */
  onWriteRefused?: (error: unknown) => string | void;
}

/**
 * Reactive state and actions for one Mind's reading column.
 *
 * Exported alongside `Families` (mirroring `createViewer` in `MindWindow.tsx`) so unit tests can
 * drive epoch races and deferred writes directly without extra harness fixtures.
 */
export function createFamiliesController(props: FamiliesProps) {
  const kind = props.family ?? signal<FamilyKind>("memory");
  const accessMode = computed<AccessMode>(() => props.accessMode ?? "read_write");
  const scope = linkedSignal<ReadingScope>(() => {
    props.mindId;
    props.latestRunId;
    return "current";
  });
  const searchQuery = linkedSignal<string>(() => {
    props.mindId;
    return "";
  });
  const contextOpen = linkedSignal<boolean>(() => {
    props.mindId;
    return false;
  });
  const contextPreset = linkedSignal<ContextBudgetPreset>(() => {
    props.mindId;
    return "standard";
  });
  const queueOpen = linkedSignal<boolean>(() => {
    props.mindId;
    return false;
  });
  const notice = linkedSignal<WorkbenchNotice | null>(() => {
    props.mindId;
    return null;
  });
  const candidateBusyId = linkedSignal<string | null>(() => {
    props.mindId;
    return null;
  });
  const candidateBusyAction = linkedSignal<"adopt" | "dismiss" | null>(() => {
    props.mindId;
    return null;
  });
  const workbenchRevision = signal(0);
  const supersedeTarget = linkedSignal<ReadingItem | null>(() => {
    props.mindId;
    return null;
  });
  const supersedeDraft = linkedSignal<string>(() => {
    props.mindId;
    return "";
  });
  const supersedeError = linkedSignal<string | null>(() => {
    props.mindId;
    return null;
  });
  const supersedeConflict = linkedSignal<boolean>(() => {
    props.mindId;
    return false;
  });
  const supersedeBusy = linkedSignal<boolean>(() => {
    props.mindId;
    return false;
  });
  const supersedeTargetGone = linkedSignal<boolean>(() => {
    props.mindId;
    return false;
  });
  const revokeTarget = linkedSignal<ReadingItem | null>(() => {
    props.mindId;
    return null;
  });
  const revokeError = linkedSignal<string | null>(() => {
    props.mindId;
    return null;
  });
  const revokeConflict = linkedSignal<boolean>(() => {
    props.mindId;
    return false;
  });
  const revokeBusy = linkedSignal<boolean>(() => {
    props.mindId;
    return false;
  });
  const revokeTargetGone = linkedSignal<boolean>(() => {
    props.mindId;
    return false;
  });
  const modalRefreshing = linkedSignal<boolean>(() => {
    props.mindId;
    return false;
  });
  const withdrawnOpen = linkedSignal<boolean>(() => {
    props.mindId;
    return false;
  });
  const withdrawnItems = linkedSignal<WithdrawnKnowledgeItem[]>(() => {
    props.mindId;
    return [];
  });
  let mutationEpoch = 0;
  let reviewEpoch = 0;
  let lastMindId = props.mindId;
  effect(() => {
    const currentMindId = props.mindId;
    if (currentMindId !== lastMindId) {
      lastMindId = currentMindId;
      mutationEpoch++;
      reviewEpoch++;
    }
  });

  const viewEpoch = computed(() => ({ mindId: props.mindId, family: kind(), runId: props.latestRunId }));
  const settled = signal<{ epoch: object; state: LoadState } | null>(null);
  const loaded = computed<LoadState>(() => {
    const current = settled();
    return current !== null && current.epoch === viewEpoch() ? current.state : { status: "loading" };
  });

  const candidatesEpoch = computed(() => ({
    mindId: props.mindId,
    revision: props.revision ?? 0,
    workbench: workbenchRevision(),
  }));
  const candidatesSettled = signal<{ epoch: object; state: CandidatesLoadState } | null>(null);
  const candidates = computed<CandidatesLoadState>(() => {
    const current = candidatesSettled();
    return current !== null && current.epoch === candidatesEpoch()
      ? current.state
      : { status: "loading" };
  });

  const contextEpoch = computed(() => ({
    mindId: props.mindId,
    query: searchQuery().trim(),
    preset: contextPreset(),
    revision: props.revision ?? 0,
    workbench: workbenchRevision(),
  }));
  const contextSettled = signal<{ epoch: object; state: ContextLoadState } | null>(null);
  const contextState = computed<ContextLoadState>(() => {
    const current = contextSettled();
    return current !== null && current.epoch === contextEpoch()
      ? current.state
      : { status: "loading" };
  });

  const crossEpoch = computed(() => ({
    mindId: props.mindId,
    runId: props.latestRunId,
    runs: props.runs,
    revision: props.revision ?? 0,
    workbench: workbenchRevision(),
  }));
  const crossSettled = signal<{ epoch: object; byFamily: Partial<Record<FamilyKind, ReadingItem[]>> } | null>(null);

  const trimmedQuery = computed(() => searchQuery().trim());
  const hasSearch = computed(() => trimmedQuery().length > 0);

  const latestCompleted = computed(() => {
    const state = loaded();
    if (state.status !== "ready" || props.runs < 2 || props.latestRunId === null) return false;
    const run = state.view.production.run;
    return run?.state === "completed" && run.runId === props.latestRunId;
  });

  // A same-view refresh keeps the column and its open evidence mounted until the new read lands;
  // signal writes happen only when the async read settles, outside the effect run.
  effect(() => {
    const mindId = props.mindId;
    const family = kind();
    const runId = props.latestRunId;
    const scoped = props.runs >= 2;
    const client = untracked(() => props.client);
    void props.revision;
    void workbenchRevision();
    const epoch = viewEpoch();
    let active = true;
    void loadFamily(mindId, family, scoped ? runId : null, { client }).then(
      (view) => {
        if (active) settled.set({ epoch, state: { status: "ready", view } });
      },
      () => {
        if (active) settled.set({ epoch, state: { status: "failed" } });
      },
    );
    return () => { active = false; };
  });

  // Load pending candidates count & queue whenever the Mind or revisions change.
  effect(() => {
    const mindId = props.mindId;
    const client = untracked(() => props.client);
    const epoch = candidatesEpoch();
    let active = true;
    void loadPendingCandidates(mindId, { client }).then(
      (result) => {
        if (active) {
          candidatesSettled.set({
            epoch,
            state: { status: "ready", items: result.items, restricted: result.restricted },
          });
        }
      },
      () => {
        if (active) {
          candidatesSettled.set({ epoch, state: { status: "failed" } });
        }
      },
    );
    return () => { active = false; };
  });

  // Load withdrawn Knowledge disclosure ledger whenever Mind or revisions change.
  effect(() => {
    const mindId = props.mindId;
    const ledgerNamespace = props.ledgerNamespace;
    void props.revision;
    void workbenchRevision();
    let active = true;
    void loadWithdrawnKnowledge(mindId, ledgerNamespace).then(
      (items) => {
        if (active) withdrawnItems.set(items);
      },
      () => {
        if (active) withdrawnItems.set([]);
      },
    );
    return () => { active = false; };
  });

  // Load Agent Context Preview only while the panel is open.
  effect(() => {
    if (!contextOpen()) return;
    const mindId = props.mindId;
    const client = untracked(() => props.client);
    const epoch = contextEpoch();
    let active = true;
    void loadContextPreview(mindId, epoch.query, epoch.preset, { client }).then(
      (preview) => {
        if (active) contextSettled.set({ epoch, state: { status: "ready", preview } });
      },
      () => {
        if (active) contextSettled.set({ epoch, state: { status: "failed" } });
      },
    );
    return () => { active = false; };
  });

  // Load all three families once per data epoch when the user starts searching so cross-tab match
  // hints show accurate counts across 记忆 / 知识 / 认知 without re-fetching on each keystroke.
  effect(() => {
    if (!hasSearch()) return;
    const mindId = props.mindId;
    const runId = props.latestRunId;
    const scoped = props.runs >= 2;
    const client = untracked(() => props.client);
    const epoch = crossEpoch();
    if (untracked(() => crossSettled())?.epoch === epoch) return;
    let active = true;
    void Promise.all(
      KINDS.map((family) =>
        loadFamily(mindId, family, scoped ? runId : null, { client }).then(
          (view) => [family, view.items] as const,
          () => [family, [] as ReadingItem[]] as const,
        ),
      ),
    ).then((entries) => {
      if (!active) return;
      const byFamily: Partial<Record<FamilyKind, ReadingItem[]>> = {};
      for (const [family, items] of entries) {
        byFamily[family] = items;
      }
      crossSettled.set({ epoch, byFamily });
    });
    return () => { active = false; };
  });

  const scopedItems = computed(() => {
    const state = loaded();
    if (state.status !== "ready") return [];
    const { items } = state.view;
    return latestCompleted() && scope() === "current"
      ? items.filter(belongsToLatestRun)
      : items;
  });

  const visible = computed(() => filterReadingItems(scopedItems(), searchQuery()));

  const crossTabHits = computed(() => {
    if (!hasSearch()) return [];
    const activeItems = loaded().status === "ready" ? (loaded() as { status: "ready"; view: FamilyView }).view.items : [];
    const cached = crossSettled();
    const sameEpoch = cached !== null && cached.epoch === crossEpoch();
    const byFamily: Record<FamilyKind, ReadingItem[]> = {
      memory: kind() === "memory" ? activeItems : (sameEpoch ? (cached.byFamily.memory ?? []) : []),
      knowledge: kind() === "knowledge" ? activeItems : (sameEpoch ? (cached.byFamily.knowledge ?? []) : []),
      cognition: kind() === "cognition" ? activeItems : (sameEpoch ? (cached.byFamily.cognition ?? []) : []),
    };
    return countCrossTabHits(byFamily, kind(), searchQuery());
  });

  const emptyMessage = computed(() => {
    const state = loaded();
    if (state.status !== "ready" || hasSearch() || visible().length) return null;
    const { kind: production, run } = state.view.production;
    if (production === "blank") return BLANK_SENTENCE;
    // Until the latest run is complete, only the run bar describes the outcome.
    if (production !== "readable" || run?.state !== "completed") return null;
    return emptySentence(kind(), props.name);
  });

  const candidateButtonLabel = computed(() => {
    const state = candidates();
    if (state.status !== "ready" || state.restricted) return "待审候选";
    return `待审候选 ${state.items.length}`;
  });

  function clearSearch() {
    searchQuery.set("");
  }

  function resolveWriteRefused(error: unknown): string {
    const returned = props.onWriteRefused?.(error);
    if (typeof returned === "string" && returned.length > 0) {
      return returned;
    }
    return accessMode() === "shared_sqlite"
      ? SHARED_SQLITE_WRITE_REFUSED
      : READ_ONLY_WRITE_REFUSED;
  }

  function openSupersede(item: ReadingItem) {
    if (accessMode() !== "read_write") return;
    mutationEpoch++;
    supersedeTarget.set(item);
    supersedeDraft.set(item.text);
    supersedeError.set(null);
    supersedeConflict.set(false);
    supersedeBusy.set(false);
    supersedeTargetGone.set(false);
    modalRefreshing.set(false);
  }

  function closeSupersede() {
    mutationEpoch++;
    supersedeTarget.set(null);
    supersedeDraft.set("");
    supersedeError.set(null);
    supersedeConflict.set(false);
    supersedeBusy.set(false);
    supersedeTargetGone.set(false);
    modalRefreshing.set(false);
  }

  function openRevoke(item: ReadingItem) {
    if (accessMode() !== "read_write") return;
    mutationEpoch++;
    revokeTarget.set(item);
    revokeError.set(null);
    revokeConflict.set(false);
    revokeBusy.set(false);
    revokeTargetGone.set(false);
    modalRefreshing.set(false);
  }

  function closeRevoke() {
    mutationEpoch++;
    revokeTarget.set(null);
    revokeError.set(null);
    revokeConflict.set(false);
    revokeBusy.set(false);
    revokeTargetGone.set(false);
    modalRefreshing.set(false);
  }

  function handleSupersedeConfirm() {
    const target = supersedeTarget();
    if (
      !target ||
      supersedeBusy() ||
      supersedeConflict() ||
      modalRefreshing() ||
      supersedeTargetGone()
    ) return;
    if (supersedeDraft().trim().length === 0) {
      supersedeError.set("请先填写新内容。");
      return;
    }
    const initiatedMind = props.mindId;
    const epoch = ++mutationEpoch;
    const isStale = () => props.mindId !== initiatedMind || epoch !== mutationEpoch;
    supersedeBusy.set(true);
    supersedeError.set(null);
    void supersedeKnowledgeItem(
      initiatedMind,
      target,
      supersedeDraft(),
      { client: props.client },
    ).then(
      () => {
        if (isStale()) return;
        closeSupersede();
        workbenchRevision.set(workbenchRevision() + 1);
        notice.set({ text: "已以新内容替代，旧内容保留在「此前的版本」中。" });
      },
      (error: unknown) => {
        if (isStale()) return;
        supersedeBusy.set(false);
        if (isKnowledgeConflict(error)) {
          supersedeConflict.set(true);
          supersedeError.set(null);
        } else if (isReadOnlySecondary(error)) {
          supersedeError.set(resolveWriteRefused(error));
        } else {
          supersedeError.set("暂时无法替代这条知识，请再试一次。");
        }
      },
    );
  }

  function handleRevokeConfirm() {
    const target = revokeTarget();
    if (
      !target ||
      revokeBusy() ||
      revokeConflict() ||
      modalRefreshing() ||
      revokeTargetGone()
    ) return;
    const initiatedMind = props.mindId;
    const epoch = ++mutationEpoch;
    const isStale = () => props.mindId !== initiatedMind || epoch !== mutationEpoch;
    revokeBusy.set(true);
    revokeError.set(null);
    void revokeKnowledgeItem(
      initiatedMind,
      target,
      { client: props.client },
      props.ledgerNamespace,
    ).then(
      () => {
        if (isStale()) return;
        closeRevoke();
        workbenchRevision.set(workbenchRevision() + 1);
        notice.set({ text: "已撤回该条知识，检索与上下文预览中已移除。" });
      },
      (error: unknown) => {
        if (isStale()) return;
        revokeBusy.set(false);
        if (isKnowledgeConflict(error)) {
          revokeConflict.set(true);
          revokeError.set(null);
        } else if (isReadOnlySecondary(error)) {
          revokeError.set(resolveWriteRefused(error));
        } else {
          revokeError.set("暂时无法撤回这条知识，请再试一次。");
        }
      },
    );
  }

  function handleRefreshConflict(mode: "supersede" | "revoke") {
    const target = mode === "supersede" ? supersedeTarget() : revokeTarget();
    if (!target || modalRefreshing()) return;
    const initiatedMind = props.mindId;
    const epoch = ++mutationEpoch;
    const isStale = () => props.mindId !== initiatedMind || epoch !== mutationEpoch;
    modalRefreshing.set(true);
    const scopedRun = props.runs >= 2 ? props.latestRunId : null;
    void loadFamily(initiatedMind, "knowledge", scopedRun, { client: props.client }).then(
      (view) => {
        if (isStale()) return;
        modalRefreshing.set(false);
        const fresh =
          view.items.find((entry) => entry.id === target.id) ??
          view.items.find((entry) =>
            entry.priorVersions?.some((pv) => pv.entryId === target.id),
          ) ??
          null;
        workbenchRevision.set(workbenchRevision() + 1);
        if (mode === "supersede") {
          supersedeConflict.set(false);
          if (fresh) {
            // Preserve the user's edited draft intact while updating target revision & snapshot.
            supersedeTarget.set(fresh);
            supersedeTargetGone.set(false);
            supersedeError.set(null);
          } else {
            supersedeTargetGone.set(true);
            supersedeError.set("这条知识已被其他进程替代或撤回，你的草稿仍保留在此。");
          }
        } else {
          revokeConflict.set(false);
          if (fresh) {
            revokeTarget.set(fresh);
            revokeTargetGone.set(false);
            revokeError.set(null);
          } else {
            revokeTargetGone.set(true);
            revokeError.set("这条知识已被其他进程替代或撤回。");
          }
        }
      },
      () => {
        if (isStale()) return;
        modalRefreshing.set(false);
        if (mode === "supersede") {
          supersedeError.set("暂时无法刷新最新内容，请再试一次。");
        } else {
          revokeError.set("暂时无法刷新最新内容，请再试一次。");
        }
      },
    );
  }

  function handleReview(candidate: PendingCandidate, action: "adopt" | "dismiss") {
    if (accessMode() === "read_only" || candidateBusyId() !== null) return;
    const initiatedMind = props.mindId;
    const epoch = ++reviewEpoch;
    const isStale = () => props.mindId !== initiatedMind || epoch !== reviewEpoch;
    candidateBusyId.set(candidate.id);
    candidateBusyAction.set(action);
    const access = props.client
      ? { client: props.client }
      : props.reviewClient
        ? { useClient: props.reviewClient }
        : {};
    void reviewCandidate(initiatedMind, candidate, action, access).then(
      () => {
        if (
          props.mindId === initiatedMind &&
          (epoch === reviewEpoch || candidateBusyId() === candidate.id)
        ) {
          candidateBusyId.set(null);
          candidateBusyAction.set(null);
        }
        if (isStale()) return;
        workbenchRevision.set(workbenchRevision() + 1);
        if (action === "adopt") {
          notice.set({
            text: "已采纳为记忆，检索与上下文预览已更新。",
            actionLabel: "去查看",
            onAction: () => {
              queueOpen.set(false);
              kind.set("memory");
              notice.set(null);
            },
          });
        } else {
          notice.set({ text: "已忽略该候选。" });
        }
      },
      (error: unknown) => {
        if (
          props.mindId === initiatedMind &&
          (epoch === reviewEpoch || candidateBusyId() === candidate.id)
        ) {
          candidateBusyId.set(null);
          candidateBusyAction.set(null);
        }
        if (isStale()) return;
        if (isReadOnlySecondary(error)) {
          notice.set({ text: resolveWriteRefused(error) });
        } else {
          notice.set({ text: "暂时无法处理该候选，请再试一次。" });
        }
      },
    );
  }

  return {
    kind,
    accessMode,
    scope,
    searchQuery,
    contextOpen,
    contextPreset,
    queueOpen,
    notice,
    candidateBusyId,
    candidateBusyAction,
    workbenchRevision,
    supersedeTarget,
    supersedeDraft,
    supersedeError,
    supersedeConflict,
    supersedeBusy,
    supersedeTargetGone,
    revokeTarget,
    revokeError,
    revokeConflict,
    revokeBusy,
    revokeTargetGone,
    modalRefreshing,
    withdrawnOpen,
    withdrawnItems,
    loaded,
    candidates,
    contextState,
    trimmedQuery,
    hasSearch,
    latestCompleted,
    visible,
    crossTabHits,
    emptyMessage,
    candidateButtonLabel,
    clearSearch,
    openSupersede,
    closeSupersede,
    openRevoke,
    closeRevoke,
    handleSupersedeConfirm,
    handleRevokeConfirm,
    handleRefreshConflict,
    handleReview,
  };
}

export function Families(props: FamiliesProps) {
  const {
    kind,
    accessMode,
    scope,
    searchQuery,
    contextOpen,
    contextPreset,
    queueOpen,
    notice,
    candidateBusyId,
    candidateBusyAction,
    supersedeTarget,
    supersedeDraft,
    supersedeError,
    supersedeConflict,
    supersedeBusy,
    supersedeTargetGone,
    revokeTarget,
    revokeError,
    revokeConflict,
    revokeBusy,
    revokeTargetGone,
    modalRefreshing,
    withdrawnOpen,
    withdrawnItems,
    loaded,
    candidates,
    contextState,
    trimmedQuery,
    hasSearch,
    latestCompleted,
    visible,
    crossTabHits,
    emptyMessage,
    candidateButtonLabel,
    clearSearch,
    openSupersede,
    closeSupersede,
    openRevoke,
    closeRevoke,
    handleSupersedeConfirm,
    handleRevokeConfirm,
    handleRefreshConflict,
    handleReview,
  } = createFamiliesController(props);

  const toggleButtonStyle = (active: boolean) => ({
    minHeight: 30,
    paddingHorizontal: 10,
    borderRadius: 8,
    borderWidth: 1,
    borderColor: active ? tokens.accent : tokens.control,
    backgroundColor: active ? tokens.accentBed : tokens.paper,
    alignItems: "center",
    justifyContent: "center",
  } as const);

  return (
    <View testID="families" style={{ flex: 1, minHeight: 0, gap: 12 }}>
      <View
        style={{
          flexDirection: "row",
          alignItems: "center",
          justifyContent: "space-between",
          flexWrap: "wrap",
          gap: 8,
        }}
      >
        <Tabs
          testID="families-tabs"
          orientation="horizontal"
          accessibilityLabel="内容"
          style={{
            flexDirection: "row",
            gap: 2,
            backgroundColor: tokens.panel,
            borderWidth: 1,
            borderColor: tokens.separator,
            borderRadius: 8,
            padding: 2,
            alignSelf: "flex-start",
          }}
        >
          <Each of={KINDS} key={(family) => family}>
            {(family) => (
              <Tab
                testID={`family-${family()}`}
                selected={!queueOpen() && kind() === family()}
                onPress={() => {
                  queueOpen.set(false);
                  kind.set(family());
                }}
                hoverStyle={hoverWash}
                focusVisibleStyle={focusRing}
                selectedStyle={{ backgroundColor: tokens.paper }}
                style={{
                  paddingHorizontal: 12,
                  paddingVertical: 4,
                  minHeight: 30,
                  borderRadius: 6,
                  alignItems: "center",
                  justifyContent: "center",
                }}
              >
                <Text
                  style={{
                    fontFamily: tokens.sans,
                    fontSize: 13.5,
                    fontWeight: !queueOpen() && kind() === family() ? 600 : 500,
                    color: !queueOpen() && kind() === family() ? tokens.ink : tokens.inkSecondary,
                  }}
                >
                  {FAMILY_LABELS[family()]}
                </Text>
              </Tab>
            )}
          </Each>
        </Tabs>

        <View
          style={{
            flexDirection: "row",
            flexWrap: "wrap",
            alignItems: "center",
            gap: 8,
          }}
        >
          <View
            testID="toggle-candidate-queue"
            role="button"
            accessibilityLabel={candidateButtonLabel()}
            accessibilityState={{ pressed: queueOpen() }}
            onPress={() => queueOpen.set(!queueOpen())}
            hoverStyle={hoverWash}
            focusVisibleStyle={focusRing}
            style={toggleButtonStyle(queueOpen())}
          >
            <Text
              style={{
                fontFamily: tokens.sans,
                fontSize: 12.5,
                fontWeight: queueOpen() ? 600 : 500,
                color: queueOpen() ? tokens.accent : tokens.ink,
              }}
            >
              {candidateButtonLabel()}
            </Text>
          </View>
          <View
            testID="toggle-context-preview"
            role="button"
            accessibilityLabel="模拟 Agent 上下文"
            accessibilityState={{ pressed: contextOpen() }}
            onPress={() => contextOpen.set(!contextOpen())}
            hoverStyle={hoverWash}
            focusVisibleStyle={focusRing}
            style={toggleButtonStyle(contextOpen())}
          >
            <Text
              style={{
                fontFamily: tokens.sans,
                fontSize: 12.5,
                fontWeight: contextOpen() ? 600 : 500,
                color: contextOpen() ? tokens.accent : tokens.ink,
              }}
            >
              模拟 Agent 上下文
            </Text>
          </View>
          <If when={latestCompleted() && !queueOpen()}>
            <ScopeRow scope={scope()} onScope={(next) => scope.set(next)} />
          </If>
        </View>
      </View>

      <SearchBar
        query={searchQuery()}
        onQueryChange={(next) => {
          searchQuery.set(next);
          if (queueOpen() && next.trim().length > 0) {
            queueOpen.set(false);
          }
        }}
        onClear={clearSearch}
        matchCount={loaded().status === "ready" && !queueOpen() ? visible().length : null}
      />

      <If when={notice()}>
        {(currentNotice) => (
          <View
            testID="workbench-notice"
            role="status"
            style={{
              flexDirection: "row",
              flexWrap: "wrap",
              alignItems: "center",
              justifyContent: "space-between",
              gap: 8,
              paddingHorizontal: 12,
              paddingVertical: 8,
              borderRadius: 8,
              borderWidth: 1,
              borderColor: tokens.separator,
              backgroundColor: tokens.panel,
            }}
          >
            <Text
              accessibilityLiveRegion="polite"
              style={{
                flex: 1,
                minWidth: 160,
                fontFamily: tokens.sans,
                fontSize: 13,
                lineHeight: 20,
                color: tokens.ink,
              }}
            >
              {currentNotice().text}
            </Text>
            <View style={{ flexDirection: "row", alignItems: "center", gap: 6 }}>
              <If when={currentNotice().actionLabel && currentNotice().onAction}>
                <View
                  testID="workbench-notice-action"
                  role="button"
                  onPress={currentNotice().onAction}
                  hoverStyle={{ backgroundColor: tokens.accentBed }}
                  focusVisibleStyle={focusRing}
                  style={{
                    minHeight: 26,
                    paddingHorizontal: 8,
                    borderRadius: 6,
                    alignItems: "center",
                    justifyContent: "center",
                  }}
                >
                  <Text
                    style={{
                      fontFamily: tokens.sans,
                      fontSize: 12.5,
                      fontWeight: 500,
                      color: tokens.accent,
                    }}
                  >
                    {currentNotice().actionLabel}
                  </Text>
                </View>
              </If>
              <View
                testID="workbench-notice-close"
                role="button"
                accessibilityLabel="关闭"
                onPress={() => notice.set(null)}
                hoverStyle={hoverWash}
                focusVisibleStyle={focusRing}
                style={{
                  minHeight: 26,
                  paddingHorizontal: 8,
                  borderRadius: 6,
                  alignItems: "center",
                  justifyContent: "center",
                }}
              >
                <Text
                  style={{
                    fontFamily: tokens.sans,
                    fontSize: 12.5,
                    fontWeight: 500,
                    color: tokens.inkSecondary,
                  }}
                >
                  关闭
                </Text>
              </View>
            </View>
          </View>
        )}
      </If>

      <If when={!queueOpen() && !contextOpen() && loaded().status === "failed"}>
        <Text
          testID="reading-failed"
          style={{ fontFamily: tokens.sans, fontSize: 14, lineHeight: 21.7, color: tokens.ink }}
        >
          {READING_FAILED}
        </Text>
      </If>

      <If when={queueOpen() || contextOpen() || loaded().status === "ready"}>
        <Scroll
          testID="family-list"
          role="list"
          accessibilityLabel={queueOpen() ? "待审候选队列" : FAMILY_LABELS[kind()]}
          style={{ flex: 1, minHeight: 0 }}
          contentStyle={{ gap: 10, paddingBottom: 12 }}
        >
          <If when={contextOpen()}>
            <ContextPreview
              preset={contextPreset()}
              onPresetChange={(next) => contextPreset.set(next)}
              onClose={() => contextOpen.set(false)}
              loading={contextState().status === "loading"}
              failed={contextState().status === "failed"}
              preview={contextState().status === "ready" ? (contextState() as { status: "ready"; preview: ContextPreviewView }).preview : null}
            />
          </If>

          <If when={queueOpen()}>
            <CandidateQueue
              mindId={props.mindId}
              client={props.client}
              items={candidates().status === "ready" ? (candidates() as { status: "ready"; items: PendingCandidate[]; restricted: boolean }).items : []}
              restricted={candidates().status === "ready" ? (candidates() as { status: "ready"; items: PendingCandidate[]; restricted: boolean }).restricted : false}
              accessMode={accessMode()}
              loading={candidates().status === "loading"}
              failed={candidates().status === "failed"}
              busyId={candidateBusyId()}
              busyAction={candidateBusyAction()}
              onAdopt={(candidate) => handleReview(candidate, "adopt")}
              onDismiss={(candidate) => handleReview(candidate, "dismiss")}
              onClose={() => queueOpen.set(false)}
            />
          </If>

          <If when={!queueOpen()}>
            <If when={loaded().status === "failed"}>
              <Text
                testID="reading-failed"
                style={{ fontFamily: tokens.sans, fontSize: 14, lineHeight: 21.7, color: tokens.ink }}
              >
                {READING_FAILED}
              </Text>
            </If>

            <If when={loaded().status === "ready"}>
              <If when={emptyMessage()}>
                <Text
                  testID="family-empty"
                  style={{
                    fontFamily: tokens.sans,
                    fontSize: 14,
                    lineHeight: 21.7,
                    color: tokens.ink,
                  }}
                >
                  {emptyMessage()}
                </Text>
              </If>

              <If when={hasSearch() && visible().length === 0}>
                <View
                  testID="search-empty"
                  style={{
                    backgroundColor: tokens.panel,
                    borderWidth: 1,
                    borderColor: tokens.separator,
                    borderRadius: 8,
                    padding: 16,
                    gap: 10,
                    alignItems: "flex-start",
                  }}
                >
                  <Text
                    style={{
                      fontFamily: tokens.sans,
                      fontSize: 14,
                      lineHeight: 21.7,
                      color: tokens.ink,
                    }}
                  >
                    {`没有找到匹配「${trimmedQuery()}」的${FAMILY_LABELS[kind()]}。`}
                  </Text>
                  <If when={crossTabHits().length > 0}>
                    <View
                      testID="search-cross-tab"
                      style={{
                        flexDirection: "row",
                        flexWrap: "wrap",
                        alignItems: "center",
                        gap: 8,
                      }}
                    >
                      <Each of={crossTabHits()} key={(hit) => hit.family}>
                        {(hit) => (
                          <View
                            testID={`search-cross-tab-${hit().family}`}
                            role="button"
                            onPress={() => {
                              queueOpen.set(false);
                              if (scope() === "current") scope.set("all");
                              kind.set(hit().family);
                            }}
                            hoverStyle={{ backgroundColor: tokens.accentBed }}
                            focusVisibleStyle={focusRing}
                            style={{
                              minHeight: 28,
                              paddingHorizontal: 10,
                              borderRadius: 8,
                              borderWidth: 1,
                              borderColor: tokens.control,
                              backgroundColor: tokens.paper,
                              alignItems: "center",
                              justifyContent: "center",
                            }}
                          >
                            <Text
                              style={{
                                fontFamily: tokens.sans,
                                fontSize: 12.5,
                                fontWeight: 500,
                                color: tokens.accent,
                              }}
                            >
                              {`「${hit().label}」中有 ${hit().count} 条匹配`}
                            </Text>
                          </View>
                        )}
                      </Each>
                    </View>
                  </If>
                  <View
                    testID="search-empty-clear"
                    role="button"
                    accessibilityLabel="清空搜索"
                    onPress={clearSearch}
                    hoverStyle={hoverWash}
                    focusVisibleStyle={focusRing}
                    style={{
                      minHeight: 30,
                      paddingHorizontal: 12,
                      borderRadius: 8,
                      borderWidth: 1,
                      borderColor: tokens.control,
                      backgroundColor: tokens.paper,
                      alignItems: "center",
                      justifyContent: "center",
                    }}
                  >
                    <Text
                      style={{
                        fontFamily: tokens.sans,
                        fontSize: 12.5,
                        fontWeight: 500,
                        color: tokens.ink,
                      }}
                    >
                      清空搜索
                    </Text>
                  </View>
                </View>
              </If>

              <Each of={visible()} key={(item) => item.id}>
                {(item, index) => (
                  <Item
                    index={index()}
                    kind={kind()}
                    item={item()}
                    mindId={props.mindId}
                    client={props.client}
                    accessMode={accessMode()}
                    onSupersede={kind() === "knowledge" ? openSupersede : undefined}
                    onRevoke={kind() === "knowledge" ? openRevoke : undefined}
                  />
                )}
              </Each>

              <If when={kind() === "knowledge" && withdrawnItems().length > 0}>
                <View style={{ gap: 8, paddingTop: 8 }}>
                  <View
                    testID="withdrawn-toggle"
                    role="button"
                    accessibilityLabel={
                      withdrawnOpen()
                        ? `收起已撤回（${withdrawnItems().length}）`
                        : `查看已撤回（${withdrawnItems().length}）`
                    }
                    accessibilityState={{ expanded: withdrawnOpen() }}
                    onPress={() => withdrawnOpen.set(!withdrawnOpen())}
                    hoverStyle={hoverWash}
                    focusVisibleStyle={focusRing}
                    style={{
                      alignSelf: "flex-start",
                      minHeight: 30,
                      paddingHorizontal: 10,
                      borderRadius: 6,
                      alignItems: "center",
                      justifyContent: "center",
                    }}
                  >
                    <Text
                      style={{
                        fontFamily: tokens.sans,
                        fontSize: 12.5,
                        fontWeight: 500,
                        color: tokens.inkSecondary,
                      }}
                    >
                      {withdrawnOpen()
                        ? `收起已撤回（${withdrawnItems().length}）`
                        : `查看已撤回（${withdrawnItems().length}）`}
                    </Text>
                  </View>
                  <If when={withdrawnOpen()}>
                    <View testID="withdrawn-list" style={{ gap: 8 }}>
                      <Text
                        style={{
                          fontFamily: tokens.sans,
                          fontSize: 12.5,
                          lineHeight: 18.75,
                          color: tokens.inkSecondary,
                        }}
                      >
                        已撤回的条目不会出现在上方列表、检索结果或 Agent 上下文预览中。
                      </Text>
                      <Each of={withdrawnItems()} key={(item) => item.entryId}>
                        {(item) => (
                          <View
                            style={{
                              backgroundColor: tokens.panel,
                              borderWidth: 1,
                              borderColor: tokens.separator,
                              borderRadius: 8,
                              paddingHorizontal: 12,
                              paddingVertical: 10,
                              gap: 4,
                            }}
                          >
                            <Text
                              style={{
                                fontFamily: tokens.sans,
                                fontSize: 14.5,
                                lineHeight: 23.2,
                                color: tokens.inkSecondary,
                              }}
                            >
                              {item().text}
                            </Text>
                            <View
                              style={{
                                flexDirection: "row",
                                flexWrap: "wrap",
                                alignItems: "center",
                                columnGap: 8,
                                rowGap: 2,
                              }}
                            >
                              <Text
                                style={{
                                  fontFamily: tokens.sans,
                                  fontSize: 11.5,
                                  lineHeight: 18,
                                  color: tokens.inkSecondary,
                                  backgroundColor: tokens.paper,
                                  borderWidth: 1,
                                  borderColor: tokens.separator,
                                  paddingHorizontal: 6,
                                  borderRadius: 9999,
                                }}
                              >
                                已撤回
                              </Text>
                              <If when={item().date}>
                                {(date) => (
                                  <Text
                                    style={{
                                      fontFamily: tokens.sans,
                                      fontSize: 12.5,
                                      lineHeight: 18.75,
                                      color: tokens.inkLabel,
                                    }}
                                  >
                                    {date()}
                                  </Text>
                                )}
                              </If>
                              <If when={item().path}>
                                {(path) => (
                                  <Text
                                    style={{
                                      fontFamily: 'ui-monospace, "SF Mono", Menlo, Consolas, monospace',
                                      fontSize: 12.5,
                                      lineHeight: 18.75,
                                      color: tokens.inkLabel,
                                    }}
                                  >
                                    {path()}
                                  </Text>
                                )}
                              </If>
                            </View>
                          </View>
                        )}
                      </Each>
                    </View>
                  </If>
                </View>
              </If>
            </If>
          </If>
        </Scroll>
      </If>

      <SupersedeKnowledgeDialog
        target={supersedeTarget()}
        draft={supersedeDraft()}
        error={supersedeError()}
        conflict={supersedeConflict()}
        targetGone={supersedeTargetGone()}
        busy={supersedeBusy()}
        refreshing={modalRefreshing()}
        onDraftChange={(value) => {
          supersedeDraft.set(value);
          if (supersedeError() && !supersedeTargetGone()) supersedeError.set(null);
        }}
        onRefresh={() => handleRefreshConflict("supersede")}
        onConfirm={handleSupersedeConfirm}
        onCancel={closeSupersede}
      />

      <RevokeKnowledgeDialog
        target={revokeTarget()}
        error={revokeError()}
        conflict={revokeConflict()}
        targetGone={revokeTargetGone()}
        busy={revokeBusy()}
        refreshing={modalRefreshing()}
        onRefresh={() => handleRefreshConflict("revoke")}
        onConfirm={handleRevokeConfirm}
        onCancel={closeRevoke}
      />
    </View>
  );
}
