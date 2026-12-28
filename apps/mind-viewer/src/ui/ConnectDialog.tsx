// The lightweight 连接 AI 助手 dialog: real `mindcore mcp` config snippets, least-privilege by
// default, zero credentials, and clipboard copy with a manual-copy fallback.
import { Clipboard, Scroll, signal, Text, View, windowSize } from "nsh";
import { Checkbox, Dialog } from "nsh/base";
import {
  buildCliEnvSnippet,
  buildMcpConfigJson,
  CONNECT_LIGHTWEIGHT_NOTE,
  connectWriteOffNote,
  connectWriteOnNote,
} from "../state/connect";
import { focusRing, hoverWash, tokens } from "./Window";

const mono = 'ui-monospace, "SF Mono", Menlo, Consolas, monospace';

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

export interface ConnectDialogProps {
  open: boolean;
  mindId: string;
  mindName: string;
  authorityRoot: string;
  onOpenChange: (open: boolean) => void;
  /** Optional clipboard writer override; defaults to `Clipboard.writeText` from `nsh`. */
  writeClipboard?: (text: string) => Promise<unknown>;
}

function ConnectBody(props: ConnectDialogProps) {
  const format = signal<"json" | "env">("json");
  const allowAdmin = signal(false);
  const copied = signal<string | null>(null);
  const code = () => {
    const options = {
      mindId: props.mindId,
      authorityRoot: props.authorityRoot,
      allowAdminWrites: allowAdmin(),
    };
    return format() === "json" ? buildMcpConfigJson(options) : buildCliEnvSnippet(options);
  };

  const copy = () => {
    const text = code();
    const write = props.writeClipboard ?? ((value: string) => Clipboard.writeText(value));
    void Promise.resolve()
      .then(() => write(text))
      .then(
        (result) => copied.set(result === "failed" ? "请手动复制上方文本" : "已复制到剪贴板"),
        () => copied.set("请手动复制上方文本"),
      );
  };

  const formatButton = (value: "json" | "env", label: string, testID: string) => (
    <View
      testID={testID}
      role="button"
      accessibilityLabel={label}
      accessibilityState={{ pressed: format() === value }}
      onPress={() => { format.set(value); copied.set(null); }}
      hoverStyle={hoverWash}
      focusVisibleStyle={focusRing}
      style={{
        minHeight: 30,
        paddingHorizontal: 12,
        borderRadius: 6,
        alignItems: "center",
        justifyContent: "center",
        backgroundColor: format() === value ? tokens.paper : "transparent",
      }}
    >
      <Text
        style={{
          fontFamily: tokens.sans,
          fontSize: 12.5,
          fontWeight: format() === value ? 600 : 400,
          color: format() === value ? tokens.ink : tokens.inkSecondary,
        }}
      >
        {label}
      </Text>
    </View>
  );

  return (
    <Dialog
      testID="connect-dialog"
      open={true}
      animation="none"
      onCancel={() => props.onOpenChange(false)}
      accessibilityLabel="连接 AI 助手"
      backdropStyle={{ backgroundColor: tokens.inkOverlay }}
      style={{ width: "100%", maxWidth: 620, borderRadius: 12, backgroundColor: tokens.paper }}
    >
      <View testID="connect-dialog-panel" style={{ width: "100%", maxWidth: 620, borderRadius: 12, backgroundColor: tokens.paper }}>
      <Scroll
        testID="connect-dialog-scroll"
        style={{ maxHeight: Math.max(240, windowSize().height - 48), maxWidth: "100%" }}
        contentStyle={{ gap: 14, padding: 20 }}
      >
        <Text style={titleStyle}>连接 AI 助手</Text>
        <Text style={noteStyle}>
          {`为「${props.mindName}」生成可直接粘贴的接入配置，不包含任何密钥或凭证。`}
        </Text>

        <View
          role="group"
          accessibilityLabel="接入配置格式"
          style={{
            flexDirection: "row",
            flexWrap: "wrap",
            alignSelf: "flex-start",
            gap: 2,
            backgroundColor: tokens.panel,
            borderWidth: 1,
            borderColor: tokens.separator,
            borderRadius: 8,
            padding: 2,
          }}
        >
          {formatButton("json", "MCP 配置（JSON）", "connect-format-json")}
          {formatButton("env", "CLI 环境变量", "connect-format-env")}
        </View>

        <Checkbox
          testID="connect-admin-writes"
          checked={allowAdmin()}
          onChange={(event) => { allowAdmin.set(event.checked); copied.set(null); }}
          accessibilityLabel="允许管理员写入权限"
          focusVisibleStyle={focusRing}
          hoverStyle={hoverWash}
          indicatorStyle={{
            width: 16,
            height: 16,
            borderRadius: 4,
            borderWidth: 1,
            borderColor: allowAdmin() ? tokens.accent : tokens.control,
            backgroundColor: allowAdmin() ? tokens.accent : tokens.paper,
            alignItems: "center",
            justifyContent: "center",
          }}
          indicator={allowAdmin()
            ? <Text style={{ fontSize: 11, lineHeight: 14, color: tokens.paper }}>✓</Text>
            : undefined}
          style={{ flexDirection: "row", alignItems: "center", alignSelf: "flex-start", gap: 8 }}
        >
          <Text style={{ fontFamily: tokens.sans, fontSize: 13, lineHeight: 20, color: tokens.ink }}>
            允许管理员写入权限
          </Text>
        </Checkbox>

        <Text testID="connect-permission-note" style={noteStyle}>
          {allowAdmin() ? connectWriteOnNote(props.mindName) : connectWriteOffNote(props.mindName)}
        </Text>

        <Scroll
          horizontal={true}
          testID="connect-code-scroll"
          style={{
            maxWidth: "100%",
            backgroundColor: tokens.panel,
            borderWidth: 1,
            borderColor: tokens.separator,
            borderRadius: 8,
          }}
          contentStyle={{ padding: 12 }}
        >
          <View selectable={true}>
            <Text
              testID="connect-code"
              style={{
                fontFamily: mono,
                fontSize: 12.5,
                lineHeight: 18.75,
                color: tokens.ink,
                userSelect: "text",
              }}
            >
              {code()}
            </Text>
          </View>
        </Scroll>

        <Text testID="connect-lightweight-note" style={noteStyle}>
          {CONNECT_LIGHTWEIGHT_NOTE}
        </Text>

        <View
          style={{
            flexDirection: "row",
            flexWrap: "wrap",
            alignItems: "center",
            justifyContent: "space-between",
            gap: 8,
          }}
        >
          <View style={{ flexDirection: "row", flexWrap: "wrap", alignItems: "center", gap: 8, minWidth: 0 }}>
            <View
              testID="connect-copy"
              role="button"
              accessibilityLabel="复制配置"
              onPress={copy}
              hoverStyle={{ backgroundColor: tokens.accentBed }}
              focusVisibleStyle={focusRing}
              style={{
                minHeight: 34,
                paddingHorizontal: 14,
                borderRadius: 8,
                borderWidth: 1,
                borderColor: tokens.accent,
                backgroundColor: tokens.paper,
                alignItems: "center",
                justifyContent: "center",
              }}
            >
              <Text style={{ fontFamily: tokens.sans, fontSize: 13.5, fontWeight: 500, color: tokens.accent }}>
                复制配置
              </Text>
            </View>
            <If when={copied()}>
              {(message) => (
                <View testID="connect-copy-feedback" role="status" style={{ minHeight: 20, justifyContent: "center" }}>
                  <Text
                    accessibilityLiveRegion="polite"
                    style={{ fontFamily: tokens.sans, fontSize: 12.5, lineHeight: 18.75, color: tokens.inkSecondary }}
                  >
                    {message()}
                  </Text>
                </View>
              )}
            </If>
          </View>
          <View
            testID="connect-close"
            role="button"
            accessibilityLabel="关闭"
            onPress={() => props.onOpenChange(false)}
            hoverStyle={hoverWash}
            focusVisibleStyle={focusRing}
            style={{
              minHeight: 34,
              paddingHorizontal: 16,
              borderRadius: 8,
              borderWidth: 1,
              borderColor: tokens.control,
              backgroundColor: tokens.paper,
              alignItems: "center",
              justifyContent: "center",
            }}
          >
            <Text style={{ fontFamily: tokens.sans, fontSize: 13.5, fontWeight: 500, color: tokens.ink }}>
              关闭
            </Text>
          </View>
        </View>
      </Scroll>
      </View>
    </Dialog>
  );
}

export function ConnectDialog(props: ConnectDialogProps) {
  return (
    <If when={props.open}>
      <ConnectBody {...props} />
    </If>
  );
}

export default ConnectDialog;
