// Confirmation dialogs for replacing (superseding) or withdrawing (revoking) a Knowledge fact.
// Strictly uses the paper-and-green design tokens — zero red, zero raw error codes, and calm
// optimistic-concurrency conflict recovery that preserves the user's edited draft.
import { Scroll, Text, View, windowSize } from "nsh";
import type { InputRef } from "nsh";
import { Dialog, Input } from "nsh/base";
import type { ReadingItem } from "../state/reading";
import { focusRing, hoverWash, tokens } from "./Window";

const titleStyle = {
  fontFamily: tokens.sans,
  fontSize: 17,
  fontWeight: 600,
  lineHeight: 22.1,
  color: tokens.ink,
} as const;

const noteStyle = {
  fontFamily: tokens.sans,
  fontSize: 13,
  fontWeight: 400,
  lineHeight: 20.8,
  color: tokens.inkSecondary,
} as const;

const fieldLabelStyle = {
  fontFamily: tokens.sans,
  fontSize: 12.5,
  fontWeight: 600,
  lineHeight: 18.75,
  color: tokens.inkLabel,
} as const;

const previewTextStyle = {
  fontFamily: tokens.sans,
  fontSize: 14,
  lineHeight: 21.7,
  color: tokens.ink,
} as const;

const buttonBase = {
  minHeight: 34,
  paddingHorizontal: 16,
  borderRadius: 8,
  borderWidth: 1,
  borderColor: tokens.control,
  backgroundColor: tokens.paper,
  alignItems: "center",
  justifyContent: "center",
} as const;

const smallButton = {
  minHeight: 30,
  paddingHorizontal: 12,
  borderRadius: 8,
  borderWidth: 1,
  borderColor: tokens.control,
  backgroundColor: tokens.paper,
  alignItems: "center",
  justifyContent: "center",
  alignSelf: "flex-start",
} as const;

const buttonLabelStyle = {
  fontFamily: tokens.sans,
  fontSize: 13.5,
  fontWeight: 500,
  lineHeight: 18.9,
  color: tokens.ink,
} as const;

const smallButtonLabelStyle = {
  fontFamily: tokens.sans,
  fontSize: 12.5,
  fontWeight: 500,
  lineHeight: 18.75,
  color: tokens.ink,
} as const;

const dialogStyle = {
  width: "100%",
  maxWidth: 520,
  borderRadius: 12,
  backgroundColor: tokens.paper,
} as const;

function ConflictNotice(props: {
  message: string;
  refreshing: boolean;
  disabled: boolean;
  onRefresh: () => void;
}) {
  const blocked = () => props.disabled || props.refreshing;
  return (
    <View
      testID="knowledge-conflict-notice"
      role="status"
      style={{
        backgroundColor: tokens.panel,
        borderWidth: 1,
        borderColor: tokens.control,
        borderRadius: 8,
        padding: 12,
        gap: 8,
      }}
    >
      <Text
        accessibilityLiveRegion="polite"
        style={{
          fontFamily: tokens.sans,
          fontSize: 13,
          lineHeight: 20.8,
          color: tokens.ink,
        }}
      >
        {props.message}
      </Text>
      <View
        testID="knowledge-conflict-refresh"
        role="button"
        disabled={blocked()}
        accessibilityLabel="刷新最新内容"
        accessibilityState={{ disabled: blocked() }}
        onPress={blocked() ? undefined : props.onRefresh}
        hoverStyle={blocked() ? undefined : hoverWash}
        focusVisibleStyle={focusRing}
        style={[smallButton, { opacity: blocked() ? 0.5 : 1 }]}
      >
        <Text style={smallButtonLabelStyle}>
          {props.refreshing ? "正在刷新…" : "刷新最新内容"}
        </Text>
      </View>
    </View>
  );
}

export interface SupersedeKnowledgeDialogProps {
  target: ReadingItem | null;
  draft: string;
  error: string | null;
  conflict: boolean;
  targetGone?: boolean;
  busy: boolean;
  refreshing: boolean;
  onDraftChange: (value: string) => void;
  onRefresh: () => void;
  onConfirm: () => void;
  onCancel: () => void;
}

