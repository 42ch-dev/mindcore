// Toggleable in-flow Agent Context Preview panel. Keeps hard constraints visibly distinct from
// budgeted Memory and Knowledge hits, with zero raw IDs, scores, cursors, or error codes.
import { Text, View } from "nsh";
import type {
  ContextBudgetPreset,
  ContextPreviewItem,
  ContextPreviewSource,
  ContextPreviewView,
} from "../state/workbench";
import { focusRing, hoverWash, tokens } from "./Window";

const mono = 'ui-monospace, "SF Mono", Menlo, Consolas, monospace';

const BUDGET_OPTIONS: readonly {
  preset: ContextBudgetPreset;
  label: string;
  testID: string;
}[] = [
  { preset: "compact", label: "紧凑", testID: "context-budget-compact" },
  { preset: "standard", label: "标准", testID: "context-budget-standard" },
];

const SOURCE_LABELS: Record<ContextPreviewSource, string> = {
  memory: "记忆",
  knowledge: "知识",
  rule: "硬约束",
  procedure: "硬约束",
  cognition: "认知判断",
};

const noteStyle = {
  fontFamily: tokens.sans,
  fontSize: 12.5,
  lineHeight: 18.75,
  color: tokens.inkSecondary,
} as const;

const sectionTitleStyle = {
  fontFamily: tokens.sans,
  fontSize: 12.5,
  fontWeight: 600,
  lineHeight: 18.75,
  color: tokens.inkLabel,
} as const;

const metaStyle = {
  fontFamily: tokens.sans,
  fontSize: 12.5,
  lineHeight: 18.75,
  color: tokens.inkLabel,
} as const;

const tagStyle = {
  fontFamily: tokens.sans,
  fontSize: 11.5,
  lineHeight: 18,
  color: tokens.accent,
  backgroundColor: tokens.accentBed,
  paddingHorizontal: 6,
  borderRadius: 9999,
} as const;

const neutralTagStyle = {
  fontFamily: tokens.sans,
  fontSize: 11.5,
  lineHeight: 18,
  color: tokens.inkSecondary,
  backgroundColor: tokens.panel,
  borderWidth: 1,
  borderColor: tokens.separator,
  paddingHorizontal: 6,
  borderRadius: 9999,
} as const;

function PreviewItemCard(props: { item: ContextPreviewItem; hard?: boolean }) {
  return (
    <View
      style={{
        backgroundColor: tokens.paper,
        borderWidth: 1,
        borderColor: tokens.separator,
        borderLeftWidth: props.hard ? 2 : 1,
        borderLeftColor: props.hard ? tokens.accent : tokens.separator,
        borderRadius: 8,
        paddingHorizontal: 12,
        paddingVertical: 8,
        gap: 4,
      }}
    >
      <Text
        style={{
          fontFamily: tokens.sans,
          fontSize: 14,
          lineHeight: 21.7,
          color: tokens.ink,
        }}
      >
        {props.item.text}
      </Text>
      <View
        style={{
          flexDirection: "row",
          flexWrap: "wrap",
          alignItems: "center",
          columnGap: 8,
          rowGap: 2,
        }}
      >
        <Text style={props.hard ? tagStyle : neutralTagStyle}>
          {props.hard ? "硬约束" : SOURCE_LABELS[props.item.source]}
        </Text>
        <If when={props.item.date}>
          {(date) => <Text style={metaStyle}>{date()}</Text>}
        </If>
        <If when={props.item.path}>
          {(path) => (
            <Text style={{ ...metaStyle, fontFamily: mono }}>{path()}</Text>
          )}
        </If>
      </View>
    </View>
  );
}

export interface ContextPreviewProps {
  preset: ContextBudgetPreset;
  onPresetChange: (preset: ContextBudgetPreset) => void;
  onClose: () => void;
  loading: boolean;
  failed: boolean;
  preview: ContextPreviewView | null;
}

