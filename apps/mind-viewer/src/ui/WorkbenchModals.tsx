// Memory edit/revoke and Memory/Knowledge manual-note dialogs. Paper and green tokens only;
// optimistic-concurrency conflicts stay calm and never clear the user's draft.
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

const inputStyle = {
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
  minHeight: 44,
  placeholderColor: tokens.inkLabel,
  caretColor: tokens.accent,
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

const buttonLabel = {
  fontFamily: tokens.sans,
  fontSize: 13.5,
  fontWeight: 500,
  lineHeight: 18.9,
  color: tokens.ink,
} as const;

const dialogStyle = {
  width: "100%",
  maxWidth: 520,
  borderRadius: 12,
  backgroundColor: tokens.paper,
} as const;

function MemoryConflict(props: {
  message: string;
  refreshing: boolean;
  busy: boolean;
  onRefresh: () => void;
}) {
  const blocked = () => props.refreshing || props.busy;
  return (
    <View
      testID="edit-conflict"
      role="status"
      style={{
        backgroundColor: tokens.panel,
        borderWidth: 1,
        borderColor: tokens.control,
        borderLeftWidth: 2,
        borderLeftColor: tokens.inkLabel,
        borderRadius: 8,
        padding: 12,
        gap: 8,
      }}
    >
      <Text accessibilityLiveRegion="polite" style={{ ...noteStyle, color: tokens.ink }}>
        {props.message}
      </Text>
      <View
        testID="edit-conflict-refresh"
        role="button"
        disabled={blocked()}
        accessibilityLabel="刷新最新内容"
        accessibilityState={{ disabled: blocked() }}
        onPress={blocked() ? undefined : props.onRefresh}
        hoverStyle={blocked() ? undefined : hoverWash}
        focusVisibleStyle={focusRing}
        style={{
          minHeight: 30,
          paddingHorizontal: 12,
          borderRadius: 8,
          borderWidth: 1,
          borderColor: tokens.control,
          backgroundColor: tokens.paper,
          alignItems: "center",
          justifyContent: "center",
          alignSelf: "flex-start",
          opacity: blocked() ? 0.5 : 1,
        }}
      >
        <Text style={{ fontFamily: tokens.sans, fontSize: 12.5, fontWeight: 500, color: tokens.ink }}>
          {props.refreshing ? "正在刷新…" : "刷新最新内容"}
        </Text>
      </View>
    </View>
  );
}

export interface AddItemDialogProps {
  kind: "memory" | "knowledge" | null;
  mindName: string;
  draft: string;
  note: string;
  error: string | null;
  busy: boolean;
  onDraftChange: (value: string) => void;
  onNoteChange: (value: string) => void;
  onConfirm: () => void;
  onCancel: () => void;
}

export function AddItemDialog(props: AddItemDialogProps) {
  let inputRef: InputRef | null = null;
  const label = () => (props.kind === "knowledge" ? "知识" : "记忆");
  const handleConfirm = () => {
    if (props.busy) return;
    if (props.draft.trim().length === 0) inputRef?.focus();
    props.onConfirm();
  };
  return (
    <If when={props.kind}>
      {() => (
        <Dialog
          testID="add-dialog"
          open={true}
          animation="none"
          onCancel={() => { if (!props.busy) props.onCancel(); }}
          accessibilityLabel={`补充一条${label()}`}
          backdropStyle={{ backgroundColor: tokens.inkOverlay }}
          style={dialogStyle}
        >
          <Scroll
            style={{ maxHeight: Math.max(240, windowSize().height - 48) }}
            contentStyle={{ gap: 14, padding: 20 }}
          >
            <Text style={titleStyle}>{`补充一条${label()}`}</Text>
            <Text style={noteStyle}>
              直接录入后会立即出现在列表、检索结果与上下文预览中，无需填写文件偏移。
            </Text>
            <View style={{ flexDirection: "row", flexWrap: "wrap", alignItems: "center", gap: 8 }}>
              <Text style={fieldLabelStyle}>来源标记</Text>
              <Text
                style={{
                  fontFamily: tokens.sans,
                  fontSize: 11.5,
                  lineHeight: 18,
                  color: tokens.accent,
                  backgroundColor: tokens.accentBed,
                  paddingHorizontal: 6,
                  borderRadius: 9999,
                }}
              >
                手动补充
              </Text>
            </View>

            <View style={{ gap: 6 }}>
              <Text style={fieldLabelStyle}>{`${label()}内容`}</Text>
              <Input
                ref={(node) => { inputRef = node; }}
                testID="add-input"
                accessibilityLabel={`${label()}内容`}
                value={props.draft}
                onChange={(event) => props.onDraftChange(event.value)}
                placeholder={`写下要补充到「${props.mindName}」的${label()}`}
                multiline
                readonly={props.busy}
                accessibilityState={{ invalid: !!props.error }}
                focusVisibleStyle={focusRing}
                style={{ ...inputStyle, minHeight: 88 }}
              />
            </View>

            <View style={{ gap: 6 }}>
              <Text style={fieldLabelStyle}>来源说明</Text>
              <Input
                testID="add-note"
                accessibilityLabel="来源说明"
                value={props.note}
                onChange={(event) => props.onNoteChange(event.value)}
                placeholder="简要记录这条信息的来源"
                readonly={props.busy}
                focusVisibleStyle={focusRing}
                style={inputStyle}
              />
            </View>

            <If when={props.error}>
              {(value) => (
                <Text
                  testID="add-error"
                  accessibilityLiveRegion="polite"
                  style={{ fontFamily: tokens.sans, fontSize: 12.5, lineHeight: 18.75, color: tokens.inkSecondary }}
                >
                  {value()}
                </Text>
              )}
            </If>

            <View style={{ flexDirection: "row", flexWrap: "wrap", justifyContent: "flex-end", gap: 8 }}>
              <View
                testID="add-cancel"
                role="button"
                disabled={props.busy}
                accessibilityLabel="取消"
                accessibilityState={{ disabled: props.busy }}
                onPress={props.busy ? undefined : props.onCancel}
                hoverStyle={props.busy ? undefined : hoverWash}
                focusVisibleStyle={focusRing}
                style={[buttonBase, { opacity: props.busy ? 0.5 : 1 }]}
              >
                <Text style={buttonLabel}>取消</Text>
              </View>
              <View
                testID="add-confirm"
                role="button"
                disabled={props.busy}
                accessibilityLabel="保存补充"
                accessibilityState={{ disabled: props.busy }}
                onPress={props.busy ? undefined : handleConfirm}
                hoverStyle={props.busy ? undefined : { backgroundColor: tokens.accentBed }}
                focusVisibleStyle={focusRing}
                style={[buttonBase, { opacity: props.busy ? 0.5 : 1 }]}
              >
                <Text style={[buttonLabel, { color: props.busy ? tokens.inkSecondary : tokens.accent }]}>
                  {props.busy ? "正在保存…" : "保存补充"}
                </Text>
              </View>
            </View>
          </Scroll>
        </Dialog>
      )}
    </If>
  );
}

export interface EditMemoryDialogProps {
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

export function EditMemoryDialog(props: EditMemoryDialogProps) {
  let inputRef: InputRef | null = null;
  const confirmDisabled = () =>
    props.busy || props.conflict || props.refreshing || Boolean(props.targetGone);
  const cancelDisabled = () => props.busy || props.refreshing;
  const handleConfirm = () => {
    if (confirmDisabled()) return;
    if (props.draft.trim().length === 0) inputRef?.focus();
    props.onConfirm();
  };

  return (
    <If when={props.target}>
      {(target) => (
        <Dialog
          testID="edit-dialog"
          open={true}
          animation="none"
          onCancel={() => { if (!cancelDisabled()) props.onCancel(); }}
          accessibilityLabel="修改记忆"
          backdropStyle={{ backgroundColor: tokens.inkOverlay }}
          style={dialogStyle}
        >
          <Scroll
            style={{ maxHeight: Math.max(240, windowSize().height - 48) }}
            contentStyle={{ gap: 16, padding: 20 }}
          >
            <Text style={titleStyle}>修改记忆</Text>
            <Text style={noteStyle}>
              保存后，旧内容保留在「此前的版本」中，检索与上下文预览仅使用新内容。
            </Text>

            <If when={props.conflict}>
              <MemoryConflict
                message="这条记忆刚被其他客户端更新，你的草稿已保留，请先刷新最新内容后再试。"
                refreshing={props.refreshing}
                busy={props.busy}
                onRefresh={props.onRefresh}
              />
            </If>

            <View style={{ backgroundColor: tokens.panel, borderRadius: 8, padding: 12, gap: 4 }}>
              <Text style={fieldLabelStyle}>当前内容</Text>
              <Text testID="edit-current-text" style={previewTextStyle}>
                {target().text}
              </Text>
            </View>

            <View style={{ gap: 6 }}>
              <Text style={fieldLabelStyle}>修改后的内容</Text>
              <Input
                ref={(node) => { inputRef = node; }}
                testID="edit-input"
                accessibilityLabel="修改后的内容"
                value={props.draft}
                onChange={(event) => props.onDraftChange(event.value)}
                multiline
                readonly={props.busy}
                accessibilityState={{ invalid: !!props.error }}
                focusVisibleStyle={focusRing}
                style={{ ...inputStyle, minHeight: 88 }}
              />
              <If when={props.error}>
                {(value) => (
                  <Text
                    testID="edit-error"
                    accessibilityLiveRegion="polite"
                    style={{ fontFamily: tokens.sans, fontSize: 12.5, lineHeight: 18.75, color: tokens.inkSecondary }}
                  >
                    {value()}
                  </Text>
                )}
              </If>
            </View>

            <View style={{ flexDirection: "row", flexWrap: "wrap", justifyContent: "flex-end", gap: 8 }}>
              <View
                testID="edit-cancel"
                role="button"
                disabled={cancelDisabled()}
                accessibilityLabel="取消"
                accessibilityState={{ disabled: cancelDisabled() }}
                onPress={cancelDisabled() ? undefined : props.onCancel}
                hoverStyle={cancelDisabled() ? undefined : hoverWash}
                focusVisibleStyle={focusRing}
                style={[buttonBase, { opacity: cancelDisabled() ? 0.5 : 1 }]}
              >
                <Text style={buttonLabel}>取消</Text>
              </View>
              <View
                testID="edit-confirm"
                role="button"
                disabled={confirmDisabled()}
                accessibilityLabel="保存修改"
                accessibilityState={{ disabled: confirmDisabled() }}
                onPress={confirmDisabled() ? undefined : handleConfirm}
                hoverStyle={confirmDisabled() ? undefined : { backgroundColor: tokens.accentBed }}
                focusVisibleStyle={focusRing}
                style={[buttonBase, { opacity: confirmDisabled() ? 0.5 : 1 }]}
              >
                <Text style={[buttonLabel, { color: confirmDisabled() ? tokens.inkSecondary : tokens.accent }]}>
                  {props.busy ? "正在保存…" : "保存修改"}
                </Text>
              </View>
            </View>
          </Scroll>
        </Dialog>
      )}
    </If>
  );
}

export interface RevokeMemoryDialogProps {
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

export function RevokeMemoryDialog(props: RevokeMemoryDialogProps) {
  const confirmDisabled = () =>
    props.busy || props.conflict || props.refreshing || Boolean(props.targetGone);
  const cancelDisabled = () => props.busy || props.refreshing;

  return (
    <If when={props.target}>
      {(target) => (
        <Dialog
          testID="revoke-memory-dialog"
          open={true}
          animation="none"
          onCancel={() => { if (!cancelDisabled()) props.onCancel(); }}
          accessibilityLabel="撤回此条记忆"
          backdropStyle={{ backgroundColor: tokens.inkOverlay }}
          style={dialogStyle}
        >
          <Scroll
            style={{ maxHeight: Math.max(240, windowSize().height - 48) }}
            contentStyle={{ gap: 16, padding: 20 }}
          >
            <Text style={titleStyle}>撤回此条</Text>
            <Text style={noteStyle}>
              撤回后，这条记忆不再出现在列表、检索结果和上下文预览中，仍可在底部「查看已撤回」中查看。
            </Text>

            <If when={props.conflict}>
              <MemoryConflict
                message="这条记忆刚被其他客户端更新，尚未撤回，请先刷新最新内容后再试。"
                refreshing={props.refreshing}
                busy={props.busy}
                onRefresh={props.onRefresh}
              />
            </If>

            <View style={{ backgroundColor: tokens.panel, borderRadius: 8, padding: 12, gap: 4 }}>
              <Text style={fieldLabelStyle}>即将撤回的内容</Text>
              <Text testID="revoke-memory-current-text" style={previewTextStyle}>
                {target().text}
              </Text>
            </View>

            <If when={props.error}>
              {(value) => (
                <Text
                  testID="revoke-memory-error"
                  accessibilityLiveRegion="polite"
                  style={{ fontFamily: tokens.sans, fontSize: 12.5, lineHeight: 18.75, color: tokens.inkSecondary }}
                >
                  {value()}
                </Text>
              )}
            </If>

            <View style={{ flexDirection: "row", flexWrap: "wrap", justifyContent: "flex-end", gap: 8 }}>
              <View
                testID="revoke-memory-cancel"
                role="button"
                disabled={cancelDisabled()}
                accessibilityLabel="取消"
                accessibilityState={{ disabled: cancelDisabled() }}
                onPress={cancelDisabled() ? undefined : props.onCancel}
                hoverStyle={cancelDisabled() ? undefined : hoverWash}
                focusVisibleStyle={focusRing}
                style={[buttonBase, { opacity: cancelDisabled() ? 0.5 : 1 }]}
              >
                <Text style={buttonLabel}>取消</Text>
              </View>
              <View
                testID="revoke-memory-confirm"
                role="button"
                disabled={confirmDisabled()}
                accessibilityLabel="确认撤回"
                accessibilityState={{ disabled: confirmDisabled() }}
                onPress={confirmDisabled() ? undefined : props.onConfirm}
                hoverStyle={confirmDisabled() ? undefined : hoverWash}
                focusVisibleStyle={focusRing}
                style={[buttonBase, { opacity: confirmDisabled() ? 0.5 : 1 }]}
              >
                <Text style={buttonLabel}>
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
