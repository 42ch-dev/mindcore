// One quiet rail status trigger opens the one 分析工具与模型 settings dialog, which holds
// the optional switchers and 重新检测. Creation and Consent never mount a duplicate panel.
import { Scroll, Text, View, windowSize } from "nsh";
import { Dialog } from "nsh/base";
import type { HarnessView } from "../state/harness";
import { ChoicePicker } from "./ChoicePicker";
import { focusRing, hoverWash, tokens, useNarrowWindow, useStackedLayout } from "./Window";

const labelStyle = {
  fontFamily: tokens.sans,
  fontSize: 12.5,
  fontWeight: 600,
  lineHeight: 18.75,
  color: tokens.inkLabel,
} as const;

const detailStyle = {
  fontFamily: tokens.sans,
  fontSize: 12.5,
  fontWeight: 400,
  lineHeight: 18.75,
  color: tokens.inkSecondary,
} as const;

const activeStyle = {
  fontFamily: tokens.sans,
  fontSize: 13.5,
  fontWeight: 600,
  lineHeight: 18.9,
  color: tokens.ink,
  numberOfLines: 1,
  textOverflow: "ellipsis",
} as const;

const modelStyle = {
  fontFamily: tokens.sans,
  fontSize: 12.5,
  fontWeight: 400,
  lineHeight: 18.75,
  color: tokens.inkSecondary,
  numberOfLines: 1,
  textOverflow: "ellipsis",
} as const;

const smallButton = {
  minHeight: 30,
  paddingHorizontal: 12,
  borderRadius: 8,
  borderWidth: 1,
  borderColor: tokens.control,
  backgroundColor: tokens.paper,
  alignItems: "center",
  justifyContent: "center",
  alignSelf: "flex-start",
} as const;

const smallButtonLabel = {
  fontFamily: tokens.sans,
  fontSize: 12.5,
  fontWeight: 400,
  lineHeight: 18.75,
  color: tokens.ink,
} as const;

/** The settings dialog body: active summary, optional switchers and the refresh control. */
function HarnessPanel(props: {
  view: HarnessView;
  base: string;
  stacked: boolean;
  onChoose: (key: string) => void;
  onRefresh: () => void;
}) {
  const harnessItems = () => props.view.selector.harnesses.map((harness) => ({
    value: harness.entry,
    title: harness.label,
  }));
  const modelItems = () => props.view.selector.models.map((model) => ({
    value: model.key,
    title: model.label,
  }));
  return (
    <View testID={`${props.base}-harness`} style={{ gap: 8, minWidth: 0 }}>
      <If when={props.view.status === "discovering"}>
        <Text testID={`${props.base}-harness-discovering`} accessibilityLiveRegion="polite" style={detailStyle}>
          {props.view.sentence}
        </Text>
      </If>
      <If when={props.view.status === "unavailable"}>
        <Text testID={`${props.base}-harness-unavailable`} accessibilityLiveRegion="polite" style={detailStyle}>
          {props.view.sentence}
        </Text>
      </If>
      <If when={props.view.status === "ready"}>
        <View style={{ gap: 2, minWidth: 0 }}>
          <Text style={labelStyle}>当前分析去向</Text>
          <Text testID={`${props.base}-harness-active`} style={activeStyle}>
            {props.view.activeHarness ?? ""}
          </Text>
          <Text testID={`${props.base}-model-active`} style={modelStyle}>
            {props.view.activeModel ?? ""}
          </Text>
        </View>
        <If when={props.view.selector.harnesses.length > 1 || props.view.selector.models.length > 1}>
          <View
            style={{
              flexDirection: props.stacked ? "column" : "row",
              alignItems: props.stacked ? "stretch" : "flex-start",
              gap: 8,
            }}
          >
            <If when={props.view.selector.harnesses.length > 1}>
              <ChoicePicker
                testID={`${props.base}-harness-select`}
                label="分析工具"
                stacked={props.stacked}
                value={props.view.selector.selectedHarness}
                items={harnessItems()}
                onChange={(entry) => {
                  const next = props.view.selector.harnesses.find((harness) => harness.entry === entry);
                  if (next) props.onChoose(next.defaultKey);
                }}
              />
            </If>
            <If when={props.view.selector.models.length > 1}>
              <ChoicePicker
                testID={`${props.base}-model-select`}
                label="模型"
                stacked={props.stacked}
                value={props.view.selector.selectedModel}
                items={modelItems()}
                onChange={props.onChoose}
              />
            </If>
          </View>
        </If>
      </If>
      <View
        testID={`${props.base}-harness-refresh`}
        role="button"
        accessibilityLabel="重新检测本机分析工具"
        onPress={props.onRefresh}
        hoverStyle={hoverWash}
        focusVisibleStyle={focusRing}
        style={smallButton}
      >
        <Text style={smallButtonLabel}>重新检测</Text>
      </View>
    </View>
  );
}

