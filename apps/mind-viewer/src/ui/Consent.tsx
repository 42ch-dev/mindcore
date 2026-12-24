// The import sheet's tail: the optional batch note, the honest destination sentence and the
// one action the state allows. Switchers stay collapsed behind 更改分析工具 until asked for.
// It sends nothing itself; only a ready plan hands the shell the batch.
import { signal, Text, View } from "nsh";
import { Input } from "nsh/base";
import {
  ANALYZED_LABEL,
  NOTE_LABEL,
  NOTE_LIMIT,
  type ConsentPlan,
  type SelectorView,
} from "../state/consent";
import { ChoicePicker } from "./ChoicePicker";
import { focusRing, hoverWash, tokens, useStackedLayout } from "./Window";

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
  onChoose: (key: string) => void;
  onClose: () => void;
  onConfirm: () => void;
}) {
  const stacked = useStackedLayout();
  const pickerOpen = signal(false);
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
      <If when={props.selector.visible}>
        <View
          testID="consent-change-harness"
          role="button"
          accessibilityLabel="更改分析工具"
          accessibilityState={{ expanded: pickerOpen() }}
          onPress={() => pickerOpen.set(!pickerOpen())}
          hoverStyle={hoverWash}
          focusVisibleStyle={focusRing}
          style={{
            alignSelf: "flex-start", minHeight: 28, paddingHorizontal: 4, borderRadius: 6,
            justifyContent: "center",
          }}
        >
          <Text style={{
            fontFamily: tokens.sans, fontSize: 12.5, lineHeight: 18.75, color: tokens.inkSecondary,
          }}>
            更改分析工具
          </Text>
        </View>
      </If>
      <If when={pickerOpen()}>
        <View
          testID="consent-selector"
          style={{
            flexDirection: stacked() ? "column" : "row",
            alignItems: stacked() ? "stretch" : "flex-start",
            gap: 10,
          }}
        >
          <If when={props.selector.harnesses.length > 1}>
            <ChoicePicker
              testID="harness-select"
              label="分析工具"
              stacked={stacked()}
              value={props.selector.selectedHarness}
              items={props.selector.harnesses.map((harness) => ({
                value: harness.entry,
                title: harness.label,
              }))}
              onChange={(value) => {
                const next = props.selector.harnesses.find((harness) => harness.entry === value);
                if (next) props.onChoose(next.defaultKey);
              }}
            />
          </If>
          <If when={props.selector.models.length > 1}>
            <ChoicePicker
              testID="model-select"
              label="模型"
              stacked={stacked()}
              value={props.selector.selectedModel}
              items={props.selector.models.map((model) => ({
                value: model.key,
                title: model.label,
              }))}
              onChange={props.onChoose}
            />
          </If>
        </View>
      </If>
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
