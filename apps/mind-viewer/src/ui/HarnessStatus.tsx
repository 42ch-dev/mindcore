// One quiet rail status trigger opens the one 分析工具与模型 settings dialog (owned by
// MindWindow). Creation, Consent and the Rail never mount a duplicate settings panel.
import { Text, View } from "nsh";
import type { HarnessView } from "../state/harness";
import { focusRing, hoverWash, tokens, useNarrowWindow } from "./Window";

/** The rail's single compact two-line status trigger (wide footer or narrow bar). */
export function RailHarness(props: {
  view: HarnessView;
  open: boolean;
  onOpenChange: (open: boolean) => void;
}) {
  const narrow = useNarrowWindow();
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
    </View>
  );
}
