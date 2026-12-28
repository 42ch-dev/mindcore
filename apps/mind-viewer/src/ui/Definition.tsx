// The definition of one Mind: the header's name with its 「定义」 disclosure, and the panel it
// opens. The name is the same one the rail shows; the panel only repeats what was saved.
import { Scroll, Text, View, windowSize } from "nsh";
import type { ViewRef } from "nsh";
import type { ProfileView } from "mindcore";
import type { MindEntry } from "../state/minds";
import { perspectiveSentence } from "../state/minds";
import { focusRing, headingStyle, hoverWash, tokens, useNarrowWindow, useStackedLayout } from "./Window";

interface Row {
  label: string;
  value: string;
}

export function Definition(props: {
  entry: MindEntry & { definition: ProfileView };
  open: boolean;
  onToggle: () => void;
  importRef: (node: ViewRef | null) => void;
  onImport: () => void;
  onConnect?: () => void;
  secondary: boolean;
  available: boolean;
  readOnly?: boolean;
}) {
  const narrow = useNarrowWindow();
  const stacked = useStackedLayout();
  const quietImport = () => props.secondary || !!props.readOnly;
  function rows(): Row[] {
    const definition = props.entry.definition;
    const listed: Row[] = [];
    if (definition.description) {
      listed.push({ label: "简介", value: definition.description });
    }
    if (definition.tags.length > 0) {
      listed.push({ label: "标签", value: definition.tags.join(" · ") });
    }
    if (definition.aliases.length > 0) {
      listed.push({ label: "别名 / 关键词", value: definition.aliases.join(" · ") });
    }
    listed.push({ label: "提取视角", value: perspectiveSentence(props.entry.name) });
    return listed;
  }
  return (
    <View style={{ gap: 12 }}>
      <View style={{ flexDirection: "row", alignItems: "center", gap: 8, minWidth: 0 }}>
        <Text
          testID="mind-name"
          role="header"
          style={[
            headingStyle(narrow()),
            { flexShrink: 1, minWidth: 0, numberOfLines: 1, textOverflow: "ellipsis" },
          ]}
        >
          {props.entry.name}
        </Text>
        <View
          testID="definition-toggle"
          role="button"
          onPress={props.onToggle}
          accessibilityState={{ expanded: props.open }}
          hoverStyle={{ backgroundColor: tokens.accentBed }}
          focusVisibleStyle={focusRing}
          style={{ paddingHorizontal: 8, paddingVertical: 1, minHeight: 24, borderRadius: 8, flexShrink: 0 }}
        >
          <Text style={{ fontFamily: tokens.sans, fontSize: 13.5, fontWeight: 500, color: tokens.accent }}>
            定义
          </Text>
        </View>
        <View style={{ flexDirection: "row", alignItems: "center", gap: 8, marginLeft: "auto", flexShrink: 0 }}>
          <If when={props.available && props.onConnect}>
            <View
              testID="connect-ai"
              role="button"
              accessibilityLabel="连接 AI 助手"
              onPress={props.onConnect}
              hoverStyle={hoverWash}
              focusVisibleStyle={focusRing}
              style={{
                minHeight: 34, paddingHorizontal: 12, flexShrink: 0,
                borderRadius: 8, alignItems: "center", justifyContent: "center",
                backgroundColor: tokens.paper,
                borderWidth: 1, borderColor: tokens.control,
              }}
            >
              <Text style={{ fontFamily: tokens.sans, fontSize: 13.5, fontWeight: 500, color: tokens.ink }}>
                连接 AI 助手
              </Text>
            </View>
          </If>
          <If when={props.available}>
            <View
              testID="open-import"
              ref={props.importRef}
              role="button"
              disabled={!!props.readOnly}
              accessibilityState={{ disabled: !!props.readOnly }}
              onPress={props.onImport}
              focusVisibleStyle={focusRing}
              hoverStyle={props.readOnly ? undefined : quietImport() ? hoverWash : { backgroundColor: tokens.accentPressed }}
              style={{
                minHeight: 34, paddingHorizontal: 16, flexShrink: 0,
                borderRadius: 8, alignItems: "center", justifyContent: "center",
                backgroundColor: quietImport() ? tokens.paper : tokens.accent,
                borderWidth: 1, borderColor: quietImport() ? tokens.control : tokens.accent,
                opacity: props.readOnly ? 0.5 : 1,
              }}
            >
              <Text style={{ fontFamily: tokens.sans, fontSize: 13.5, fontWeight: 600, color: quietImport() ? tokens.ink : "#ffffff" }}>
                导入
              </Text>
            </View>
          </If>
        </View>
      </View>
      <If when={props.open}>
        <Scroll
          testID="definition-panel"
          role="region"
          accessibilityLabel="这个 Mind 的定义"
          style={{
            backgroundColor: tokens.panel,
            borderWidth: 1,
            borderColor: tokens.separator,
            borderRadius: 8,
            maxHeight: Math.max(92, windowSize().height * 0.26),
          }}
          contentStyle={{ paddingHorizontal: 16, paddingVertical: 12, gap: 6 }}
        >
          <Each of={rows()} key={(row) => row.label}>
            {(row) => (
              <View
                style={{
                  flexDirection: stacked() ? "column" : "row",
                  gap: stacked() ? 2 : 12,
                  alignItems: stacked() ? "stretch" : "flex-start",
                }}
              >
                <Text
                  style={{
                    fontFamily: tokens.sans,
                    fontSize: 12.5,
                    lineHeight: 18.75,
                    color: tokens.inkLabel,
                    width: stacked() ? undefined : 96,
                    flexShrink: 0,
                  }}
                >
                  {row().label}
                </Text>
                <Text
                  style={{
                    fontFamily: tokens.sans,
                    fontSize: 13.5,
                    lineHeight: 22.3,
                    color: tokens.inkSecondary,
                    flexShrink: 1,
                    minWidth: 0,
                  }}
                >
                  {row().value}
                </Text>
              </View>
            )}
          </Each>
        </Scroll>
      </If>
    </View>
  );
}
