// Test-only mount for HarnessDialog: the real dialog above a sheet Dialog and the real
// RailHarness trigger, sharing one selection signal. No product module imports this.
import { computed, host, mount, signal, Text, View } from "nsh";
import { Dialog } from "nsh/base";
import type { ConsentChoice } from "./consent";
import { harnessViewOf } from "./harness";
import { createEmbedderStore } from "./embedder";
import { HarnessDialog } from "../ui/HarnessDialog";
import { RailHarness } from "../ui/HarnessStatus";
import { focusRing, hoverWash, tokens } from "../ui/Window";

const labelStyle = {
  fontFamily: tokens.sans,
  fontSize: 12.5,
  fontWeight: 600,
  lineHeight: 18.75,
  color: tokens.inkLabel,
} as const;

const activeStyle = {
  fontFamily: tokens.sans,
  fontSize: 14,
  fontWeight: 600,
  lineHeight: 20,
  color: tokens.ink,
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

function HarnessDialogFixture() {
  const embedder = createEmbedderStore();
  void embedder.load();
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
        embedder={embedder}
      />
    </View>
  );
}

mount(HarnessDialogFixture);
