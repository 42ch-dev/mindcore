// The import sheet's tail: the optional batch note, the restrained harness/model selector when
// more than one target exists, the destination this host observed, and the one action the state
// allows. It sends nothing itself; only a ready plan hands the shell the batch, and an unknown or
// refused destination or a running analysis leaves 关闭 as the only action.
import { Text, View } from "nsh";
import { Input, Select } from "nsh/base";
import {
  ANALYZED_LABEL,
  NOTE_LABEL,
  NOTE_LIMIT,
  type ConsentPlan,
  type SelectorView,
} from "../state/consent";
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

const selectTrigger = {
  flexDirection: "row",
  alignItems: "center",
  justifyContent: "space-between",
  gap: 8,
  minHeight: 36,
  paddingHorizontal: 11,
  paddingVertical: 6,
  borderWidth: 1,
  borderColor: tokens.control,
  borderRadius: 8,
  backgroundColor: tokens.paper,
} as const;

const selectValue = {
  fontFamily: tokens.sans,
  fontSize: 13,
  lineHeight: 20.8,
  color: tokens.ink,
  flex: 1,
  minWidth: 0,
  numberOfLines: 1,
  textOverflow: "ellipsis",
} as const;

const selectChevron = {
  fontFamily: tokens.sans,
  fontSize: 12.5,
  lineHeight: 18.75,
  color: tokens.inkLabel,
  flexShrink: 0,
} as const;

const selectPopup = {
  backgroundColor: tokens.paper,
  borderWidth: 1,
  borderColor: tokens.control,
  borderRadius: 8,
  paddingVertical: 4,
} as const;

const selectItem = {
  fontFamily: tokens.sans,
  fontSize: 13,
  lineHeight: 20.8,
  color: tokens.ink,
  paddingHorizontal: 10,
  paddingVertical: 8,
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
      <If when={props.selector.visible}>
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

function ChoicePicker(props: {
  testID: string;
  label: string;
  stacked: boolean;
  value: string | null;
  items: { value: string; title: string }[];
  onChange: (value: string) => void;
}) {
  const selected = () => props.items.find((item) => item.value === props.value)?.title ?? "";
  return (
    <View style={{ flex: props.stacked ? undefined : 1, minWidth: 0, gap: 6 }}>
      <Text style={noteLabel}>{props.label}</Text>
      <Select
        accessibilityLabel={props.label}
        items={props.items}
        value={props.value}
        onChange={(event) => {
          if (event.value !== null) props.onChange(event.value);
        }}
        trigger={
          <View testID={props.testID} style={selectTrigger} focusVisibleStyle={focusRing}>
            <Text testID={`${props.testID}-value`} style={selectValue}>{selected()}</Text>
            <Text style={selectChevron}>▾</Text>
          </View>
        }
        popupStyle={selectPopup}
        listStyle={{ maxHeight: 260 }}
        itemStyle={selectItem}
      />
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
