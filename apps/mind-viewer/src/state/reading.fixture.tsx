// The headless test's mount for the reading column: the real `Families` over a synthetic authority
// the test names through the app's own storage, and a switch the test drives to another Mind.
// Test-only: no product module imports this file.
import { host, mount, signal, Storage, Text, View } from "nsh";
import type { MindcoreClient } from "mindcore";
import { createSession, openClient } from "./minds";
import { attachReader } from "./reading";
import type { FamilyKind, ReadingItem } from "./reading";
import { createEmbedderStore } from "./embedder";
import { harnessViewOf } from "./harness";
import type { ContextBudgetPreset, ContextPreviewView } from "./workbench";
import { Families } from "../ui/Families";
import { Item } from "../ui/Item";
import { ContextPreview } from "../ui/ContextPreview";
import { ConnectDialog } from "../ui/ConnectDialog";
import { HarnessDialog } from "../ui/HarnessDialog";
import { focusRing, tokens } from "../ui/Window";

/** The key the test writes this mount's fixture under. */
const FIXTURE_KEY = "readingFixture";

interface Fixture {
  mindId: string;
  name: string;
  latestRunId: string | null;
  runs: number;
}

interface FixtureFile {
  current: Fixture;
  /** A second Mind the switch moves to, when the test asks for it. */
  next?: Fixture;
  /** Holds one client for the app's lifetime, as an analysis would, and reads through it. */
  shared?: boolean;
  /** Counts kernel withdrawn reads on the shared client so tests can prove tab-scoped loading. */
  trackWithdrawn?: boolean;
}

function FixturePage() {
  const current = signal<Fixture | null>(null);
  const next = signal<Fixture | null>(null);
  const failed = signal(false);
  const client = signal<MindcoreClient | null>(null);
  const family = signal<FamilyKind>("memory");
  const revision = signal(0);
  const knowledgeWithdrawnCalls = signal(0);
  const memoryWithdrawnCalls = signal(0);
  const withdrawnFailure = signal<string | null>(
    typeof host.params.withdrawnFailure === "string" ? host.params.withdrawnFailure : null,
  );
  void read();

  function countingClient(target: MindcoreClient): MindcoreClient {
    return new Proxy(target, {
      get(obj, prop, receiver) {
        if (prop === "openMind") {
          return async (mindId: string) => {
            const handle = await target.openMind(mindId);
            return new Proxy(handle, {
              get(hObj, hProp, hReceiver) {
                if (hProp === "listRetiredKnowledge") {
                  return (limit: number, cursor: string | null) => {
                    knowledgeWithdrawnCalls.update((n) => n + 1);
                    if (withdrawnFailure() === "knowledge") {
                      return Promise.reject(new Error("synthetic withdrawn knowledge read failure"));
                    }
                    const method = Reflect.get(hObj, hProp, hObj) as (limit: number, cursor: string | null) => unknown;
                    return method.call(hObj, limit, cursor);
                  };
                }
                if (hProp === "recordsList") {
                  return (input: { includeTombstoned?: boolean } | undefined) => {
                    if (input?.includeTombstoned === true) {
                      memoryWithdrawnCalls.update((n) => n + 1);
                      const mode = withdrawnFailure();
                      if (mode === "memory") {
                        return Promise.reject(new Error("synthetic withdrawn memory read failure"));
                      }
                      if (mode === "memory-restricted") {
                        const error = new Error("forbidden") as Error & { code: string };
                        error.code = "NOT_AUTHORIZED";
                        return Promise.reject(error);
                      }
                    }
                    const method = Reflect.get(hObj, hProp, hObj) as (arg: unknown) => unknown;
                    return method.call(hObj, input);
                  };
                }
                const value = Reflect.get(hObj, hProp, hReceiver);
                return typeof value === "function" ? value.bind(hObj) : value;
              },
            });
          };
        }
        const value = Reflect.get(obj, prop, receiver);
        return typeof value === "function" ? value.bind(obj) : value;
      },
    });
  }

  async function read() {
    try {
      const raw = await Storage.getItem(FIXTURE_KEY);
      if (raw === null) {
        throw new Error("the fixture named no Mind");
      }
      const file = JSON.parse(raw) as FixtureFile;
      const root = await Storage.getItem("authorityRoot");
      if (!root || (!/^\.nsh\/mind-viewer-test-\d+-[0-9a-f-]{36}$/.test(root) && root !== "nsh.json/authority")) {
        throw new Error("Missing reading fixture root");
      }
      if (file.shared === true || file.trackWithdrawn === true) {
        const opened = await openClient(root);
        client.set(file.trackWithdrawn === true ? countingClient(opened) : opened);
      } else attachReader(createSession(root));
      current.set(file.current);
      if (file.next) {
        next.set(file.next);
      }
    } catch {
      failed.set(true);
    }
  }

  async function closeReader() {
    current.set(null);
    await client()?.close();
    client.set(null);
  }

  function advance() {
    const following = next();
    if (following !== null) {
      current.set(following);
      next.set(null);
    }
  }

  return (
    <View
      style={{
        flex: 1,
        backgroundColor: tokens.paper,
        paddingHorizontal: 24,
        paddingTop: 18,
        paddingBottom: 24,
        gap: 12,
      }}
    >
      <If when={failed()}>
        <Text testID="fixture-failed">reading fixture</Text>
      </If>
      <Text testID="withdrawn-knowledge-calls">{String(knowledgeWithdrawnCalls())}</Text>
      <Text testID="withdrawn-memory-calls">{String(memoryWithdrawnCalls())}</Text>
      <If when={client()}>
        <View style={{ flexDirection: "row", gap: 16 }}>
          <View testID="fixture-cognition" role="button" onPress={() => family.set("cognition")}>
            <Text>看判断</Text>
          </View>
          <View testID="fixture-refresh" role="button" onPress={() => revision.update((n) => n + 1)}>
            <Text>刷新</Text>
          </View>
          <If when={withdrawnFailure() !== null}>
            <View testID="fixture-recover-withdrawn" role="button" onPress={() => withdrawnFailure.set(null)}>
              <Text>恢复撤回读取</Text>
            </View>
          </If>
          <View testID="fixture-close" role="button" onPress={closeReader}>
            <Text>关闭</Text>
          </View>
        </View>
      </If>
      <If when={next()}>
        <View
          testID="fixture-next"
          role="button"
          onPress={advance}
          focusVisibleStyle={focusRing}
          style={{ alignSelf: "flex-start", paddingHorizontal: 8, paddingVertical: 4 }}
        >
          <Text style={{ fontFamily: tokens.sans, fontSize: 13.5, color: tokens.inkSecondary }}>
            切换
          </Text>
        </View>
      </If>
      <If when={current()}>
        {(fixture) => (
          <Families
            mindId={fixture().mindId}
            name={fixture().name}
            latestRunId={fixture().latestRunId}
            runs={fixture().runs}
            client={client()}
            family={family}
            revision={revision()}
          />
        )}
      </If>
    </View>
  );
}

