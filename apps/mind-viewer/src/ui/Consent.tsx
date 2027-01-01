// The import sheet's tail: the optional batch note, the current target row, the honest
// destination sentence and the one action the state allows. 更改分析工具 opens the shared
// HarnessDialog; Consent itself never mounts a nested picker. It sends nothing itself.
import { Text, View } from "nsh";
import { Input } from "nsh/base";
import {
  ANALYZED_LABEL,
  NOTE_LABEL,
  NOTE_LIMIT,
  type ConsentPlan,
  type SelectorView,
} from "../state/consent";
import { HarnessIcon } from "./HarnessIcon";
import { focusRing, tokens, useStackedLayout } from "./Window";

const noteLabel = {
  fontFamily: tokens.sans,
  fontSize: 12.5,
  fontWeight: 600,
  lineHeight: 18.75,
  color: tokens.inkLabel,
} as const;

const noteStyle = {
  fontFamily: tokens.sans,
  fontSize: 13,
  lineHeight: 20.8,
  color: tokens.ink,
  backgroundColor: tokens.paper,
  borderWidth: 1,
  borderColor: tokens.control,
  borderRadius: 8,
  paddingHorizontal: 11,
  paddingVertical: 6,
  minHeight: 36,
  placeholderColor: tokens.inkLabel,
  caretColor: tokens.accent,
} as const;

const sentenceStyle = {
  fontFamily: tokens.sans,
  fontSize: 13,
  lineHeight: 20.8,
  color: tokens.inkSecondary,
} as const;

/** The row of actions a state offers: 关闭 always, and 同意并开始分析 only for a ready batch. */
export function Consent(props: {
  plan: ConsentPlan;
  selector: SelectorView;
  note: string;
  onNote: (value: string) => void;
  onOpenHarnessDialog: () => void;
  onClose: () => void;
  onConfirm: () => void;
}) {
  const stacked = useStackedLayout();
  const activeHarness = () =>
    props.selector.harnesses.find((h) => h.entry === props.selector.selectedHarness)?.label
      ?? props.selector.selectedHarness
      ?? "";
  const activeModel = () =>
    props.selector.models.find((m) => m.key === props.selector.selectedModel)?.label ?? "";
  return (
    <View style={{ gap: 12, marginTop: 4 }}>
      <If when={props.plan.kind === "ready" || props.plan.kind === "running" || props.plan.kind === "refreshing"}>
        <View style={{ gap: 6 }}>
          <Text style={noteLabel}>{NOTE_LABEL}</Text>
          <Input
            testID="batch-note"
            accessibilityLabel={NOTE_LABEL}
            value={props.note}
            onChange={(event) => props.onNote(event.value)}
            maxLength={NOTE_LIMIT}
            placeholder="可选：这批材料从哪里来"
            autoCapitalize="none"
            focusVisibleStyle={focusRing}
            style={noteStyle}
          />
        </View>
      </If>
      <If when={props.plan.kind === "analyzed"}>
        <Text
          style={{
            fontFamily: tokens.sans,
            fontSize: 13.5,
            fontWeight: 600,
            lineHeight: 18.9,
            color: tokens.ink,
          }}
        >
          {ANALYZED_LABEL}
        </Text>
      </If>
      <Text testID="consent-sentence" style={sentenceStyle}>
        {props.plan.sentence}
      </Text>
      <View
        testID="consent-target-row"
        style={{
          flexDirection: "row",
          flexWrap: "wrap",
          alignItems: "center",
          justifyContent: "space-between",
          gap: 10,
          paddingHorizontal: 12,
          paddingVertical: 10,
          backgroundColor: tokens.panel,
          borderWidth: 1,
          borderColor: tokens.separator,
          borderRadius: 8,
        }}
      >
        <View style={{ flexShrink: 1, minWidth: 0, gap: 2 }}>
          <Text style={noteLabel}>当前分析去向</Text>
          <View style={{ flexDirection: "row", alignItems: "center", gap: 6, minWidth: 0 }}>
            <HarnessIcon
              entry={props.selector.selectedHarness}
              displayName={activeHarness()}
              size={16}
              testID="consent-harness-icon"
            />
            <Text testID="consent-active-harness" style={{
              fontFamily: tokens.sans, fontSize: 13, fontWeight: 600, lineHeight: 19,
              color: tokens.ink, flexShrink: 1, minWidth: 0,
            }}>
              {activeHarness()}
            </Text>
          </View>
          <Text testID="consent-active-model" style={{
            fontFamily: tokens.sans, fontSize: 12.5, lineHeight: 18.75, color: tokens.inkSecondary,
          }}>
            {activeModel()}
          </Text>
        </View>
        <View
          testID="consent-change-harness"
          role="button"
          accessibilityLabel="更改分析工具"
          onPress={props.onOpenHarnessDialog}
          hoverStyle={{ backgroundColor: tokens.panel }}
          focusVisibleStyle={focusRing}
          style={{
            flexShrink: 0, minHeight: 32, paddingHorizontal: 12, borderRadius: 8,
            borderWidth: 1, borderColor: tokens.control, backgroundColor: tokens.paper,
            justifyContent: "center", alignItems: "center",
          }}
        >
          <Text style={{
            fontFamily: tokens.sans, fontSize: 12.5, lineHeight: 18.75, color: tokens.ink,
          }}>
            更改分析工具
          </Text>
        </View>
      </View>
      <View
        style={{
          flexDirection: stacked() ? "column" : "row",
          justifyContent: "flex-end",
          alignItems: "stretch",
          gap: 8,
        }}
      >
        <View
          testID="sheet-close"
          role="button"
          onPress={props.onClose}
          hoverStyle={{ backgroundColor: tokens.panel }}
          focusVisibleStyle={focusRing}
          style={secondaryButton}
        >
          <Text style={secondaryLabel}>关闭</Text>
        </View>
        <If when={props.plan.kind === "ready"}>
          <View
            testID="consent-confirm"
            role="button"
            onPress={props.onConfirm}
            hoverStyle={{ backgroundColor: tokens.accentPressed }}
            activeStyle={{ backgroundColor: tokens.accentActive }}
            focusVisibleStyle={focusRing}
            style={primaryButton}
          >
            <Text style={primaryLabel}>同意并开始分析</Text>
          </View>
        </If>
      </View>
    </View>
  );
}

const secondaryButton = {
  minHeight: 34,
  paddingHorizontal: 16,
  borderRadius: 8,
  borderWidth: 1,
  borderColor: tokens.control,
  backgroundColor: tokens.paper,
  alignItems: "center",
  justifyContent: "center",
} as const;

const secondaryLabel = {
  fontFamily: tokens.sans,
  fontSize: 13.5,
  fontWeight: 500,
  color: tokens.ink,
} as const;

const primaryButton = {
  minHeight: 34,
  paddingHorizontal: 16,
  borderRadius: 8,
  backgroundColor: tokens.accent,
  alignItems: "center",
  justifyContent: "center",
} as const;

const primaryLabel = {
  fontFamily: tokens.sans,
  fontSize: 13.5,
  fontWeight: 500,
  color: "#ffffff",
} as const;
