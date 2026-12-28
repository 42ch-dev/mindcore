import { computed, Scroll, signal, Storage, Text, View, windowSize } from "nsh";
import { Dialog } from "nsh/base";
import type { InputRef, ViewRef } from "nsh";
import type { MindcoreClient, ProfileView } from "mindcore";
import {
  CREATE_FAILED, LOAD_FAILED, READ_ONLY_PROMOTE_BUSY, READ_ONLY_PROMOTE_FAILED,
  READ_ONLY_PROMOTE_LABEL, READ_ONLY_STATUS, READ_ONLY_STILL_LOCKED, READ_ONLY_WRITE_REFUSED,
  SAVE_FAILED, SHARED_SQLITE_STATUS, SHARED_SQLITE_STILL_LOCKED, SHARED_SQLITE_WRITE_REFUSED,
  UNFINISHED_SENTENCE,
  definitionProblem, emptyDraft, hasNoName, hostAuthorityRoot, isReadOnlySecondary, isStoreWriterLocked,
  normalizeAccessMode, readMinds, saveDefinition, startMind, stateSentence,
} from "./state/minds";
import type { AccessMode, DefinitionDraft, MindEntry, UseClient } from "./state/minds";
import { createEmbedderStore } from "./state/embedder";
import { ConnectDialog } from "./ui/ConnectDialog";
import { Creation } from "./ui/Creation";
import { Definition } from "./ui/Definition";
import { Rail } from "./ui/Rail";
import { focusRing, hoverWash, StateSentence, tokens, Window } from "./ui/Window";
import { harnessViewOf, storagePreferences } from "./state/harness";
import { attachReader, type FamilyKind } from "./state/reading";
import { windowFlow, type WindowHost } from "./state/windowFlow";
import { Families } from "./ui/Families";
import { RunBar } from "./ui/RunBar";
import { ImportSheet } from "./ui/ImportSheet";
import { HarnessDialog } from "./ui/HarnessDialog";

type FinishedMind = MindEntry & { definition: ProfileView };

interface State {
  minds: MindEntry[];
  phase: "loading" | "failed" | "ready" | "saving";
  creating: boolean;
  selectedId: string | null;
  definitionOpen: boolean;
  draft: DefinitionDraft;
  nameMissing: boolean;
  failure: string | null;
}