function ContextPreviewFixture() {
  const scenario = typeof host.params.scenario === "string" ? host.params.scenario : "keyword";
  const preset = signal<ContextBudgetPreset>("compact");
  const settingsOpen = signal(false);
  const embedder = createEmbedderStore();
  void embedder.load();
  const empty = scenario === "empty";
  const reindexed: "done" | "failed" | "skipped" =
    host.params.reindexed === "done" || host.params.reindexed === "failed" || host.params.reindexed === "skipped"
      ? host.params.reindexed
      : "skipped";
  const preview: ContextPreviewView = {
    preset: "compact",
    hardConstraints: empty
      ? []
      : [{ key: "rule:one", text: "先保护现场，再触碰设备。", source: "rule", path: null, date: null }],
    cognition: empty
      ? []
      : [{ key: "cog:one", text: "当前判断：夜间双人轮守。", source: "cognition", path: null, date: "10 月 22 日" }],
    budgetedHits: empty
      ? []
      : [
          {
            key: "memory:one", text: "北坡补给已盘点。", source: "memory",
            path: "logs/supply.md", date: "10 月 22 日", manual: true,
          },
          {
            key: "knowledge:one", text: "十月雪线有所下降。", source: "knowledge",
            path: "docs/snow.md", date: "10 月 20 日",
          },
        ],
    truncated: !empty,
    empty,
    retrieval: scenario === "hybrid"
      ? {
          mode: "hybrid",
          enabled: true,
          fallback: false,
          fallbackReason: null,
          endpoint: typeof host.params.endpoint === "string" ? host.params.endpoint : "http://127.0.0.1:11434/v1/embeddings",
          readiness: { lexical: "served", vector: "served", truncated: 0 },
          reindexed,
        }
      : scenario === "fallback"
        ? {
            mode: "keyword",
            enabled: true,
            fallback: true,
            fallbackReason: "unreachable",
            endpoint: "http://127.0.0.1:1/v1/embeddings",
            readiness: { lexical: "served", vector: "unavailable", truncated: 0 },
            reindexed,
          }
        : scenario === "vector-fallback"
          ? {
              mode: "keyword",
              enabled: true,
              fallback: true,
              fallbackReason: "vector-unavailable",
              endpoint: "http://127.0.0.1:11434/v1/embeddings",
              readiness: { lexical: "served", vector: "unavailable", truncated: 0 },
              reindexed,
            }
          : scenario === "enabled-empty"
            ? {
                mode: "keyword",
                enabled: true,
                fallback: false,
                fallbackReason: null,
                endpoint: "http://127.0.0.1:11434/v1/embeddings",
                readiness: { lexical: "served", vector: "unavailable", truncated: 0 },
                reindexed,
              }
            : {
                mode: "keyword",
                enabled: false,
                fallback: false,
                fallbackReason: null,
                endpoint: null,
                readiness: { lexical: "served", vector: "unavailable", truncated: 0 },
                reindexed,
              },
  };
  return (
    <View style={{ flex: 1, backgroundColor: tokens.paper, padding: 16, gap: 12 }}>
      <ContextPreview
        preset={preset()}
        onPresetChange={(next) => preset.set(next)}
        onClose={() => {}}
        loading={false}
        failed={false}
        preview={preview}
        onOpenSemanticSettings={() => settingsOpen.set(true)}
      />
      <HarnessDialog
        view={harnessViewOf(false, { choices: [] }, null)}
        open={settingsOpen()}
        onOpenChange={(open) => settingsOpen.set(open)}
        onChoose={() => {}}
        onRefresh={() => {}}
        embedder={embedder}
      />
    </View>
  );
}

