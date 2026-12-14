// One item of a family: its sentence, the date, path and passage count under it, the chevron
// that opens its passages in place, and — for a judgment — the earlier judgment it revises.
import { cleanup, reduceMotion, signal, Text, View } from "nsh";
import type { ViewRef } from "nsh";
import type { MindcoreClient } from "mindcore";
import type { FamilyKind, Passage, ReadingItem } from "../state/reading";
import { evidenceCount, loadPassages, READING_FAILED } from "../state/reading";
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
}) {
  const open = signal(false);
  const priorOpen = signal(false);
  const expandable = props.item.evidence.length > 0;
  const count = evidenceCount(props.kind, props.item);
  const judgment = props.kind === "cognition";
  let row: ViewRef;
  let history: ViewRef;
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
        focusable={expandable}
        role={expandable ? "button" : undefined}
        onPress={expandable ? () => {
          row.focus();
          open.set(!open());
          priorOpen.set(false);
        } : undefined}
        accessibilityState={expandable ? { expanded: open() } : undefined}
        hoverStyle={expandable ? hoverWash : undefined}
        focusVisibleStyle={expandable ? focusRing : undefined}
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
              {(path) => (
                <Text style={{ ...statusStyle, fontFamily: mono }}>{path()}</Text>
              )}
            </If>
            <If when={count}>
              {(label) => <Text style={statusStyle}>{label()}</Text>}
            </If>
          </View>
        </View>
        <If when={expandable}>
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
          <PassageList
            testID={`item-passages-${props.index}`}
            mindId={props.mindId}
            client={props.client}
            evidence={props.item.evidence}
          />
          <If when={props.item.prior}>
            {(prior) => (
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
                style={{
                  alignSelf: "flex-start",
                  paddingHorizontal: 6,
                  paddingVertical: 4,
                  borderRadius: 6,
                }}
              >
                <Text
                  style={{
                    fontFamily: tokens.sans,
                    fontSize: 12.5,
                    lineHeight: 18.75,
                    color: tokens.accent,
                  }}
                >
                  {`此前的判断 · ${prior().date}`}
                </Text>
              </View>
            )}
          </If>
          <If when={priorOpen() ? props.item.prior : null}>
            {(prior) => (
              <View testID={`prior-body-${props.index}`} style={{ gap: 8 }}>
                <Text style={{ fontFamily: tokens.sans, fontSize: 16, lineHeight: 27.2, color: tokens.ink }}>
                  {prior().statement}
                </Text>
                <PassageList
                  testID={`prior-passages-${props.index}`}
                  mindId={props.mindId}
                  client={props.client}
                  evidence={prior().evidence}
                />
              </View>
            )}
          </If>
        </View>
      </If>
    </View>
  );
}