export function createViewer(useClient: UseClient, onFinishedChange?: (mind: FinishedMind | null) => void) {
  const view = signal<State>({
    minds: [], phase: "loading", selectedId: null, definitionOpen: false,
    creating: false, draft: emptyDraft(), nameMissing: false, failure: null,
  });
  const accessMode = signal<AccessMode>("read_write");
  const promoteFeedback = signal<string | null>(null);
  const promoting = signal(false);
  const drafts = new Map<string, DefinitionDraft>();
  let nameInput: InputRef | null = null;
  let importButton: ViewRef | null = null;

  function secondaryStatus(): string {
    return accessMode() === "shared_sqlite" ? SHARED_SQLITE_STATUS : READ_ONLY_STATUS;
  }

  function secondaryStillLocked(): string {
    return accessMode() === "shared_sqlite" ? SHARED_SQLITE_STILL_LOCKED : READ_ONLY_STILL_LOCKED;
  }

  function secondaryWriteRefused(): string {
    return accessMode() === "shared_sqlite" ? SHARED_SQLITE_WRITE_REFUSED : READ_ONLY_WRITE_REFUSED;
  }

  function syncAccessMode(mode: AccessMode) {
    if (mode === "read_write") {
      if (accessMode() !== "read_write") {
        accessMode.set("read_write");
        promoteFeedback.set(null);
      }
      return;
    }
    if (accessMode() !== mode) {
      accessMode.set(mode);
    }
  }

  function markReadOnly(feedback?: string, mode?: "shared_sqlite" | "read_only") {
    const nextMode = mode ?? (accessMode() === "shared_sqlite" ? "shared_sqlite" : "read_only");
    accessMode.set(nextMode);
    if (feedback !== undefined) {
      promoteFeedback.set(feedback);
    }
  }

  function runWithTracking<T>(
    runner: <R>(work: (client: MindcoreClient) => Promise<R>) => Promise<R>,
    work: (client: MindcoreClient) => Promise<T>,
  ): Promise<T> {
    return runner(async (client) => {
      const mode = normalizeAccessMode(client.accessMode());
      syncAccessMode(mode);
      try {
        return await work(client);
      } catch (error) {
        if (isReadOnlySecondary(error)) {
          const currentMode = normalizeAccessMode(client.accessMode());
          const nextMode = currentMode === "shared_sqlite" ? "shared_sqlite" : "read_only";
          markReadOnly(
            nextMode === "shared_sqlite" ? SHARED_SQLITE_WRITE_REFUSED : READ_ONLY_WRITE_REFUSED,
            nextMode,
          );
        }
        throw error;
      }
    });
  }

  const trackedUseClient: UseClient = (work) => runWithTracking(useClient, work);
  if (useClient.review) {
    const reviewRunner = useClient.review;
    trackedUseClient.review = (work) => runWithTracking(reviewRunner, work);
  }

  function current() {
    const state = view();
    if (state.creating || state.phase === "loading" || state.phase === "failed") return null;
    return state.minds.find((mind) => mind.id === state.selectedId) ?? null;
  }

  function finishing() {
    const mind = current();
    return mind?.production.kind === "unfinished_setup" && mind.definition === null ? mind : null;
  }

  function finished(): FinishedMind | null {
    const mind = current();
    return mind?.definition ? mind as FinishedMind : null;
  }

  let lastFinishedId: string | undefined;
  function syncFinished() {
    const mind = finished();
    if (mind?.id === lastFinishedId) return;
    lastFinishedId = mind?.id;
    onFinishedChange?.(mind);
  }

  function focusName() {
    queueMicrotask(() => nameInput?.focus());
  }

  function selectMind(id: string) {
    if (view().phase !== "ready") return;
    view.update((state) => ({
      ...state, creating: false, selectedId: id, definitionOpen: false,
      draft: drafts.get(id) ?? emptyDraft(), nameMissing: false, failure: null,
    }));
    syncFinished();
    if (finishing()) focusName();
  }

  function newMind() {
    if (view().phase === "failed") {
      void load();
      return;
    }
    if (view().phase !== "ready" || accessMode() !== "read_write") return;
    if (!view().creating) {
      view.update((state) => ({
        ...state, creating: true, definitionOpen: false,
        draft: emptyDraft(), nameMissing: false, failure: null,
      }));
    }
    syncFinished();
    focusName();
  }

  function cancelForm() {
    const state = view();
    if (state.phase !== "ready" || !state.selectedId) return;
    if (!state.creating) drafts.delete(state.selectedId);
    selectMind(state.selectedId);
  }

  function editDraft(field: keyof DefinitionDraft, value: string) {
    const state = view();
    if (state.phase !== "ready") return;
    const target = finishing();
    if (!state.creating && !target) return;
    const draft = { ...state.draft, [field]: value };
    if (target) drafts.set(target.id, draft);
    view.update((current) => ({ ...current, draft, nameMissing: false, failure: null }));
  }

  function showMinds(minds: MindEntry[], savedId: string | null) {
    const selected = savedId ? minds.find((mind) => mind.id === savedId) : minds[0];
    if (savedId && !selected) {
      readFailed(savedId);
      return;
    }
    const showDefinition = !!(savedId && selected?.definition);
    view.update((state) => ({
      ...state, phase: "ready", minds, selectedId: selected?.id ?? null,
      creating: !selected, definitionOpen: showDefinition,
      draft: selected && !selected.definition ? drafts.get(selected.id) ?? emptyDraft() : emptyDraft(),
    }));
    syncFinished();
    if (showDefinition && accessMode() === "read_write") focusImport();
    else if (!selected || finishing()) focusName();
  }

  function readFailed(savedId: string | null) {
    view.update((state) => ({
      ...state, phase: "failed", creating: false, selectedId: savedId, minds: [], definitionOpen: false,
    }));
    syncFinished();
  }

  async function load() {
    const savedId = view().selectedId;
    view.update((state) => ({ ...state, phase: "loading" }));
    syncFinished();
    let minds: MindEntry[];
    try {
      minds = await trackedUseClient(readMinds);
    } catch {
      readFailed(savedId);
      return;
    }
    showMinds(minds, savedId);
  }

  async function tryPromoteWriter(): Promise<boolean> {
    if (promoting()) return false;
    promoting.set(true);
    promoteFeedback.set(null);
    let promoted: AccessMode;
    let refreshed: MindEntry[] | null = null;
    try {
      const outcome = await trackedUseClient(async (client) => {
        const mode = normalizeAccessMode(await client.tryPromoteWriter());
        if (mode !== "read_write") {
          return { mode, minds: null as MindEntry[] | null };
        }
        let minds: MindEntry[] | null = null;
        try {
          minds = await readMinds(client);
        } catch {
          minds = null;
        }
        return { mode, minds };
      });
      promoted = outcome.mode;
      refreshed = outcome.minds;
    } catch (error) {
      if (isStoreWriterLocked(error)) {
        markReadOnly(secondaryStillLocked());
      } else if (isReadOnlySecondary(error)) {
        markReadOnly(secondaryWriteRefused());
      } else {
        markReadOnly(READ_ONLY_PROMOTE_FAILED);
      }
      return false;
    } finally {
      promoting.set(false);
    }
    if (promoted !== "read_write") {
      markReadOnly(
        promoted === "shared_sqlite" ? SHARED_SQLITE_STILL_LOCKED : READ_ONLY_STILL_LOCKED,
        promoted,
      );
      return false;
    }
    syncAccessMode("read_write");
    if (view().phase === "failed") {
      await load();
    } else if (refreshed !== null) {
      const minds = refreshed;
      view.update((state) => state.phase === "ready" ? { ...state, minds } : state);
      syncFinished();
    }
    return true;
  }

  async function submit() {
    const state = view();
    if (state.phase !== "ready") return;
    const target = finishing();
    if (!state.creating && !target) return;
    if (accessMode() !== "read_write") {
      const refusal = secondaryWriteRefused();
      markReadOnly(refusal);
      view.update((current) => ({ ...current, failure: refusal }));
      return;
    }
    if (hasNoName(state.draft)) {
      view.update((current) => ({ ...current, nameMissing: true, failure: null }));
      focusName();
      return;
    }
    const failure = definitionProblem(state.draft);
    if (failure) {
      view.update((current) => ({ ...current, nameMissing: false, failure }));
      return;
    }
    view.update((current) => ({ ...current, phase: "saving", nameMissing: false, failure: null }));
    let savedId: string | null = null;
    let minds: MindEntry[];
    try {
      minds = await trackedUseClient(async (client) => {
        if (target) {
          await saveDefinition(client, target.id, state.draft);
          savedId = target.id;
          drafts.delete(target.id);
        } else {
          const started = await startMind(client, state.draft);
          savedId = started.id;
          if (!started.definition) drafts.set(started.id, state.draft);
        }
        return readMinds(client);
      });
    } catch (error) {
      // Once committed, only the read may be retried, never creation.
      if (savedId) readFailed(savedId);
      else if (isReadOnlySecondary(error)) {
        view.update((current) => ({ ...current, phase: "ready", failure: secondaryWriteRefused() }));
      } else {
        view.update((current) => ({ ...current, phase: "ready", failure: target ? SAVE_FAILED : CREATE_FAILED }));
      }
      return;
    }
    showMinds(minds, savedId);
  }

  function toggleDefinition() {
    view.update((state) => ({ ...state, definitionOpen: !state.definitionOpen }));
  }

  function nameRef(node: InputRef | null) {
    nameInput = node;
    if (node) node.focus();
  }

  function importRef(node: ViewRef | null) {
    importButton = node;
    if (node && view().definitionOpen) node.focus();
  }

  function focusImport() {
    queueMicrotask(() => importButton?.focus());
  }

  return { view, accessMode, promoteFeedback, promoting, secondaryStatus, secondaryWriteRefused,
    syncAccessMode, markReadOnly, trackedUseClient,
    tryPromoteWriter, current, finishing, finished, load, selectMind, newMind, cancelForm, editDraft, submit,
    toggleDefinition, nameRef, importRef, focusImport };
}

