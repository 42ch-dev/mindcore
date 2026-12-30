// The rail: the brand, 「新建 Mind」, and the Minds this caller may see with their status line.
// One row is one pressable stop; the current Mind sits on the page surface.
import { Scroll, Text, View } from "nsh";
import type { HarnessView } from "../state/harness";
import type { MindEntry } from "../state/minds";
import { statusLine } from "../state/minds";
import { RailHarness } from "./HarnessStatus";
import { focusRing, hoverWash, tokens, useNarrowWindow } from "./Window";

export function Rail(props: {
  minds: MindEntry[];
  currentId: string | null;
  active: ReadonlySet<string>;
  busy: boolean;
  loadFailed: boolean;
  readOnly?: boolean;
  harness: HarnessView;
  harnessDialogOpen: boolean;
  onNew: () => void;
  onSelect: (id: string) => void;
  onHarnessDialogOpenChange: (open: boolean) => void;
}) {
  const narrow = useNarrowWindow();
  const newDisabled = () => props.busy || (!!props.readOnly && !props.loadFailed);
  return (
    <View
      style={{
        flexDirection: narrow() ? "row" : "column",
        alignItems: narrow() ? "center" : "stretch",
        gap: narrow() ? 12 : 4,
        width: narrow() ? "100%" : 224,
        paddingHorizontal: 12,
        paddingTop: narrow() ? 12 : 20,
        paddingBottom: narrow() ? 12 : 14,
        borderRightWidth: narrow() ? 0 : 1,
        borderRightColor: tokens.separator,
        backgroundColor: tokens.rail,
      }}
    >
      <Text
        style={{
          fontFamily: tokens.sans,
          fontSize: 14,
          fontWeight: 600,
          letterSpacing: 0.5,
          flexShrink: 0,
          color: tokens.inkSecondary,
          paddingHorizontal: 10,
          paddingBottom: narrow() ? 0 : 16,
        }}
      >
        Mind Viewer
      </Text>
      <View
        testID="new-mind"
        role="button"
        disabled={newDisabled()}
        accessibilityState={{ disabled: newDisabled() }}
        onPress={props.onNew}
        hoverStyle={newDisabled() ? undefined : hoverWash}
        focusVisibleStyle={focusRing}
        style={{
          paddingHorizontal: 10,
          paddingVertical: 5,
          minHeight: 32,
          borderRadius: 8,
          flexShrink: 0,
          opacity: newDisabled() ? 0.5 : 1,
        }}
      >
        <Text style={{ fontFamily: tokens.sans, fontSize: 13.5, fontWeight: 500, color: tokens.inkSecondary }}>
          {props.loadFailed ? "重试" : "新建 Mind"}
        </Text>
      </View>
      <Scroll
        horizontal={narrow()}
        testID="rail-list"
        role="list"
        accessibilityLabel="Mind 列表"
        style={{ flex: 1, minWidth: narrow() ? 60 : 0, minHeight: 0 }}
        contentStyle={{ flexDirection: narrow() ? "row" : "column", gap: narrow() ? 4 : 2 }}
      >
        <Each of={props.minds} key={(mind) => mind.id}>
          {(mind, index) => (
            <View
              testID={`rail-mind-${index()}`}
              role="button"
              disabled={props.busy || props.loadFailed}
              onPress={() => props.onSelect(mind().id)}
              accessibilityState={{ current: mind().id === props.currentId }}
              hoverStyle={hoverWash}
              focusVisibleStyle={focusRing}
              style={{
                paddingHorizontal: 10,
                paddingVertical: 8,
                minHeight: 38,
                gap: 2,
                borderRadius: 8,
                borderWidth: 1,
                borderColor: mind().id === props.currentId ? tokens.separator : "transparent",
                backgroundColor: mind().id === props.currentId ? tokens.paper : "transparent",
              }}
            >
              <Text
                testID={`rail-name-${index()}`}
                style={{
                  fontFamily: tokens.sans,
                  fontSize: 13.5,
                  fontWeight: 600,
                  lineHeight: 19,
                  color: tokens.ink,
                  numberOfLines: 1,
                  textOverflow: "ellipsis",
                }}
              >
                {mind().name}
              </Text>
              <Text
                style={{
                  fontFamily: tokens.sans,
                  fontSize: 12.5,
                  lineHeight: 18.7,
                  color: tokens.inkSecondary,
                }}
              >
                {props.active.has(mind().id) ? "分析中" : statusLine(mind())}
              </Text>
            </View>
          )}
        </Each>
      </Scroll>
      <RailHarness
        view={props.harness}
        open={props.harnessDialogOpen}
        onOpenChange={props.onHarnessDialogOpenChange}
      />
    </View>
  );
}
