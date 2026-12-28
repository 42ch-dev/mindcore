// Test-only mount for ModelPicker: opened directly by `nsh/test`'s `open()` with
// `host.params` (`models`, `initialKey`, `narrow`, `stacked`). No product module imports this.
import { computed, host, mount, signal, Text, View } from "nsh";
import { Dialog } from "nsh/base";
import type { SelectorModel } from "./consent";
import { ModelPicker } from "../ui/ModelPicker";
import { tokens } from "../ui/Window";

function ModelPickerTestEntry() {
  const models = (host.params.models ?? []) as unknown as SelectorModel[];
  const selected = signal<string | null>(
    typeof host.params.initialKey === "string" ? host.params.initialKey : null,
  );
  const dialogOpen = signal(true);
  const activeLabel = computed(() => models.find((m) => m.key === selected())?.label ?? "");
  return (
    <View style={{ flex: 1, justifyContent: "center", padding: 12, backgroundColor: tokens.paper }}>
      <Text testID="fixture-active-label" style={{ fontFamily: tokens.sans, fontSize: 12, color: tokens.inkLabel }}>
        {activeLabel()}
      </Text>
      <If when={dialogOpen()}>
        <Dialog
          testID="fixture-dialog"
          open={true}
          animation="none"
          onCancel={() => dialogOpen.set(false)}
          accessibilityLabel="测试弹窗"
          style={{ width: "100%", maxWidth: 480, padding: 16, backgroundColor: tokens.paper }}
        >
          <View style={{ width: "100%", gap: 12 }}>
            <View
              testID="fixture-outside"
              role="button"
              onPress={() => {}}
              style={{ padding: 6, alignSelf: "flex-start", backgroundColor: tokens.rail, borderRadius: 6 }}
            >
              <Text style={{ fontFamily: tokens.sans, fontSize: 12, color: tokens.ink }}>弹窗外区域</Text>
            </View>
            <ModelPicker
              testID="mp"
              models={models}
              value={selected()}
              onChange={(key) => selected.set(key)}
              narrow={typeof host.params.narrow === "boolean" ? host.params.narrow : undefined}
              stacked={typeof host.params.stacked === "boolean" ? host.params.stacked : undefined}
            />
          </View>
        </Dialog>
      </If>
    </View>
  );
}

mount(ModelPickerTestEntry);