export function MindWindow(props: { useClient: UseClient; host: WindowHost }) {
  const viewer = createViewer(props.useClient, (mind) => {
    family.set("memory");
    flow.select(mind);
  });
  const { view, current, finishing, finished } = viewer;
  const readOnly = computed(() => viewer.accessMode() !== "read_write");
  attachReader(viewer.trackedUseClient);
  const family = signal<FamilyKind>("memory");
  const harnessDialogOpen = signal(false);
  const embedder = createEmbedderStore();
  const connectOpen = signal(false);
  const authorityRoot = signal("");
  const flow = windowFlow(viewer.trackedUseClient, props.host, (info) => {
    view.update((state) => ({
      ...state,
      minds: state.minds.map((entry) => entry.id === info.id ? { ...entry, production: info.production } : entry),
    }));
  }, { preference: storagePreferences });
  const harness = computed(() => harnessViewOf(flow.discovering(), flow.destination(), flow.selectedKey()));
  const selection = computed(() => finished()?.id);
  flow.select(finished());

  function closeSheet(duplicate = false) {
    flow.closePreview(duplicate);
    if (!flow.notice()) viewer.focusImport();
  }

  function closeBar() {
    flow.dismiss();
    viewer.focusImport();
  }

  function showJudgments() {
    family.set("cognition");
    closeBar();
  }

  function openImport() {
    if (readOnly()) return;
    flow.openImport();
  }

  function confirmImport(batch: Parameters<typeof flow.confirm>[0]) {
    if (readOnly()) {
      viewer.markReadOnly(viewer.secondaryWriteRefused());
      closeSheet();
      return;
    }
    return flow.confirm(batch);
  }

  function resumeRun() {
    if (readOnly()) {
      viewer.markReadOnly(viewer.secondaryWriteRefused());
      return;
    }
    flow.resume();
  }

  function approveNotice() {
    if (readOnly()) {
      viewer.markReadOnly(viewer.secondaryWriteRefused());
      closeSheet();
      return;
    }
    flow.approve();
  }

  const selectedPage = computed(() => flow.page()?.id === selection() ? flow.page() : null);
  const bar = computed(() => selectedPage()?.bar ?? null);
  void viewer.load();
  void embedder.load();
  void Storage.getItem("authorityRoot").then((stored) => {
    authorityRoot.set(stored || hostAuthorityRoot() || "");
  });
  void flow.startHarnessDiscovery();
  return (
    <Window rail={
      <Rail
        minds={view().minds}
        active={flow.active()}
        currentId={view().creating ? null : view().selectedId}
        busy={view().phase === "loading" || view().phase === "saving"}
        loadFailed={view().phase === "failed"}
        readOnly={readOnly()}
        harness={harness()}
        harnessDialogOpen={harnessDialogOpen()}
        onNew={viewer.newMind}
        onSelect={viewer.selectMind}
        onHarnessDialogOpenChange={(open) => harnessDialogOpen.set(open)}
      />
    }>
      <If when={readOnly()}>
        <View
          testID="readonly-banner"
          role="status"
          style={{
            flexDirection: "row",
            flexWrap: "wrap",
            alignItems: "center",
            justifyContent: "space-between",
            gap: 10,
            paddingHorizontal: 14,
            paddingVertical: 10,
            borderWidth: 1,
            borderColor: tokens.separator,
            borderRadius: 8,
            backgroundColor: tokens.panel,
          }}
        >
          <View style={{ flex: 1, minWidth: 180, gap: 2 }}>
            <Text
              testID="readonly-status"
              accessibilityLiveRegion="polite"
              style={{
                fontFamily: tokens.sans,
                fontSize: 13,
                lineHeight: 20.8,
                color: tokens.inkSecondary,
              }}
            >
              {viewer.secondaryStatus()}
            </Text>
            <If when={viewer.promoteFeedback()}>
              {(feedback) => (
                <Text
                  testID="readonly-feedback"
                  accessibilityLiveRegion="polite"
                  style={{
                    fontFamily: tokens.sans,
                    fontSize: 12.5,
                    lineHeight: 18.75,
                    color: tokens.inkLabel,
                  }}
                >
                  {feedback()}
                </Text>
              )}
            </If>
          </View>
          <View
            testID="readonly-promote"
            role="button"
            disabled={viewer.promoting()}
            accessibilityLabel={READ_ONLY_PROMOTE_LABEL}
            accessibilityState={{ disabled: viewer.promoting() }}
            onPress={() => void viewer.tryPromoteWriter()}
            hoverStyle={viewer.promoting() ? undefined : hoverWash}
            focusVisibleStyle={focusRing}
            style={{
              flexShrink: 0,
              minHeight: 30,
              paddingHorizontal: 12,
              borderRadius: 8,
              borderWidth: 1,
              borderColor: tokens.control,
              backgroundColor: tokens.paper,
              alignItems: "center",
              justifyContent: "center",
              opacity: viewer.promoting() ? 0.6 : 1,
            }}
          >
            <Text style={{ fontFamily: tokens.sans, fontSize: 12.5, fontWeight: 500, color: tokens.ink }}>
              {viewer.promoting() ? READ_ONLY_PROMOTE_BUSY : READ_ONLY_PROMOTE_LABEL}
            </Text>
          </View>
        </View>
      </If>
      <If when={view().phase === "failed"}>
        <StateSentence>{LOAD_FAILED}</StateSentence>
      </If>
      <If when={view().creating || finishing() !== null}>
        <View style={{ width: "100%", maxWidth: 560, gap: 20 }}>
          <If when={harness().status === "unavailable"}>
            <View style={{ flexDirection: "row", alignItems: "center", gap: 8, minWidth: 0 }}>
              <Text
                testID="onboarding-harness-unavailable"
                accessibilityLiveRegion="polite"
                style={{
                  flex: 1, minWidth: 0, fontFamily: tokens.sans, fontSize: 12.5,
                  lineHeight: 18.75, color: tokens.inkSecondary,
                }}
              >
                {harness().sentence}
              </Text>
              <View
                testID="onboarding-harness-open"
                role="button"
                accessibilityLabel="打开分析工具与模型设置"
                onPress={() => harnessDialogOpen.set(true)}
                hoverStyle={hoverWash}
                focusVisibleStyle={focusRing}
                style={{
                  flexShrink: 0, minHeight: 28, paddingHorizontal: 8, borderRadius: 6,
                  justifyContent: "center", alignItems: "center",
                }}
              >
                <Text style={{ fontFamily: tokens.sans, fontSize: 12.5, color: tokens.ink }}>设置</Text>
              </View>
            </View>
          </If>
          <Creation
            title={view().creating ? "新建 Mind" : (finishing()?.name ?? "")}
            lead={view().creating ? "先写明这个 Mind 代表谁或什么。创建后再导入资料。" : undefined}
            notice={view().creating ? undefined : UNFINISHED_SENTENCE}
            draft={view().draft}
            nameMissing={view().nameMissing}
            failure={view().failure}
            submitting={view().phase === "saving"}
            readOnly={readOnly()}
            submitLabel={view().creating ? "创建 Mind" : "完成创建"}
            onDraft={viewer.editDraft}
            onSubmit={viewer.submit}
            onCancel={view().selectedId ? viewer.cancelForm : undefined}
            nameRef={viewer.nameRef}
          />
        </View>
      </If>
      <If when={finished()}>
        {(mind) => (
          <View style={{ position: "relative", width: "100%", minWidth: 0 }}>
            <Definition
              entry={mind()} open={view().definitionOpen} onToggle={viewer.toggleDefinition}
              importRef={viewer.importRef} onImport={openImport}
              available={mind().production.kind !== "unavailable"}
              secondary={flow.blocked() || !!bar()}
              readOnly={readOnly()}
            />
            <If when={mind().production.kind !== "unavailable"}>
              {/* Anchored beside Definition's 导入 button without touching the shared Definition file. */}
              <View
                testID="connect-ai"
                role="button"
                accessibilityLabel="连接 AI 助手"
                onPress={() => connectOpen.set(true)}
                hoverStyle={hoverWash}
                focusVisibleStyle={focusRing}
                style={{
                  position: "absolute",
                  right: 72,
                  top: 0,
                  height: 34,
                  minHeight: 34,
                  paddingHorizontal: 12,
                  borderRadius: 8,
                  borderWidth: 1,
                  borderColor: tokens.control,
                  backgroundColor: tokens.paper,
                  alignItems: "center",
                  justifyContent: "center",
                }}
              >
                <Text style={{ fontFamily: tokens.sans, fontSize: 13, fontWeight: 500, color: tokens.ink }}>
                  连接 AI 助手
                </Text>
              </View>
            </If>
          </View>
        )}
      </If>
      <If when={bar()}>
        {(model) => (
          <Scroll style={{ maxHeight: Math.max(144, windowSize().height * 0.32) }}>
            <RunBar model={model()} readOnly={readOnly()} onContinue={resumeRun} onRetry={flow.retry} onJudge={showJudgments} onClose={closeBar} />
          </Scroll>
        )}
      </If>
      <If when={current()?.production.kind === "unavailable" ? current() : null}>
        {(mind) => <StateSentence>{stateSentence(mind())}</StateSentence>}
      </If>
      <If when={selectedPage()}>
        {(page) => (
          <View style={{ flex: 1, minHeight: 0, gap: 8 }}>
            <If when={!page().run && current()?.production.kind === "readable" ? current() : null}>
              {(mind) => <StateSentence>{stateSentence(mind())}</StateSentence>}
            </If>
            <Families
              mindId={page().id} name={finished()?.name ?? ""}
              latestRunId={page().run?.state === "completed" ? (page().run?.runId ?? null) : null}
              runs={page().runs} revision={page().revision} family={family}
              accessMode={viewer.accessMode()}
              reviewClient={viewer.trackedUseClient}
              embedder={embedder}
              onOpenSemanticSettings={() => harnessDialogOpen.set(true)}
              onWriteRefused={(error) => {
                // Normal writes go through `viewer.trackedUseClient`, whose `runWithTracking` has
                // already re-read `client.accessMode()` (preserving `shared_sqlite`) before throwing
                // back to `Families`. Only mark read-only if a caller bypassed it.
                if (isReadOnlySecondary(error) && viewer.accessMode() === "read_write") {
                  viewer.markReadOnly(viewer.secondaryWriteRefused());
                }
                return viewer.secondaryWriteRefused();
              }}
            />
          </View>
        )}
      </If>
      <ImportSheet
        open={flow.importing()} mindName={finished()?.name ?? ""} identify={flow.identify}
        previousBatch={flow.previousBatch()}
        pickSource={flow.pickSource} destination={flow.destination()} running={flow.blocked()}
        discovering={flow.discovering()} choiceKey={flow.selectedKey()} onChoose={flow.choose}
        onClose={closeSheet} onConfirm={confirmImport}
        onOpenHarnessDialog={() => harnessDialogOpen.set(true)}
      />
      <HarnessDialog
        view={harness()}
        open={harnessDialogOpen()}
        onOpenChange={(open) => harnessDialogOpen.set(open)}
        onChoose={flow.choose}
        onRefresh={() => void flow.refreshHarnessDiscovery()}
        embedder={embedder}
      />
      <ConnectDialog
        open={connectOpen()}
        mindId={finished()?.id ?? ""}
        mindName={finished()?.name ?? ""}
        authorityRoot={authorityRoot()}
        onOpenChange={(open) => connectOpen.set(open)}
      />
      <Dialog
        open={flow.notice() !== null} onCancel={closeSheet} animation="none" accessibilityLabel="分析去向"
        backdropStyle={{ backgroundColor: tokens.inkOverlay }}
        style={{ width: "100%", maxWidth: 520, borderRadius: 12, backgroundColor: tokens.paper }}
      >
        <Scroll style={{ maxHeight: Math.max(240, windowSize().height - 48) }} contentStyle={{ gap: 16, padding: 20 }}>
          <Text testID="analysis-notice" accessibilityLiveRegion="polite"
            style={{ fontFamily: tokens.sans, color: tokens.ink, fontSize: 14, lineHeight: 22 }}>
            {flow.notice()?.sentence ?? ""}
          </Text>
          <View style={{ flexDirection: "row", flexWrap: "wrap", justifyContent: "flex-end", gap: 8 }}>
            <View role="button" testID="notice-close" onPress={() => closeSheet()} focusVisibleStyle={focusRing}
              style={{ paddingHorizontal: 12, minHeight: 34, justifyContent: "center" }}>
              <Text style={{ fontFamily: tokens.sans, color: tokens.ink }}>关闭</Text>
            </View>
            <If when={flow.notice()?.approval}>
              {(approval) => (
                <View role="button" testID={approval().plan.kind === "resume" ? "resume-confirm" : "renew-confirm"}
                  disabled={readOnly()}
                  accessibilityState={{ disabled: readOnly() }}
                  onPress={approveNotice} focusVisibleStyle={focusRing}
                  style={{
                    backgroundColor: readOnly() ? tokens.paper : tokens.accent,
                    borderWidth: readOnly() ? 1 : 0,
                    borderColor: tokens.control,
                    borderRadius: 8,
                    minHeight: 34,
                    justifyContent: "center",
                    paddingHorizontal: 16,
                    opacity: readOnly() ? 0.5 : 1,
                  }}>
                  <Text style={{ fontFamily: tokens.sans, color: readOnly() ? tokens.ink : "#ffffff", fontWeight: 600 }}>
                    {approval().plan.kind === "resume" ? "同意并继续分析" : "同意并开始分析"}
                  </Text>
                </View>
              )}
            </If>
          </View>
        </Scroll>
      </Dialog>
    </Window>
  );
}
