import { computed, Text, View } from "nsh";
import { RUNNING_TITLE } from "../state/run";
import type { RunBarAction, RunBarModel } from "../state/run";
import { focusRing, hoverWash, tokens, useNarrowWindow, useStackedLayout } from "./Window";

const titleStyle = {
  fontFamily: tokens.sans,
  fontSize: 14,
  fontWeight: 600,
  lineHeight: 19.6,
  color: tokens.ink,
} as const;

const sentenceStyle = {
  fontFamily: tokens.sans,
  fontSize: 13,
  lineHeight: 20.8,
  color: tokens.inkSecondary,
};

const pathStyle = {
  fontFamily: 'ui-monospace, "SF Mono", Menlo, Consolas, monospace',
  fontSize: 12.5,
  lineHeight: 18.75,
  color: tokens.inkLabel,
  numberOfLines: 1,
  textOverflow: "ellipsis",
  flexShrink: 1,
  minWidth: 0,
} as const;

const button = {
  minHeight: 30,
  paddingHorizontal: 12,
  borderRadius: 8,
  alignItems: "center",
  justifyContent: "center",
} as const;

const primary = { ...button, minHeight: 34, paddingHorizontal: 16, backgroundColor: tokens.accent };
const buttons = {
  continue: primary,
  retry: primary,
  judge: { ...button, borderWidth: 1, borderColor: tokens.control, backgroundColor: tokens.paper },
  close: button,
};
const labelColors = { continue: "#ffffff", retry: "#ffffff", judge: tokens.ink, close: tokens.inkSecondary };

function narrowText(sentence: string, narrow: boolean) {
  return narrow ? sentence.replace(/([；。])/g, "$1\n").trimEnd() : sentence;
}

export function RunBar(props: {
  model: RunBarModel;
  readOnly?: boolean;
  onContinue: () => void;
  onRetry: () => void;
  onJudge: () => void;
  onClose: () => void;
}) {
  const narrow = useNarrowWindow();
  const stacked = useStackedLayout();
  // Only state transitions change the live text. Progress stays in its non-live sibling.
  const announcement = computed(() => props.model.kind === "running" ? RUNNING_TITLE : props.model.title);
  const handlers: Record<RunBarAction, () => void> = {
    continue: () => props.onContinue(),
    retry: () => props.onRetry(),
    judge: () => props.onJudge(),
    close: () => props.onClose(),
  };
  return (
    <View
      testID="run-bar"
      role="region"
      accessibilityLabel="分析进度"
      style={{
        flexDirection: stacked() ? "column" : "row",
        flexWrap: stacked() ? "nowrap" : "wrap",
        alignItems: "flex-start",
        gap: 14,
        paddingHorizontal: 14,
        paddingVertical: 12,
        borderWidth: 1,
        borderColor: tokens.control,
        borderRadius: 8,
        backgroundColor: tokens.panel,
      }}
    >
      <View style={{
        width: stacked() ? "100%" : undefined,
        flexGrow: stacked() ? 0 : 1,
        flexShrink: stacked() ? 0 : 1,
        flexBasis: stacked() ? undefined : 240,
        minWidth: 0,
        gap: 3,
      }}>
        <View style={{ flexDirection: "row", flexWrap: "wrap", width: stacked() ? "100%" : undefined }}>
          <Text
            testID="run-title"
            accessibilityLiveRegion="polite"
            style={titleStyle}
          >
            {narrowText(announcement(), stacked() && props.model.kind !== "running")}
          </Text>
          <If when={props.model.kind === "running"}>
            <Text testID="run-count" accessibilityLiveRegion="none" style={titleStyle}>
              {props.model.title.slice(RUNNING_TITLE.length)}
            </Text>
          </If>
        </View>
        <If when={props.model.note}>
          {(note) => (
            <Text testID="run-note" accessibilityLiveRegion="polite" style={sentenceStyle}>
              {narrowText(note(), stacked())}
            </Text>
          )}
        </If>
        <Each of={props.model.uncertain} key="index">
          {(sentence, index) => (
            <Text testID={`run-uncertain-${index()}`} accessibilityLiveRegion="polite" style={sentenceStyle}>
              {narrowText(sentence(), stacked())}
            </Text>
          )}
        </Each>
        <If when={props.model.documents.length > 0}>
          <View
            testID="run-documents"
            role="list"
            accessibilityLabel="本次分析的文档"
            style={{ flexDirection: "row", flexWrap: "wrap", rowGap: 2, columnGap: 16, marginTop: 8 }}
          >
            <Each of={props.model.documents} key="index">
              {(document, index) => (
                <View
                  testID={`run-document-${index()}`}
                  accessible
                  accessibilityLabel={`${document().path}，${document().settled ? "已完成" : "未计入"}`}
                  style={{
                    flexDirection: "row",
                    alignItems: "center",
                    gap: 6,
                    flexBasis: narrow() ? "100%" : "45%",
                    flexGrow: 1,
                    minWidth: 0,
                  }}
                >
                  <View style={{
                    width: 8,
                    height: 8,
                    borderRadius: 4,
                    borderWidth: 1,
                    borderColor: document().settled ? tokens.accent : tokens.inkLabel,
                    backgroundColor: document().settled ? tokens.accent : "transparent",
                    flexShrink: 0,
                  }} />
                  <Text style={pathStyle}>{document().path}</Text>
                </View>
              )}
            </Each>
          </View>
        </If>
      </View>
      <If when={props.model.actions.length > 0}>
        <View style={{ flexDirection: "row", flexWrap: "wrap", alignItems: "center", gap: 8, flexShrink: 0 }}>
          <Each of={props.model.actions} key={(action) => action.id}>
            {(action) => {
              const gated = () => !!props.readOnly && action().id === "continue";
              const baseStyle = () => gated()
                ? { ...button, minHeight: 34, paddingHorizontal: 16, borderWidth: 1, borderColor: tokens.control, backgroundColor: tokens.paper, opacity: 0.5 }
                : buttons[action().id];
              return (
                <View
                  testID={`run-${action().id}`}
                  role="button"
                  disabled={gated()}
                  accessibilityState={{ disabled: gated() }}
                  accessibilityLabel={action().label}
                  onPress={handlers[action().id]}
                  hoverStyle={gated() ? undefined : buttons[action().id] === primary ? { backgroundColor: tokens.accentPressed } : hoverWash}
                  activeStyle={gated() ? undefined : buttons[action().id] === primary ? { backgroundColor: tokens.accentActive } : hoverWash}
                  focusVisibleStyle={focusRing}
                  style={baseStyle()}
                >
                  <Text style={{
                    fontFamily: tokens.sans,
                    fontSize: buttons[action().id] === primary ? 13.5 : 12.5,
                    fontWeight: 500,
                    color: gated() ? tokens.ink : labelColors[action().id],
                  }}>{action().label}</Text>
                </View>
              );
            }}
          </Each>
        </View>
      </If>
    </View>
  );
}