export function ContextPreview(props: ContextPreviewProps) {
  return (
    <View
      testID="context-preview-panel"
      accessibilityLabel="模拟 Agent 上下文预览"
      style={{
        backgroundColor: tokens.panel,
        borderWidth: 1,
        borderColor: tokens.separator,
        borderRadius: 8,
        padding: 16,
        gap: 12,
      }}
    >
      <View
        style={{
          flexDirection: "row",
          flexWrap: "wrap",
          alignItems: "center",
          justifyContent: "space-between",
          gap: 8,
        }}
      >
        <Text
          style={{
            fontFamily: tokens.sans,
            fontSize: 14,
            fontWeight: 600,
            lineHeight: 19.6,
            color: tokens.ink,
          }}
        >
          模拟 Agent 上下文
        </Text>
        <View
          style={{
            flexDirection: "row",
            flexWrap: "wrap",
            alignItems: "center",
            gap: 8,
          }}
        >
          <View
            role="group"
            accessibilityLabel="上下文预算"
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
            <Each of={BUDGET_OPTIONS} key={(option) => option.preset}>
              {(option) => (
                <View
                  testID={option().testID}
                  role="button"
                  onPress={() => props.onPresetChange(option().preset)}
                  accessibilityState={{ pressed: props.preset === option().preset }}
                  hoverStyle={hoverWash}
                  focusVisibleStyle={focusRing}
                  style={{
                    paddingHorizontal: 10,
                    paddingVertical: 2,
                    minHeight: 26,
                    borderRadius: 6,
                    alignItems: "center",
                    justifyContent: "center",
                    backgroundColor: props.preset === option().preset ? tokens.paper : "transparent",
                  }}
                >
                  <Text
                    style={{
                      fontFamily: tokens.sans,
                      fontSize: 12.5,
                      fontWeight: props.preset === option().preset ? 600 : 400,
                      color: props.preset === option().preset ? tokens.ink : tokens.inkSecondary,
                    }}
                  >
                    {option().label}
                  </Text>
                </View>
              )}
            </Each>
          </View>
          <View
            testID="context-preview-close"
            role="button"
            accessibilityLabel="关闭"
            onPress={props.onClose}
            hoverStyle={hoverWash}
            focusVisibleStyle={focusRing}
            style={{
              minHeight: 28,
              paddingHorizontal: 10,
              borderRadius: 6,
              alignItems: "center",
              justifyContent: "center",
            }}
          >
            <Text
              style={{
                fontFamily: tokens.sans,
                fontSize: 12.5,
                fontWeight: 500,
                color: tokens.inkSecondary,
              }}
            >
              关闭
            </Text>
          </View>
        </View>
      </View>

      <Text style={noteStyle}>
        基于当前检索词模拟 Agent 实际收到的上下文
      </Text>

      <If when={props.loading}>
        <Text testID="context-preview-loading" accessibilityLiveRegion="polite" style={noteStyle}>
          正在组装上下文预览…
        </Text>
      </If>

      <If when={!props.loading && props.failed}>
        <Text testID="context-preview-failed" accessibilityLiveRegion="polite" style={noteStyle}>
          暂时无法生成上下文预览，请再试一次。
        </Text>
      </If>

      <If when={!props.loading && !props.failed ? props.preview : null}>
        {(preview) => (
          <View style={{ gap: 12 }}>
            <View testID="context-hard-constraints" style={{ gap: 6 }}>
              <View
                style={{
                  flexDirection: "row",
                  flexWrap: "wrap",
                  alignItems: "center",
                  justifyContent: "space-between",
                  gap: 6,
                }}
              >
                <Text style={sectionTitleStyle}>始终保留的硬约束</Text>
                <Text style={metaStyle}>不受预算裁剪</Text>
              </View>
              <If when={preview().hardConstraints.length === 0}>
                <Text style={noteStyle}>当前没有硬约束规则。</Text>
              </If>
              <Each of={preview().hardConstraints} key={(item) => item.key}>
                {(item) => <PreviewItemCard item={item()} hard />}
              </Each>
            </View>

            <View
              style={{
                borderTopWidth: 1,
                borderTopColor: tokens.separator,
                paddingTop: 12,
                gap: 6,
              }}
            />

            <View testID="context-budgeted-hits" style={{ gap: 6 }}>
              <View
                style={{
                  flexDirection: "row",
                  flexWrap: "wrap",
                  alignItems: "center",
                  justifyContent: "space-between",
                  gap: 6,
                }}
              >
                <Text style={sectionTitleStyle}>本次命中条目</Text>
                <Text style={metaStyle}>{`${preview().budgetedHits.length} 条`}</Text>
              </View>
              <If when={preview().budgetedHits.length === 0}>
                <Text style={noteStyle}>当前检索词没有命中上下文条目。</Text>
              </If>
              <Each of={preview().budgetedHits} key={(item) => item.key}>
                {(item) => <PreviewItemCard item={item()} />}
              </Each>
              <If when={preview().truncated}>
                <Text testID="context-preview-truncated" style={noteStyle}>
                  部分条目因预算已省略，可切换为「标准」查看更多。
                </Text>
              </If>
            </View>
          </View>
        )}
      </If>
    </View>
  );
}
