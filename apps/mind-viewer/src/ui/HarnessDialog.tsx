// The one reusable 分析工具与模型 settings dialog: mounted once by MindWindow and
// opened by the Rail trigger, ImportSheet/Consent 更改分析工具, or onboarding 设置.
// Selection delegates to the shared onChoose so the dialog, Rail and consent sentence sync live.
import { Scroll, Text, View, signal, windowSize } from "nsh";
import { Checkbox, Dialog, Input } from "nsh/base";
import { HARNESS_AUTH_MISSING, type HarnessView } from "../state/harness";
import { harnessCatalog, harnessMeta } from "../reasoning/hub";
import type { EmbedderStore } from "../state/embedder";
import { ChoicePicker } from "./ChoicePicker";
import { HarnessIcon } from "./HarnessIcon";
import { ModelPicker } from "./ModelPicker";
import { focusRing, hoverWash, tokens, useStackedLayout } from "./Window";

const titleStyle = {
  fontFamily: tokens.sans,
  fontSize: 17,
  fontWeight: 600,
  lineHeight: 22.1,
  color: tokens.ink,
} as const;

const labelStyle = {
  fontFamily: tokens.sans,
  fontSize: 12.5,
  fontWeight: 600,
  lineHeight: 18.75,
  color: tokens.inkLabel,
} as const;

const detailStyle = {
  fontFamily: tokens.sans,
  fontSize: 13,
  fontWeight: 400,
  lineHeight: 20,
  color: tokens.inkSecondary,
} as const;

const activeStyle = {
  fontFamily: tokens.sans,
  fontSize: 14,
  fontWeight: 600,
  lineHeight: 20,
  color: tokens.ink,
} as const;

// Deliberately no numberOfLines/textOverflow: the active model must read in full.
const activeModelStyle = {
  fontFamily: tokens.sans,
  fontSize: 13.5,
  fontWeight: 500,
  lineHeight: 19.5,
  color: tokens.ink,
} as const;

const quietHintStyle = {
  fontFamily: tokens.sans,
  fontSize: 12.5,
  lineHeight: 18.75,
  color: tokens.inkSecondary,
} as const;

const sectionStyle = {
  gap: 8,
  minWidth: 0,
  paddingTop: 16,
  borderTopWidth: 1,
  borderTopColor: tokens.separator,
} as const;

const smallButton = {
  minHeight: 32,
  paddingHorizontal: 12,
  borderRadius: 8,
  borderWidth: 1,
  borderColor: tokens.control,
  backgroundColor: tokens.paper,
  alignItems: "center",
  justifyContent: "center",
  flexShrink: 0,
} as const;

const smallButtonLabel = {
  fontFamily: tokens.sans,
  fontSize: 12.5,
  fontWeight: 400,
  lineHeight: 18.75,
  color: tokens.ink,
} as const;

const semanticInputStyle = {
  flexGrow: 1,
  flexBasis: 160,
  minWidth: 0,
  minHeight: 36,
  fontFamily: tokens.sans,
  fontSize: 13,
  color: tokens.ink,
  backgroundColor: tokens.paper,
  borderWidth: 1,
  borderColor: tokens.control,
  borderRadius: 8,
  paddingHorizontal: 10,
  paddingVertical: 7,
  placeholderColor: tokens.inkLabel,
  caretColor: tokens.accent,
} as const;

export interface HarnessDialogProps {
  view: HarnessView;
  open: boolean;
  onOpenChange: (open: boolean) => void;
  onChoose: (key: string) => void;
  onRefresh: () => void;
  embedder: EmbedderStore;
}

