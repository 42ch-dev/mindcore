// Restrained Select over a small labelled target set: currently the analysis-tool
// harness switcher and the import sheet's destination selector (models use ModelPicker).
import { Text, View } from "nsh";
import { Select } from "nsh/base";
import { focusRing, tokens } from "./Window";

const labelStyle = {
  fontFamily: tokens.sans,
  fontSize: 12.5,
  fontWeight: 600,
  lineHeight: 18.75,
  color: tokens.inkLabel,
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

export function ChoicePicker(props: {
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
      <Text style={labelStyle}>{props.label}</Text>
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
