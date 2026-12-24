// The one reusable 分析工具与模型 settings dialog: mounted once by MindWindow and
// opened by the Rail trigger, ImportSheet/Consent 更改分析工具, or onboarding 设置.
// Selection delegates to the shared onChoose so the dialog, Rail and consent sentence sync live.
import { computed, host, mount, Scroll, signal, Text, View, windowSize } from "nsh";
import { Dialog } from "nsh/base";
import type { ConsentChoice } from "../state/consent";
import { HARNESS_AUTH_MISSING, harnessViewOf, type HarnessView } from "../state/harness";
import { ChoicePicker } from "./ChoicePicker";
import { ModelPicker } from "./ModelPicker";
import { RailHarness } from "./HarnessStatus";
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

export interface HarnessDialogProps {
  view: HarnessView;
  open: boolean;
  onOpenChange: (open: boolean) => void;
  onChoose: (key: string) => void;
  onRefresh: () => void;
}

export function HarnessDialog(props: HarnessDialogProps) {
  const stacked = useStackedLayout();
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
        <Scroll
          style={{ maxHeight: Math.max(240, windowSize().height - 48) }}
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
            </View>
          </If>

          <If when={props.view.status === "ready"}>
            <View style={sectionStyle}>
              <Text style={labelStyle}>当前分析去向</Text>
              <Text testID="rail-harness-active" style={activeStyle}>
                {props.view.activeHarness ?? ""}
              </Text>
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

          <View
            style={{
              flexDirection: "row",
              justifyContent: "space-between",
              alignItems: "center",
              gap: 12,
              paddingTop: 16,
              borderTopWidth: 1,
              borderTopColor: tokens.separator,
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
        </Scroll>
      </Dialog>
    </If>
  );
}

export default HarnessDialog;

// Test entry hook (same pattern as ModelPicker): mounts the real HarnessDialog above a
// sheet Dialog and the real RailHarness trigger, all sharing one selection signal.
function HarnessDialogFixture() {
  const choices = (host.params.choices ?? []) as unknown as ConsentChoice[];
  const failure = typeof host.params.failure === "string" ? host.params.failure : null;
  const initialKey = typeof host.params.initialKey === "string" ? host.params.initialKey : null;
  const selectedKey = signal<string | null>(initialKey);
  const dialogOpen = signal(false);
  const sheetOpen = signal(true);
  const view = computed(() =>
    harnessViewOf(false, { choices, failure }, selectedKey()),
  );
  const activeLabel = computed(() =>
    [view().activeHarness, view().activeModel].filter(Boolean).join(" · ") || "none",
  );
  return (
    <View style={{ flex: 1, padding: 12, backgroundColor: tokens.paper }}>
      <Text testID="fixture-active-target" style={labelStyle}>{activeLabel()}</Text>
      <View style={{ width: 200 }}>
        <RailHarness
          view={view()}
          open={dialogOpen()}
          onOpenChange={(open) => dialogOpen.set(open)}
        />
      </View>
      <If when={sheetOpen()}>
        <Dialog
          testID="fixture-import-sheet"
          open={true}
          animation="none"
          onCancel={() => sheetOpen.set(false)}
          accessibilityLabel="测试 ImportSheet"
          backdropStyle={{ backgroundColor: tokens.inkOverlay }}
          style={{ width: "100%", maxWidth: 560, padding: 20, borderRadius: 12, backgroundColor: tokens.paper }}
        >
          <View style={{ gap: 12 }}>
            <Text testID="fixture-sheet-marker" style={activeStyle}>ImportSheet</Text>
            <View
              testID="fixture-sheet-open-harness"
              role="button"
              onPress={() => dialogOpen.set(true)}
              hoverStyle={hoverWash}
              focusVisibleStyle={focusRing}
              style={smallButton}
            >
              <Text style={smallButtonLabel}>更改分析工具</Text>
            </View>
          </View>
        </Dialog>
      </If>
      <HarnessDialog
        view={view()}
        open={dialogOpen()}
        onOpenChange={(open) => dialogOpen.set(open)}
        onChoose={(key) => selectedKey.set(key)}
        onRefresh={() => {}}
      />
    </View>
  );
}

if (host.params.harnessDialogFixture === true) {
  mount(HarnessDialogFixture);
}