function ConnectCopyFixture(props: { ok: boolean }) {
  const copied = signal("");
  return (
    <View style={{ flex: 1 }}>
      <ConnectDialog
        open={true}
        mindId="mind_fixture"
        mindName="白湖科考站"
        authorityRoot="/tmp/mind root"
        onOpenChange={() => {}}
        writeClipboard={props.ok
          ? async (text: string) => { copied.set(text); return "written"; }
          : async () => { throw new Error("clipboard unavailable"); }}
      />
      <Text testID="fixture-copied-text">{copied()}</Text>
    </View>
  );
}

function ItemHistoryFixture() {
  const epoch = signal(0);
  const calls = signal(0);
  const deferreds: { promise: Promise<{ nodes: unknown[] }>; resolve: (value: { nodes: unknown[] }) => void }[] = [];
  host.on<{ index: number; summary: string }>("resolve-history", ({ index, summary }) => {
    deferreds[index]?.resolve({
      nodes: [{ entryId: `ke_prior_${index}`, entry: { body: { summary }, sourceAnchor: null, evidence: [] } }],
    });
  });
  // Synthetic MindHandle surface for loadKnowledgeHistory with test-resolved chain promises.
  const historyClient = {
    openMind: async () => ({
      knowledgeHistory: () => {
        const pending = Promise.withResolvers<{ nodes: unknown[] }>();
        deferreds.push(pending);
        calls.update((n) => n + 1);
        return pending.promise;
      },
      close: () => {},
    }),
  } as unknown as MindcoreClient;
  const item: ReadingItem = {
    id: "ke_live",
    text: "当前知识条目。",
    date: null,
    path: null,
    evidence: [],
    tag: null,
    prior: null,
    revision: 1,
    entryType: "fact",
    canonicalName: "record",
  };
  return (
    <View style={{ flex: 1, backgroundColor: tokens.paper, padding: 16, gap: 12 }}>
      <Text testID="history-calls">{String(calls())}</Text>
      <View testID="history-bump" role="button" onPress={() => epoch.update((n) => n + 1)}>
        <Text>刷新历史纪元</Text>
      </View>
      <Item kind="knowledge" index={0} item={item} mindId="mind_history" client={historyClient} historyEpoch={epoch()} />
    </View>
  );
}

mount(() => (
  host.params.mode === "context-preview"
    ? <ContextPreviewFixture />
    : host.params.mode === "connect-copy"
      ? <ConnectCopyFixture ok={host.params.copyMode !== "fail"} />
      : host.params.mode === "item-history"
        ? <ItemHistoryFixture />
        : <FixturePage />
));
