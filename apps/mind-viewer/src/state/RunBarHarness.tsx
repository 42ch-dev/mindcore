// Test entry only. The test passes the projection read from its own synthetic authority.
import { host, mount, signal, Storage, Text, View } from "nsh";
import { RunBar } from "../ui/RunBar";
import type { RunBarAction, RunBarModel } from "./run";

const model = signal<RunBarModel | null>(null);
const pressed = signal<RunBarAction | null>(null);

function Harness() {
  host.on<RunBarModel>("progress", model.set);
  return (
    <View style={{ flex: 1, paddingHorizontal: 20 }}>
      <If when={model()}>
        {(current) => (
          <RunBar
            model={current()}
            onContinue={() => pressed.set("continue")}
            onRetry={() => pressed.set("retry")}
            onJudge={() => pressed.set("judge")}
            onClose={() => pressed.set("close")}
          />
        )}
      </If>
      <Text testID="pressed">{pressed()}</Text>
    </View>
  );
}

void Storage.getItem("model").then((value) => {
  if (value === null) throw new Error("missing run bar input");
  model.set(JSON.parse(value));
});
mount(Harness);