export function HarnessDialog(props: HarnessDialogProps) {
  const stacked = useStackedLayout();
  const catalogOpen = signal(false);
  const hintField = () =>
    props.view.sentence === HARNESS_AUTH_MISSING ? "loginHint" : "installHint";
  const hintEntries = () => {
    const field = hintField();
    return harnessCatalog().filter((entry) => (entry[field] ?? "").trim().length > 0);
  };
  const brandLine = () => {
    const meta = harnessMeta(props.view.selector.selectedHarness ?? "");
    if (!meta) return "";
    const parts = [meta.shortName.trim(), meta.vendor.trim()]
      .filter((part) => part.length > 0);
    return [...new Set(parts)].join(" · ");
  };
  const unavailableSentence = () =>
    props.view.sentence === HARNESS_AUTH_MISSING
      ? "本机 harness 的认证当前不可用，这次请求没有发出。请完成登录后重新检测。"
      : props.view.sentence;
  const metaLine = () => {
    const model = props.view.selector.models.find(
      (item) => item.key === props.view.selector.selectedModel,
    );
    if (!model) return "";
    if (model.tier === "pure_reasoning") {
      const [hostName = "", api = ""] = model.sub.split(" · ");
      return `主机 ${hostName} · 协议 ${api}`;
    }
    return `权限 denyAll · 上游由 ${model.harness} 配置管理`;
  };
  const semanticStatus = () => {
    const store = props.embedder;
    const enabled = store.config().enabled;
    const status = store.status();
    if (store.busy()) {
      return { text: "正在检查连接…", green: false, retry: false, disable: false };
    }
    if (enabled && status === "reachable") {
      return {
        text: `已连接至 ${store.config().endpoint}，当前使用语义与关键词混合检索。`,
        green: true,
        retry: false,
        disable: false,
      };
    }
    if (enabled && status === "unreachable") {
      return {
        text: "语义服务暂不可达，已自动回退为关键词匹配。列表与上下文预览不受影响。",
        green: false,
        retry: true,
        disable: true,
      };
    }
    if (!enabled && status === "reachable") {
      return {
        text: "目标地址当前可达；勾选开关即可启用混合检索。",
        green: false,
        retry: false,
        disable: false,
      };
    }
    if (!enabled && status === "unreachable") {
      return {
        text: "当前无法连接目标地址；启用后也会温和回退为关键词匹配。",
        green: false,
        retry: false,
        disable: false,
      };
    }
    return null;
  };
  const harnessItems = () => props.view.selector.harnesses.map((harness) => ({
    value: harness.entry,
    title: harness.label,
  }));
  const chooseHarness = (entry: string) => {
    const next = props.view.selector.harnesses.find((harness) => harness.entry === entry);
    if (next) props.onChoose(next.defaultKey);
  };
  return (
    <If when={props.open}>
      <Dialog
        testID="harness-dialog"
        open={true}
        animation="none"
        onCancel={() => props.onOpenChange(false)}
        accessibilityLabel="分析工具与模型"
        backdropStyle={{ backgroundColor: tokens.inkOverlay }}
        style={{ width: "100%", maxWidth: 520, borderRadius: 12, backgroundColor: tokens.paper }}
      >
        <View style={{ width: "100%", minWidth: 0 }}>
        <Scroll
          testID="harness-dialog-scroll"
          style={{ maxHeight: Math.max(200, windowSize().height - 140), flexShrink: 1 }}
          contentStyle={{ gap: 20, padding: 20 }}
        >
          <Text testID="harness-dialog-title" style={titleStyle}>
            分析工具与模型
          </Text>

          <If when={props.view.status === "discovering"}>
            <Text testID="rail-harness-discovering" accessibilityLiveRegion="polite" style={detailStyle}>
              {props.view.sentence}
            </Text>
          </If>

          <If when={props.view.status === "unavailable"}>
            <View style={{ gap: 8 }}>
              <Text testID="rail-harness-unavailable" accessibilityLiveRegion="polite" style={detailStyle}>
                {unavailableSentence()}
              </Text>
              <Text style={quietHintStyle}>已隐藏本地路径、密钥与不可用模型列表。</Text>
              <View
                testID="harness-unavailable-hints"
                style={{
                  backgroundColor: tokens.panel,
                  borderWidth: 1,
                  borderColor: tokens.separator,
                  borderRadius: 8,
                  padding: 10,
                  gap: 8,
                  minWidth: 0,
                }}
              >
                <Each of={catalogOpen() ? hintEntries() : hintEntries().slice(0, 3)} key={(entry) => entry.id}>
                  {(entry) => (
                    <View style={{ flexDirection: "row", alignItems: "flex-start", gap: 8, minWidth: 0 }}>
                      <HarnessIcon entry={entry().id} displayName={entry().displayName} size={16} />
                      <View style={{ flex: 1, minWidth: 0, gap: 2 }}>
                        <Text style={labelStyle}>{entry().shortName}</Text>
                        <Text style={quietHintStyle}>{((entry()[hintField()]) ?? "").trim()}</Text>
                      </View>
                    </View>
                  )}
                </Each>
                <If when={hintEntries().length > 3}>
                  <View
                    testID="harness-catalog-toggle"
                    role="button"
                    accessibilityLabel={
                      catalogOpen()
                        ? "收起支持的分析工具列表"
                        : hintField() === "loginHint"
                          ? "查看支持的分析工具与登录方式"
                          : "查看支持的分析工具与安装方式"
                    }
                    accessibilityState={{ expanded: catalogOpen() }}
                    onPress={() => catalogOpen.set(!catalogOpen())}
                    hoverStyle={hoverWash}
                    focusVisibleStyle={focusRing}
                    style={{
                      alignSelf: "flex-start",
                      minHeight: 30,
                      paddingHorizontal: 8,
                      borderRadius: 6,
                      alignItems: "center",
                      justifyContent: "center",
                    }}
                  >
                    <Text style={{
                      fontFamily: tokens.sans, fontSize: 12.5, fontWeight: 500,
                      lineHeight: 18.75, color: tokens.inkSecondary,
                    }}>
                      {catalogOpen()
                        ? "收起"
                        : hintField() === "loginHint"
                          ? "查看支持的分析工具与登录方式"
                          : "查看支持的分析工具与安装方式"}
                    </Text>
                  </View>
                </If>
              </View>
            </View>
          </If>

          <If when={props.view.status === "ready"}>
            <View style={sectionStyle}>
              <Text style={labelStyle}>当前分析去向</Text>
              <View style={{ flexDirection: "row", alignItems: "center", gap: 8, minWidth: 0 }}>
                <HarnessIcon
                  entry={props.view.selector.selectedHarness}
                  displayName={props.view.activeHarness}
                  size={18}
                  testID="harness-dialog-icon"
                />
                <Text testID="rail-harness-active" style={[activeStyle, { flexShrink: 1, minWidth: 0 }]}>
                  {props.view.activeHarness ?? ""}
                </Text>
              </View>
              <Text testID="harness-dialog-brand" style={detailStyle}>{brandLine()}</Text>
              <Text testID="rail-model-active" style={activeModelStyle}>
                {props.view.activeModel ?? ""}
              </Text>
              <Text testID="harness-dialog-meta" style={detailStyle}>{metaLine()}</Text>
            </View>

            <If when={props.view.selector.harnesses.length > 1}>
              <View style={sectionStyle}>
                <ChoicePicker
                  testID="rail-harness-select"
                  label="分析工具"
                  stacked={stacked()}
                  value={props.view.selector.selectedHarness}
                  items={harnessItems()}
                  onChange={chooseHarness}
                />
              </View>
            </If>

            <If when={props.view.selector.models.length > 1}>
              <View style={sectionStyle}>
                <ModelPicker
                  testID="model-picker"
                  models={props.view.selector.models}
                  value={props.view.selector.selectedModel}
                  onChange={props.onChoose}
                />
              </View>
            </If>

            <If when={props.view.selector.harnesses.length <= 1 && props.view.selector.models.length <= 1}>
              <Text testID="dialog-single-collapsed" style={quietHintStyle}>
                仅探测到 1 个可用工具与模型，已自动收起选择器。
              </Text>
            </If>
          </If>

          <View testID="semantic-section" style={sectionStyle}>
            <Text style={labelStyle}>语义检索（可选）</Text>
            <Checkbox
              testID="semantic-toggle"
              checked={props.embedder.config().enabled}
              onChange={(event) => { void props.embedder.setEnabled(event.checked); }}
              accessibilityLabel="启用语义检索（默认关闭，仅由本机私有模块调用）"
              focusVisibleStyle={focusRing}
              hoverStyle={hoverWash}
              indicatorStyle={{
                width: 16,
                height: 16,
                borderRadius: 4,
                borderWidth: 1,
                borderColor: props.embedder.config().enabled ? tokens.accent : tokens.control,
                backgroundColor: props.embedder.config().enabled ? tokens.accent : tokens.paper,
                alignItems: "center",
                justifyContent: "center",
                flexShrink: 0,
              }}
              indicator={props.embedder.config().enabled
                ? <Text style={{ fontSize: 11, lineHeight: 14, color: tokens.paper }}>✓</Text>
                : undefined}
              style={{ flexDirection: "row", alignItems: "flex-start", gap: 8, minWidth: 0 }}
            >
              <Text style={{ flex: 1, minWidth: 0, fontFamily: tokens.sans, fontSize: 13, lineHeight: 20, color: tokens.ink }}>
                启用语义检索（默认关闭，仅由本机私有模块调用）
              </Text>
            </Checkbox>
            <Text style={quietHintStyle}>
              启用后，检索词与条目摘要仅发送至下方本机或私有地址，用于同义与跨语匹配；不可达时自动回退为关键词匹配。
            </Text>
            <Text style={labelStyle}>目标地址</Text>
            <View style={{ flexDirection: "row", flexWrap: "wrap", alignItems: "center", gap: 8 }}>
              <Input
                testID="semantic-endpoint-input"
                accessibilityLabel="目标地址"
                value={props.embedder.draft()}
                onChange={(event) => props.embedder.setDraft(event.value)}
                placeholder="127.0.0.1:11434/v1/embeddings"
                accessibilityState={{ invalid: !!props.embedder.error() }}
                focusVisibleStyle={focusRing}
                style={semanticInputStyle}
              />
              <View
                testID="semantic-probe"
                role="button"
                disabled={props.embedder.busy()}
                accessibilityLabel="检查连接"
                accessibilityState={{ disabled: props.embedder.busy() }}
                onPress={props.embedder.busy() ? undefined : () => { void props.embedder.checkConnection(); }}
                hoverStyle={props.embedder.busy() ? undefined : hoverWash}
                focusVisibleStyle={focusRing}
                style={[smallButton, { opacity: props.embedder.busy() ? 0.6 : 1 }]}
              >
                <Text style={smallButtonLabel}>检查连接</Text>
              </View>
            </View>
            <Text style={labelStyle}>模型</Text>
            <Input
              testID="semantic-model-input"
              accessibilityLabel="模型"
              value={props.embedder.model()}
              onChange={(event) => props.embedder.setModel(event.value)}
              placeholder="nomic-embed-text"
              accessibilityState={{ invalid: props.embedder.error() !== null }}
              focusVisibleStyle={focusRing}
              style={[semanticInputStyle, { flexBasis: "auto" }]}
            />
            <If when={props.embedder.error()}>
              {(message) => (
                <Text testID="semantic-error" accessibilityLiveRegion="polite" style={quietHintStyle}>
                  {message()}
                </Text>
              )}
            </If>
            <If when={semanticStatus()}>
              {(status) => (
                <View
                  testID="semantic-status"
                  role="status"
                  accessibilityLiveRegion="polite"
                  style={{
                    backgroundColor: status().green ? tokens.accentBed : tokens.panel,
                    borderWidth: 1,
                    borderColor: tokens.separator,
                    borderLeftWidth: 2,
                    borderLeftColor: status().green ? tokens.accent : tokens.inkLabel,
                    borderRadius: 8,
                    padding: 10,
                    gap: 8,
                  }}
                >
                  <Text style={{ fontFamily: tokens.sans, fontSize: 12.5, lineHeight: 18.75, color: tokens.ink }}>
                    {status().text}
                  </Text>
                  <If when={status().retry}>
                    <View style={{ flexDirection: "row", flexWrap: "wrap", alignItems: "center", gap: 8 }}>
                      <View
                        testID="semantic-retry"
                        role="button"
                        accessibilityLabel="重试连接"
                        onPress={() => { void props.embedder.retry(); }}
                        hoverStyle={hoverWash}
                        focusVisibleStyle={focusRing}
                        style={smallButton}
                      >
                        <Text style={smallButtonLabel}>重试连接</Text>
                      </View>
                      <If when={status().disable}>
                        <View
                          testID="semantic-disable"
                          role="button"
                          accessibilityLabel="暂时关闭"
                          onPress={() => { void props.embedder.disable(); }}
                          hoverStyle={hoverWash}
                          focusVisibleStyle={focusRing}
                          style={[smallButton, { borderWidth: 0, backgroundColor: "transparent" }]}
                        >
                          <Text style={[smallButtonLabel, { color: tokens.inkSecondary }]}>暂时关闭</Text>
                        </View>
                      </If>
                    </View>
                  </If>
                </View>
              )}
            </If>
          </View>

        </Scroll>

          <View
            style={{
              flexDirection: "row",
              justifyContent: "space-between",
              alignItems: "center",
              gap: 12,
              marginHorizontal: 20,
              paddingTop: 16,
              paddingBottom: 20,
              borderTopWidth: 1,
              borderTopColor: tokens.separator,
              backgroundColor: tokens.paper,
            }}
          >
            <View
              testID="rail-harness-refresh"
              role="button"
              accessibilityLabel="重新检测本机分析工具"
              onPress={props.onRefresh}
              hoverStyle={hoverWash}
              focusVisibleStyle={focusRing}
              style={smallButton}
            >
              <Text style={smallButtonLabel}>重新检测</Text>
            </View>
            <View
              testID="harness-dialog-close"
              role="button"
              onPress={() => props.onOpenChange(false)}
              hoverStyle={hoverWash}
              focusVisibleStyle={focusRing}
              style={[smallButton, { paddingHorizontal: 16, minHeight: 34 }]}
            >
              <Text style={[smallButtonLabel, { fontSize: 13.5, fontWeight: 500 }]}>关闭</Text>
            </View>
          </View>
        </View>
      </Dialog>
    </If>
  );
}

export default HarnessDialog;
