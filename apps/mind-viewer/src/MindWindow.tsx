import { computed, Scroll, signal, Text, View, windowSize } from "nsh";
import { Dialog } from "nsh/base";
import type { InputRef, ViewRef } from "nsh";
import type { ProfileView } from "mindcore";
import {
  CREATE_FAILED, LOAD_FAILED, SAVE_FAILED, UNFINISHED_SENTENCE,
  definitionProblem, emptyDraft, hasNoName, readMinds, saveDefinition, startMind, stateSentence,
} from "./state/minds";
import type { DefinitionDraft, MindEntry, UseClient } from "./state/minds";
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
  const drafts = new Map<string, DefinitionDraft>();
  let nameInput: InputRef | null = null;
  let importButton: ViewRef | null = null;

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
    if (view().phase !== "ready") return;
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
    if (showDefinition) focusImport();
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
      minds = await useClient(readMinds);
    } catch {
      readFailed(savedId);
      return;
    }
    showMinds(minds, savedId);
  }

  async function submit() {
    const state = view();
    if (state.phase !== "ready") return;
    const target = finishing();
    if (!state.creating && !target) return;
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
      minds = await useClient(async (client) => {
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
    } catch {
      // Once committed, only the read may be retried, never creation.
      if (savedId) readFailed(savedId);
      else view.update((current) => ({ ...current, phase: "ready", failure: target ? SAVE_FAILED : CREATE_FAILED }));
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

  return { view, current, finishing, finished, load, selectMind, newMind, cancelForm, editDraft, submit,
    toggleDefinition, nameRef, importRef, focusImport };
}

export function MindWindow(props: { useClient: UseClient; host: WindowHost }) {
  const viewer = createViewer(props.useClient, (mind) => {
    family.set("memory");
    flow.select(mind);
  });
  const { view, current, finishing, finished } = viewer;
  attachReader(props.useClient);
  const family = signal<FamilyKind>("memory");
  const harnessDialogOpen = signal(false);
  const flow = windowFlow(props.useClient, props.host, (info) => {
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

  const selectedPage = computed(() => flow.page()?.id === selection() ? flow.page() : null);
  const bar = computed(() => selectedPage()?.bar ?? null);
  void viewer.load();
  void flow.startHarnessDiscovery();
  return (
    <Window rail={
      <Rail
        minds={view().minds}
        active={flow.active()}
        currentId={view().creating ? null : view().selectedId}
        busy={view().phase === "loading" || view().phase === "saving"}
        loadFailed={view().phase === "failed"}
        harness={harness()}
        harnessDialogOpen={harnessDialogOpen()}
        onNew={viewer.newMind}
        onSelect={viewer.selectMind}
        onHarnessDialogOpenChange={(open) => harnessDialogOpen.set(open)}
      />
    }>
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
          <Definition
            entry={mind()} open={view().definitionOpen} onToggle={viewer.toggleDefinition}
            importRef={viewer.importRef} onImport={flow.openImport}
            available={mind().production.kind !== "unavailable"}
            secondary={flow.blocked() || !!bar()}
          />
        )}
      </If>
      <If when={bar()}>
        {(model) => (
          <Scroll style={{ maxHeight: Math.max(144, windowSize().height * 0.32) }}>
            <RunBar model={model()} onContinue={flow.resume} onRetry={flow.retry} onJudge={showJudgments} onClose={closeBar} />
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
            />
          </View>
        )}
      </If>
      <ImportSheet
        open={flow.importing()} mindName={finished()?.name ?? ""} identify={flow.identify}
        previousBatch={flow.previousBatch()}
        pickSource={flow.pickSource} destination={flow.destination()} running={flow.blocked()}
        discovering={flow.discovering()} choiceKey={flow.selectedKey()} onChoose={flow.choose}
        onClose={closeSheet} onConfirm={flow.confirm}
        onOpenHarnessDialog={() => harnessDialogOpen.set(true)}
      />
      <HarnessDialog
        view={harness()}
        open={harnessDialogOpen()}
        onOpenChange={(open) => harnessDialogOpen.set(open)}
        onChoose={flow.choose}
        onRefresh={() => void flow.refreshHarnessDiscovery()}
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
                  onPress={flow.approve} focusVisibleStyle={focusRing}
                  style={{ backgroundColor: tokens.accent, borderRadius: 8, minHeight: 34, justifyContent: "center", paddingHorizontal: 16 }}>
                  <Text style={{ fontFamily: tokens.sans, color: "#ffffff", fontWeight: 600 }}>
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
