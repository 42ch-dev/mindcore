// The 「本次导入 / 全部」 switch: the same list under the latest run or whole, in the small size.
import { Text, View } from "nsh";
import { focusRing, hoverWash, tokens } from "./Window";

/** Which part of a Mind's items the column shows. */
export type ReadingScope = "current" | "all";

const OPTIONS = [
  { scope: "current" as const, label: "本次导入", testID: "scope-current" },
  { scope: "all" as const, label: "全部", testID: "scope-all" },
];

export function ScopeRow(props: { scope: ReadingScope; onScope: (scope: ReadingScope) => void }) {
  return (
    <View
      role="group"
      accessibilityLabel="显示范围"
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
      <Each of={OPTIONS} key={(option) => option.scope}>
        {(option) => (
          <View
            testID={option().testID}
            role="button"
            onPress={() => props.onScope(option().scope)}
            accessibilityState={{ pressed: props.scope === option().scope }}
            hoverStyle={hoverWash}
            focusVisibleStyle={focusRing}
            style={{
              paddingHorizontal: 10,
              paddingVertical: 2,
              minHeight: 26,
              borderRadius: 6,
              backgroundColor: props.scope === option().scope ? tokens.paper : "transparent",
            }}
          >
            <Text
              style={{
                fontFamily: tokens.sans,
                fontSize: 12.5,
                fontWeight: props.scope === option().scope ? 600 : 400,
                color: props.scope === option().scope ? tokens.ink : tokens.inkSecondary,
              }}
            >
              {option().label}
            </Text>
          </View>
        )}
      </Each>
    </View>
  );
}
