// One item of a family: its sentence, date/path metadata and inline expansion. Knowledge rows
// lazily load kernel history; memory rows expose edit/revoke; cognition stays read-only.
import { cleanup, reduceMotion, signal, Text, View } from "nsh";
import type { ViewRef } from "nsh";
import type { MindcoreClient } from "mindcore";
import type { AccessMode } from "../state/minds";
import type { FamilyKind, Passage, PriorKnowledgeVersion, ReadingItem } from "../state/reading";
import { evidenceCount, loadPassages, READING_FAILED } from "../state/reading";
import { loadKnowledgeHistory } from "../state/workbench";
import { PassageCard } from "./Passage";
import { focusRing, hoverWash, tokens } from "./Window";

const mono = 'ui-monospace, "SF Mono", Menlo, Consolas, monospace';

const statusStyle = {
  fontFamily: tokens.sans,
  fontSize: 12.5,
  lineHeight: 18.75,
  color: tokens.inkLabel,
} as const;

const tagStyle = {
  ...statusStyle,
  fontSize: 11.5,
  lineHeight: 18.4,
  color: tokens.accent,
  backgroundColor: tokens.accentBed,
  paddingHorizontal: 6,
  borderRadius: 9999,
} as const;

const actionButtonStyle = (enabled: boolean) => ({
  minHeight: 30,
  paddingHorizontal: 12,
  borderRadius: 8,
  borderWidth: 1,
  borderColor: tokens.control,
  backgroundColor: tokens.paper,
  alignItems: "center",
  justifyContent: "center",
  opacity: enabled ? 1 : 0.5,
} as const);

function PassageList(props: {
  testID: string;
  mindId: string;
  client?: MindcoreClient | null;
  evidence: ReadingItem["evidence"];
}) {
  const passages = signal<Passage[]>([]);
  const failed = signal(false);
  // An expansion belongs to one keyed row, including while a same-run refresh is in flight.
  let active = true;
  cleanup(() => { active = false; });
  void loadPassages(props.mindId, props.evidence, { client: props.client }).then(
    (read) => { if (active) passages.set(read); },
    () => { if (active) failed.set(true); },
  );
  return (
    <View testID={props.testID} style={{ gap: 8 }}>
      <Each of={passages()} key={(_passage, index) => index}>
        {(passage) => <PassageCard passage={passage()} />}
      </Each>
      <If when={failed()}>
        <Text style={statusStyle}>{READING_FAILED}</Text>
      </If>
    </View>
  );
}

