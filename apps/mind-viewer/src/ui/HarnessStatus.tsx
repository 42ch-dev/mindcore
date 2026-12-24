// Always-visible active harness + trust tier + model, with switchers when more than one
// target exists and a read-only 重新检测 check. Onboarding uses the panel; the rail keeps
// it as a restrained footer on wide windows and a compact trigger/dialog on narrow ones.
import { Scroll, Text, View, signal, windowSize } from "nsh";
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

/** The active harness + trust tier + model, optional switchers and the refresh control. */
export function HarnessPanel(props: {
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

/** The rail's persistent harness entry: a footer on wide windows, a compact trigger on narrow ones. */
export function RailHarness(props: {
  view: HarnessView;
  onChoose: (key: string) => void;
  onRefresh: () => void;
}) {
  const narrow = useNarrowWindow();
  const stacked = useStackedLayout();
  const open = signal(false);
  const close = () => open.set(false);
  const triggerText = () => props.view.status === "ready"
    ? `${props.view.activeHarness ?? ""} · ${props.view.activeModel ?? ""}`
    : props.view.status === "discovering" ? "正在检测…" : "分析工具不可用";
  if (narrow()) {
    return (
      <View style={{ flexShrink: 0, minWidth: 0 }}>
        <View
          testID="rail-harness-trigger"
          role="button"
          accessibilityLabel={`分析工具与模型：${triggerText()}`}
          onPress={() => open.set(true)}
          hoverStyle={hoverWash}
          focusVisibleStyle={focusRing}
          // 123px fits beside the brand and new-Mind button at 360px without ellipsizing the model.
          style={{ ...smallButton, flexShrink: 0, maxWidth: 123, minWidth: 0, alignSelf: "center" }}
        >
          <Text testID="rail-harness-trigger-text" style={[smallButtonLabel, {
            textAlign: "center",
          }]}>
            {triggerText()}
          </Text>
        </View>
        <If when={open()}>
        <Dialog
          testID="harness-dialog"
          open={true}
          animation="none"
          onCancel={close}
          accessibilityLabel="分析工具与模型"
          backdropStyle={{ backgroundColor: "#1f1d1947" }}
          style={{ width: "100%", maxWidth: 520, borderRadius: 12, backgroundColor: tokens.paper }}
        >
          <Scroll
            style={{ maxHeight: Math.max(240, windowSize().height - 48) }}
            contentStyle={{ gap: 16, padding: 20 }}
          >
            <Text style={{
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
                onPress={close}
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
  return (
    <View style={{ borderTopWidth: 1, borderTopColor: tokens.separator, paddingTop: 12, marginTop: 12 }}>
      <HarnessPanel
        view={props.view}
        base="rail"
        stacked={true}
        onChoose={props.onChoose}
        onRefresh={props.onRefresh}
      />
    </View>
  );
}
