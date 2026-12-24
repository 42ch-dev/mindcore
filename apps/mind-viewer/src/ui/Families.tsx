// The reading column of one Mind: 记忆 / 知识 / 认知 over one list, the scope of a later run, and
// a scroll of items whose passages open in place. Every load reads this Mind again; a result that
// arrives after another Mind or family was chosen is dropped.
import { computed, effect, linkedSignal, Scroll, signal, Text, untracked, View } from "nsh";
import type { Signal } from "nsh";
import { Tab, Tabs } from "nsh/base";
import type { MindcoreClient } from "mindcore";
import type { FamilyKind, FamilyView } from "../state/reading";
import {
  belongsToLatestRun,
  emptySentence,
  FAMILY_LABELS,
  loadFamily,
  READING_FAILED,
} from "../state/reading";
import { BLANK_SENTENCE } from "../state/minds";
import { Item } from "./Item";
import { ScopeRow } from "./ScopeRow";
import type { ReadingScope } from "./ScopeRow";
import { focusRing, hoverWash, tokens } from "./Window";

const KINDS: readonly FamilyKind[] = ["memory", "knowledge", "cognition"];

type LoadState =
  | { status: "loading" }
  | { status: "ready"; view: FamilyView }
  | { status: "failed" };

/**
 * The reading column of `mindId`, mounted by the window under its header.
 *
 * `latestRunId` is the completed latest run whose settled items 本次导入 shows; `runs` is how many
 * batches the Mind has, which shows the switch from the second batch on. `client` is the window's
 * own open client while an analysis holds the store; without one each load opens and closes its own.
 */
export function Families(props: {
  mindId: string;
  name: string;
  latestRunId: string | null;
  runs: number;
  client?: MindcoreClient | null;
  /** The same signal the window sets to cognition for 看判断. */
  family?: Signal<FamilyKind>;
  /** Change only after a new settlement or a terminal transition of this run. */
  revision?: number;
}) {
  const kind = props.family ?? signal<FamilyKind>("memory");
  const scope = linkedSignal<ReadingScope>(() => {
    props.mindId;
    props.latestRunId;
    return "current";
  });
  const viewEpoch = computed(() => ({ mindId: props.mindId, family: kind(), runId: props.latestRunId }));
  const settled = signal<{ epoch: object; state: LoadState } | null>(null);
  const loaded = computed<LoadState>(() => {
    const current = settled();
    return current !== null && current.epoch === viewEpoch() ? current.state : { status: "loading" };
  });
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

  const visible = computed(() => {
    const state = loaded();
    if (state.status !== "ready") return [];
    const { items } = state.view;
    return latestCompleted() && scope() === "current"
      ? items.filter(belongsToLatestRun)
      : items;
  });

  const emptyMessage = computed(() => {
    const state = loaded();
    if (state.status !== "ready" || visible().length) return null;
    const { kind: production, run } = state.view.production;
    if (production === "blank") return BLANK_SENTENCE;
    // Until the latest run is complete, only the run bar describes the outcome.
    if (production !== "readable" || run?.state !== "completed") return null;
    return emptySentence(kind(), props.name);
  });

  return (
    <View testID="families" style={{ flex: 1, minHeight: 0, gap: 12 }}>
      <View
        style={{
          flexDirection: "row",
          alignItems: "center",
          justifyContent: "space-between",
          flexWrap: "wrap",
          gap: 12,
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
                selected={kind() === family()}
                onPress={() => kind.set(family())}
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
                    fontWeight: kind() === family() ? 600 : 500,
                    color: kind() === family() ? tokens.ink : tokens.inkSecondary,
                  }}
                >
                  {FAMILY_LABELS[family()]}
                </Text>
              </Tab>
            )}
          </Each>
        </Tabs>
        <If when={latestCompleted()}>
          <ScopeRow scope={scope()} onScope={(next) => scope.set(next)} />
        </If>
      </View>
      <If when={loaded().status === "failed"}>
        <Text
          testID="reading-failed"
          style={{ fontFamily: tokens.sans, fontSize: 14, lineHeight: 21.7, color: tokens.ink }}
        >
          {READING_FAILED}
        </Text>
      </If>
      <If when={loaded().status === "ready"}>
        <Scroll
          testID="family-list"
          role="list"
          accessibilityLabel={FAMILY_LABELS[kind()]}
          style={{ flex: 1, minHeight: 0 }}
          contentStyle={{ gap: 6, paddingBottom: 8 }}
        >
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
          <Each of={visible()} key={(item) => item.id}>
            {(item, index) => (
              <Item
                index={index()}
                kind={kind()}
                item={item()}
                mindId={props.mindId}
                client={props.client}
              />
            )}
          </Each>
        </Scroll>
      </If>
    </View>
  );
}