export function Item(props: {
  index: number;
  kind: FamilyKind;
  item: ReadingItem;
  mindId: string;
  client?: MindcoreClient | null;
  accessMode?: AccessMode;
  historyEpoch?: number;
  onEdit?: (item: ReadingItem) => void;
  onSupersede?: (item: ReadingItem) => void;
  onRevoke?: (item: ReadingItem) => void;
}) {
  const open = signal(false);
  const priorOpen = signal(false);
  const priorVersionsOpen = signal(false);
  const versions = signal<PriorKnowledgeVersion[] | null>(null);
  const versionsFailed = signal(false);
  let fetchedKey: string | null = null;
  let alive = true;
  cleanup(() => { alive = false; });

  const ensureHistory = () => {
    if (props.kind !== "knowledge") return;
    const key = `${props.historyEpoch ?? 0}:${props.item.id}`;
    if (fetchedKey === key) return;
    fetchedKey = key;
    versions.set(null);
    versionsFailed.set(false);
    void loadKnowledgeHistory(props.mindId, props.item.id, { client: props.client }).then(
      (list) => { if (alive && fetchedKey === key) versions.set(list); },
      () => { if (alive && fetchedKey === key) { versions.set([]); versionsFailed.set(true); } },
    );
  };

  const hasKnowledgeActions = props.kind === "knowledge" && (!!props.onSupersede || !!props.onRevoke);
  const hasMemoryActions = props.kind === "memory" && (!!props.onEdit || !!props.onRevoke);
  const hasActions = hasKnowledgeActions || hasMemoryActions;
  const priorVersions = () => props.kind === "knowledge" ? (versions() ?? []) : [];
  const priors = () =>
    props.kind === "cognition"
      ? (props.item.priorChain ?? (props.item.prior ? [props.item.prior] : []))
      : [];
  const expandable = () =>
    props.kind === "knowledge" ||
    hasMemoryActions ||
    props.item.evidence.length > 0 ||
    priors().length > 0;
  const count = evidenceCount(props.kind, props.item);
  const judgment = props.kind === "cognition";
  const writable = () => {
    const mode = props.accessMode ?? "read_write";
    return props.kind === "memory" ? mode !== "read_only" : mode === "read_write";
  };
  const readOnlyHint = () => {
    const mode = props.accessMode ?? "read_write";
    if (props.kind === "memory") {
      return mode === "read_only" ? "只读模式下记忆修改与撤回暂不可用。" : null;
    }
    if (mode === "shared_sqlite") return "共享 SQLite 模式下知识替代与撤回暂为只读。";
    if (mode === "read_only") return "只读模式下知识替代与撤回暂不可用。";
    return null;
  };
  let row: ViewRef;
  let history: ViewRef;
  let versionHistory: ViewRef;
  return (
    <View
      style={{
        borderRadius: 8,
        borderLeftWidth: judgment ? 2 : 0,
        borderLeftColor: tokens.accent,
        backgroundColor: open() ? tokens.panel : "transparent",
      }}
    >
      <View
        testID={`item-${props.index}`}
        ref={(node) => { row = node; }}
        focusable={expandable()}
        role={expandable() ? "button" : undefined}
        onPress={expandable() ? () => {
          row.focus();
          const next = !open();
          open.set(next);
          priorOpen.set(false);
          priorVersionsOpen.set(false);
          if (next) ensureHistory();
        } : undefined}
        accessibilityState={expandable() ? { expanded: open() } : undefined}
        hoverStyle={expandable() ? hoverWash : undefined}
        focusVisibleStyle={expandable() ? focusRing : undefined}
        style={{
          flexDirection: "row",
          alignItems: "flex-start",
          gap: 8,
          paddingHorizontal: 12,
          paddingVertical: 9,
        }}
      >
        <View style={{ flex: 1, minWidth: 0, gap: 3 }}>
          <Text
            testID={`item-text-${props.index}`}
            style={{
              fontFamily: tokens.sans,
              fontSize: judgment ? 16 : 15.5,
              lineHeight: judgment ? 27.2 : 26.35,
              color: tokens.ink,
            }}
          >
            {props.item.text}
          </Text>
          <View
            style={{
              flexDirection: "row",
              alignItems: "center",
              flexWrap: "wrap",
              columnGap: 8,
              rowGap: 2,
            }}
          >
            <If when={props.item.tag}>
              {(tag) => <Text style={tagStyle}>{tag() === "revised" ? "更新" : "新增"}</Text>}
            </If>
            <If when={props.item.date}>
              {(date) => <Text style={statusStyle}>{date()}</Text>}
            </If>
            <If when={props.item.path}>
              {(path) => <Text style={{ ...statusStyle, fontFamily: mono }}>{path()}</Text>}
            </If>
            <If when={count}>
              {(label) => <Text style={statusStyle}>{label()}</Text>}
            </If>
          </View>
        </View>
        <If when={expandable()}>
          <Text
            testID={`chevron-${props.index}`}
            style={{
              fontFamily: tokens.sans,
              fontSize: 16,
              lineHeight: 26,
              color: tokens.inkLabel,
              rotate: open() ? "90deg" : "0deg",
              transitionProperty: "rotate",
              transitionDuration: reduceMotion() ? 0 : 120,
              transitionTimingFunction: "ease",
            }}
          >
            ›
          </Text>
        </If>
      </View>
      <If when={open()}>
        <View
          testID={`passages-${props.index}`}
          style={{ paddingHorizontal: 12, paddingBottom: 12, gap: 8 }}
        >
          <If when={props.item.evidence.length > 0}>
            <PassageList
              testID={`item-passages-${props.index}`}
              mindId={props.mindId}
              client={props.client}
              evidence={props.item.evidence}
            />
          </If>
          <If when={props.kind === "knowledge" && priorVersions().length > 0}>
            <View
              testID={`prior-versions-toggle-${props.index}`}
              role="button"
              ref={(node) => { versionHistory = node; }}
              onPress={() => {
                versionHistory.focus();
                priorVersionsOpen.set(!priorVersionsOpen());
              }}
              accessibilityState={{ expanded: priorVersionsOpen() }}
              hoverStyle={hoverWash}
              focusVisibleStyle={focusRing}
              style={{ alignSelf: "flex-start", paddingHorizontal: 6, paddingVertical: 4, borderRadius: 6 }}
            >
              <Text style={{ fontFamily: tokens.sans, fontSize: 12.5, lineHeight: 18.75, color: tokens.accent }}>
                {priorVersions().length > 1
                  ? `此前的版本（${priorVersions().length}）`
                  : (priorVersions()[0].date
                    ? `此前的版本 · ${priorVersions()[0].date}`
                    : "此前的版本")}
              </Text>
            </View>
          </If>
          <If when={priorVersionsOpen() && priorVersions().length > 0}>
            <View testID={`prior-versions-body-${props.index}`} style={{ gap: 8 }}>
              <Each of={priorVersions()} key={(pv, idx) => pv.entryId ?? idx}>
                {(pv, idx) => (
                  <View
                    style={{
                      backgroundColor: tokens.paper,
                      borderWidth: 1,
                      borderColor: tokens.separator,
                      borderRadius: 8,
                      padding: 10,
                      gap: 6,
                    }}
                  >
                    <Text style={{ fontFamily: tokens.sans, fontSize: 14.5, lineHeight: 23.2, color: tokens.ink }}>
                      {pv().text}
                    </Text>
                    <If when={pv().date || pv().path}>
                      <View
                        style={{
                          flexDirection: "row",
                          flexWrap: "wrap",
                          alignItems: "center",
                          columnGap: 8,
                          rowGap: 2,
                        }}
                      >
                        <If when={pv().date}>
                          {(date) => <Text style={statusStyle}>{date()}</Text>}
                        </If>
                        <If when={pv().path}>
                          {(path) => <Text style={{ ...statusStyle, fontFamily: mono }}>{path()}</Text>}
                        </If>
                      </View>
                    </If>
                    <If when={pv().evidence.length > 0}>
                      <PassageList
                        testID={`prior-version-passages-${props.index}-${idx()}`}
                        mindId={props.mindId}
                        client={props.client}
                        evidence={pv().evidence}
                      />
                    </If>
                  </View>
                )}
              </Each>
            </View>
          </If>
          <If when={priors().length > 0}>
            <View
              testID={`prior-${props.index}`}
              role="button"
              ref={(node) => { history = node; }}
              onPress={() => {
                history.focus();
                priorOpen.set(!priorOpen());
              }}
              accessibilityState={{ expanded: priorOpen() }}
              hoverStyle={hoverWash}
              focusVisibleStyle={focusRing}
              style={{ alignSelf: "flex-start", paddingHorizontal: 6, paddingVertical: 4, borderRadius: 6 }}
            >
              <Text style={{ fontFamily: tokens.sans, fontSize: 12.5, lineHeight: 18.75, color: tokens.accent }}>
                {`此前的判断 · ${priors()[0].date}`}
              </Text>
            </View>
          </If>
          <If when={priorOpen() && priors().length > 0}>
            <View testID={`prior-body-${props.index}`} style={{ gap: 8 }}>
              <Each of={priors()} key={(_prior, idx) => idx}>
                {(prior, idx) => (
                  <View
                    style={{
                      backgroundColor: tokens.paper,
                      borderWidth: 1,
                      borderColor: tokens.separator,
                      borderRadius: 8,
                      padding: 10,
                      gap: 6,
                    }}
                  >
                    <Text style={{ fontFamily: tokens.sans, fontSize: 16, lineHeight: 27.2, color: tokens.ink }}>
                      {prior().statement}
                    </Text>
                    <Text style={statusStyle}>{prior().date}</Text>
                    <PassageList
                      testID={idx() === 0 ? `prior-passages-${props.index}` : `prior-passages-${props.index}-${idx()}`}
                      mindId={props.mindId}
                      client={props.client}
                      evidence={prior().evidence}
                    />
                  </View>
                )}
              </Each>
            </View>
          </If>
          <If when={hasActions}>
            <View
              testID={`item-actions-${props.index}`}
              style={{ flexDirection: "row", flexWrap: "wrap", alignItems: "center", gap: 8, paddingTop: 4 }}
            >
              <If when={props.kind === "memory" && props.onEdit}>
                <View
                  testID={`item-edit-${props.index}`}
                  role="button"
                  disabled={!writable()}
                  accessibilityLabel="修改"
                  accessibilityState={{ disabled: !writable() }}
                  onPress={writable() ? () => props.onEdit?.(props.item) : undefined}
                  hoverStyle={writable() ? { backgroundColor: tokens.accentBed } : undefined}
                  focusVisibleStyle={focusRing}
                  style={actionButtonStyle(writable())}
                >
                  <Text
                    style={{
                      fontFamily: tokens.sans,
                      fontSize: 12.5,
                      fontWeight: 500,
                      color: writable() ? tokens.accent : tokens.inkSecondary,
                    }}
                  >
                    修改
                  </Text>
                </View>
              </If>
              <If when={hasKnowledgeActions && props.onSupersede}>
                <View
                  testID={`item-supersede-${props.index}`}
                  role="button"
                  disabled={!writable()}
                  accessibilityLabel="以新内容替代"
                  accessibilityState={{ disabled: !writable() }}
                  onPress={writable() ? () => props.onSupersede?.(props.item) : undefined}
                  hoverStyle={writable() ? { backgroundColor: tokens.accentBed } : undefined}
                  focusVisibleStyle={focusRing}
                  style={actionButtonStyle(writable())}
                >
                  <Text
                    style={{
                      fontFamily: tokens.sans,
                      fontSize: 12.5,
                      fontWeight: 500,
                      color: writable() ? tokens.accent : tokens.inkSecondary,
                    }}
                  >
                    以新内容替代
                  </Text>
                </View>
              </If>
              <If when={props.onRevoke}>
                <View
                  testID={`item-revoke-${props.index}`}
                  role="button"
                  disabled={!writable()}
                  accessibilityLabel="撤回此条"
                  accessibilityState={{ disabled: !writable() }}
                  onPress={writable() ? () => props.onRevoke?.(props.item) : undefined}
                  hoverStyle={writable() ? hoverWash : undefined}
                  focusVisibleStyle={focusRing}
                  style={actionButtonStyle(writable())}
                >
                  <Text
                    style={{
                      fontFamily: tokens.sans,
                      fontSize: 12.5,
                      fontWeight: 500,
                      color: tokens.inkSecondary,
                    }}
                  >
                    撤回此条
                  </Text>
                </View>
              </If>
              <If when={readOnlyHint()}>
                {(hint) => <Text testID={`item-actions-hint-${props.index}`} style={statusStyle}>{hint()}</Text>}
              </If>
            </View>
          </If>
        </View>
      </If>
    </View>
  );
}