export function SupersedeKnowledgeDialog(props: SupersedeKnowledgeDialogProps) {
  let inputRef: InputRef | null = null;
  const confirmDisabled = () =>
    props.busy || props.conflict || props.refreshing || Boolean(props.targetGone);
  const cancelDisabled = () => props.busy || props.refreshing;

  function handleConfirm() {
    if (confirmDisabled()) return;
    if (props.draft.trim().length === 0) {
      inputRef?.focus();
    }
    props.onConfirm();
  }

  return (
    <If when={props.target}>
      {(target) => (
        <Dialog
          testID="supersede-dialog"
          open={true}
          animation="none"
          onCancel={() => {
            if (!props.busy && !props.refreshing) props.onCancel();
          }}
          accessibilityLabel="以新内容替代"
          backdropStyle={{ backgroundColor: tokens.inkOverlay }}
          style={dialogStyle}
        >
          <Scroll
            style={{ maxHeight: Math.max(240, windowSize().height - 48) }}
            contentStyle={{ gap: 16, padding: 20 }}
          >
            <Text style={titleStyle}>以新内容替代</Text>
            <Text style={noteStyle}>
              替代后，旧内容会保留在「此前的版本」中，Agent 上下文预览只使用新内容。
            </Text>

            <If when={props.conflict}>
              <ConflictNotice
                message="这条知识在编辑期间已被更新，你的草稿已保留。请刷新最新内容后再决定是否继续替代。"
                refreshing={props.refreshing}
                disabled={props.busy}
                onRefresh={props.onRefresh}
              />
            </If>

            <View
              style={{
                backgroundColor: tokens.panel,
                borderRadius: 8,
                padding: 12,
                gap: 4,
              }}
            >
              <Text style={fieldLabelStyle}>当前内容</Text>
              <Text testID="supersede-current-text" style={previewTextStyle}>
                {target().text}
              </Text>
            </View>

            <View style={{ gap: 6 }}>
              <Text style={fieldLabelStyle}>新内容</Text>
              <Input
                ref={(node) => { inputRef = node; }}
                testID="supersede-input"
                accessibilityLabel="新内容"
                value={props.draft}
                onChange={(event) => props.onDraftChange(event.value)}
                multiline
                readonly={props.busy}
                accessibilityState={{ invalid: !!props.error }}
                focusVisibleStyle={focusRing}
                style={{
                  fontFamily: tokens.sans,
                  fontSize: 13.5,
                  lineHeight: 21.6,
                  color: tokens.ink,
                  backgroundColor: tokens.paper,
                  borderWidth: 1,
                  borderColor: tokens.control,
                  borderRadius: 8,
                  paddingHorizontal: 12,
                  paddingVertical: 8,
                  minHeight: 84,
                  placeholderColor: tokens.inkLabel,
                  caretColor: tokens.accent,
                }}
              />
              <If when={props.error}>
                {(error) => (
                  <Text
                    testID="supersede-error"
                    accessibilityLiveRegion="polite"
                    style={{
                      fontFamily: tokens.sans,
                      fontSize: 12.5,
                      lineHeight: 18.75,
                      color: tokens.inkSecondary,
                    }}
                  >
                    {error()}
                  </Text>
                )}
              </If>
            </View>

            <View
              style={{
                flexDirection: "row",
                flexWrap: "wrap",
                justifyContent: "flex-end",
                gap: 8,
              }}
            >
              <View
                testID="supersede-cancel"
                role="button"
                disabled={cancelDisabled()}
                accessibilityLabel="取消"
                accessibilityState={{ disabled: cancelDisabled() }}
                onPress={cancelDisabled() ? undefined : props.onCancel}
                hoverStyle={cancelDisabled() ? undefined : hoverWash}
                focusVisibleStyle={focusRing}
                style={[buttonBase, { opacity: cancelDisabled() ? 0.5 : 1 }]}
              >
                <Text style={buttonLabelStyle}>取消</Text>
              </View>
              <View
                testID="supersede-confirm"
                role="button"
                disabled={confirmDisabled()}
                accessibilityLabel="确认替代"
                accessibilityState={{ disabled: confirmDisabled() }}
                onPress={confirmDisabled() ? undefined : handleConfirm}
                hoverStyle={confirmDisabled() ? undefined : { backgroundColor: tokens.accentBed }}
                focusVisibleStyle={focusRing}
                style={[buttonBase, { opacity: confirmDisabled() ? 0.5 : 1 }]}
              >
                <Text style={[buttonLabelStyle, { color: confirmDisabled() ? tokens.inkSecondary : tokens.accent }]}>
                  {props.busy ? "正在保存…" : "确认替代"}
                </Text>
              </View>
            </View>
          </Scroll>
        </Dialog>
      )}
    </If>
  );
}

