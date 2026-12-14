// The headless test's mount for the reading column: the real `Families` over a synthetic authority
// the test names through the app's own storage, and a switch the test drives to another Mind.
// Test-only: no product module imports this file.
import { mount, signal, Storage, Text, View } from "nsh";
import type { MindcoreClient } from "mindcore";
import { createSession, openClient } from "./minds";
import { attachReader } from "./reading";
import type { FamilyKind } from "./reading";
import { Families } from "../ui/Families";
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
}

function FixturePage() {
  const current = signal<Fixture | null>(null);
  const next = signal<Fixture | null>(null);
  const failed = signal(false);
  const client = signal<MindcoreClient | null>(null);
  const family = signal<FamilyKind>("memory");
  const revision = signal(0);
  void read();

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
      if (file.shared === true) client.set(await openClient(root));
      else attachReader(createSession(root));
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
      <If when={client()}>
        <View style={{ flexDirection: "row", gap: 16 }}>
          <View testID="fixture-cognition" role="button" onPress={() => family.set("cognition")}>
            <Text>看判断</Text>
          </View>
          <View testID="fixture-refresh" role="button" onPress={() => revision.update((n) => n + 1)}>
            <Text>刷新</Text>
          </View>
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

mount(FixturePage);