/** The rail's single compact status row (wide footer or narrow bar) and its settings dialog. */
export function RailHarness(props: {
  view: HarnessView;
  open: boolean;
  onOpenChange: (open: boolean) => void;
  onChoose: (key: string) => void;
  onRefresh: () => void;
}) {
  const narrow = useNarrowWindow();
  const stacked = useStackedLayout();
  const triggerText = () => props.view.status === "ready"
    ? `${props.view.activeHarness ?? ""} · ${props.view.activeModel ?? ""}`
    : props.view.sentence;
  return (
    <View style={narrow()
      ? { flexShrink: 1, minWidth: 0 }
      : { borderTopWidth: 1, borderTopColor: tokens.separator, paddingTop: 10, marginTop: 8 }}>
      <View
        testID="rail-harness-trigger"
        role="button"
        accessibilityLabel={`分析工具与模型：${triggerText()}`}
        accessibilityState={{ expanded: props.open }}
        onPress={() => props.onOpenChange(true)}
        hoverStyle={hoverWash}
        focusVisibleStyle={focusRing}
        style={{
          flexDirection: "row",
          alignItems: "center",
          gap: 6,
          minHeight: 34,
          paddingHorizontal: 10,
          paddingVertical: 5,
          borderRadius: 8,
          flexShrink: narrow() ? 1 : 0,
          minWidth: 0,
        }}
      >
        <View style={{ flex: 1, minWidth: 0, gap: 1 }}>
          <Text
            testID="rail-harness-trigger-text"
            style={{
              fontFamily: tokens.sans,
              fontSize: 12.5,
              fontWeight: 600,
              lineHeight: 18.75,
              color: tokens.ink,
            }}
          >
            {props.view.status === "ready" ? props.view.activeHarness ?? "" : props.view.sentence}
          </Text>
          <If when={props.view.status === "ready"}>
            <Text
              testID="rail-harness-trigger-model"
              style={{
                fontFamily: tokens.sans,
                fontSize: 12.5,
                fontWeight: 400,
                lineHeight: 18.75,
                color: tokens.inkSecondary,
              }}
            >
              {props.view.activeModel ?? ""}
            </Text>
          </If>
        </View>
        <Text style={{
          fontFamily: tokens.sans, fontSize: 14, lineHeight: 18, color: tokens.inkLabel, flexShrink: 0,
        }}>
          ›
        </Text>
      </View>
      <If when={props.open}>
        <Dialog
          testID="harness-dialog"
          open={true}
          animation="none"
          onCancel={() => props.onOpenChange(false)}
          accessibilityLabel="分析工具与模型"
          backdropStyle={{ backgroundColor: "#1f1d1947" }}
          style={{ width: "100%", maxWidth: 520, borderRadius: 12, backgroundColor: tokens.paper }}
        >
          <Scroll
            style={{ maxHeight: Math.max(240, windowSize().height - 48) }}
            contentStyle={{ gap: 16, padding: 20 }}
          >
            <Text testID="harness-dialog-title" style={{
              fontFamily: tokens.sans, fontSize: 17, fontWeight: 600, lineHeight: 22.1, color: tokens.ink,
            }}>
              分析工具与模型
            </Text>
            <HarnessPanel
              view={props.view}
              base="rail"
              stacked={stacked()}
              onChoose={props.onChoose}
              onRefresh={props.onRefresh}
            />
            <View style={{ flexDirection: "row", justifyContent: "flex-end" }}>
              <View
                testID="harness-dialog-close"
                role="button"
                onPress={() => props.onOpenChange(false)}
                hoverStyle={{ backgroundColor: tokens.panel }}
                focusVisibleStyle={focusRing}
                style={{
                  minHeight: 34, paddingHorizontal: 16, borderRadius: 8, borderWidth: 1,
                  borderColor: tokens.control, backgroundColor: tokens.paper,
                  alignItems: "center", justifyContent: "center",
                }}
              >
                <Text style={{
                  fontFamily: tokens.sans, fontSize: 13.5, fontWeight: 500, color: tokens.ink,
                }}>
                  关闭
                </Text>
              </View>
            </View>
          </Scroll>
        </Dialog>
      </If>
    </View>
  );
}