export interface RevokeKnowledgeDialogProps {
  target: ReadingItem | null;
  error: string | null;
  conflict: boolean;
  targetGone?: boolean;
  busy: boolean;
  refreshing: boolean;
  onRefresh: () => void;
  onConfirm: () => void;
  onCancel: () => void;
}

export function RevokeKnowledgeDialog(props: RevokeKnowledgeDialogProps) {
  const confirmDisabled = () =>
    props.busy || props.conflict || props.refreshing || Boolean(props.targetGone);
  const cancelDisabled = () => props.busy || props.refreshing;

  return (
    <If when={props.target}>
      {(target) => (
        <Dialog
          testID="revoke-dialog"
          open={true}
          animation="none"
          onCancel={() => {
            if (!props.busy && !props.refreshing) props.onCancel();
          }}
          accessibilityLabel="撤回此条"
          backdropStyle={{ backgroundColor: tokens.inkOverlay }}
          style={dialogStyle}
        >
          <Scroll
            style={{ maxHeight: Math.max(240, windowSize().height - 48) }}
            contentStyle={{ gap: 16, padding: 20 }}
          >
            <Text style={titleStyle}>撤回此条</Text>
            <Text style={noteStyle}>
              撤回后，这条知识会立即从「知识」、检索与上下文预览中移除，可在列表底部的「查看已撤回」中回看。
            </Text>

            <If when={props.conflict}>
              <ConflictNotice
                message="这条知识在编辑期间已被更新，尚未撤回。请刷新最新内容后再决定是否继续撤回。"
                refreshing={props.refreshing}
                disabled={props.busy}
                onRefresh={props.onRefresh}
              />
            </If>

            <View
              style={{
                backgroundColor: tokens.panel,
                borderRadius: 8,
                padding: 12,
                gap: 4,
              }}
            >
              <Text style={fieldLabelStyle}>当前内容</Text>
              <Text testID="revoke-current-text" style={previewTextStyle}>
                {target().text}
              </Text>
            </View>

            <If when={props.error}>
              {(error) => (
                <Text
                  testID="revoke-error"
                  accessibilityLiveRegion="polite"
                  style={{
                    fontFamily: tokens.sans,
                    fontSize: 12.5,
                    lineHeight: 18.75,
                    color: tokens.inkSecondary,
                  }}
                >
                  {error()}
                </Text>
              )}
            </If>

            <View
              style={{
                flexDirection: "row",
                flexWrap: "wrap",
                justifyContent: "flex-end",
                gap: 8,
              }}
            >
              <View
                testID="revoke-cancel"
                role="button"
                disabled={cancelDisabled()}
                accessibilityLabel="取消"
                accessibilityState={{ disabled: cancelDisabled() }}
                onPress={cancelDisabled() ? undefined : props.onCancel}
                hoverStyle={cancelDisabled() ? undefined : hoverWash}
                focusVisibleStyle={focusRing}
                style={[buttonBase, { opacity: cancelDisabled() ? 0.5 : 1 }]}
              >
                <Text style={buttonLabelStyle}>取消</Text>
              </View>
              <View
                testID="revoke-confirm"
                role="button"
                disabled={confirmDisabled()}
                accessibilityLabel="确认撤回"
                accessibilityState={{ disabled: confirmDisabled() }}
                onPress={confirmDisabled() ? undefined : props.onConfirm}
                hoverStyle={confirmDisabled() ? undefined : hoverWash}
                focusVisibleStyle={focusRing}
                style={[buttonBase, { opacity: confirmDisabled() ? 0.5 : 1 }]}
              >
                <Text style={[buttonLabelStyle, { color: confirmDisabled() ? tokens.inkSecondary : tokens.ink }]}>
                  {props.busy ? "正在撤回…" : "确认撤回"}
                </Text>
              </View>
            </View>
          </Scroll>
        </Dialog>
      )}
    </If>
  );
}
