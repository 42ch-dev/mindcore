// Only this headless entry can choose a temporary authority, local input or scripted turn.
import { host as events, mount, Storage, Text } from "nsh";
import type { FrameView, TurnRequestView } from "agents-hub";
import { MindWindow } from "../MindWindow";
import { DESTINATION, scriptedHost, shapeOf } from "../analysis/scripted.fixture";
import { previewFolder } from "../intake/preview";
import {
  DestinationChanged,
  HubRefusal,
  HubSession,
  type RawSession,
} from "../reasoning/hub";
import { createSession, type UseClient } from "./minds";
import { A, B, answer } from "./station.fixture";
import type { WindowHost } from "./windowFlow";

async function start() {
  const root = await Storage.getItem("authorityRoot");
  if (!root || !/^\.nsh\/mind-viewer-test-\d+-[0-9a-f-]{36}$/.test(root)) {
    mount(() => <Text testID="missing-test-root">缺少测试目录</Text>);
    return;
  }
  const scenario = await Storage.getItem("scenario");
  const session = createSession(root);
  const sent: { head: string; note: string | null }[] = [];
  const midRun = scenario === "blocked-change" || scenario === "blocked-unknown";
  const finalCheck = scenario === "state-error" || scenario === "state-timeout" || scenario === "write-error";
  const commands: string[] = [];
  // The authority permits one owner per process, including during a pending host call.
  events.on<string>("read-station", async (key) => {
    const snapshot = await session(async (client) => {
      const info = (await client.listMinds()).find((mind) => mind.displayName === "白湖科考站");
      if (!info) throw new Error("Missing station");
      const handle = await client.openMind(info.id);
      try {
        const runs = await handle.listIngestRuns();
        const status = runs.length ? await handle.ingestStatus(runs[0].runId) : null;
        return { production: info.production, runs, documents: status?.documents, settled: status?.settledDocuments, sent, commands };
      } finally {
        handle.close();
      }
    });
    await Storage.setItem(key, JSON.stringify(snapshot));
  });
  let refuseNextRead = false;
  let firstRead = scenario === "load-refusal";
  let starts = 0;
  let discoveries = 0;
  const moved = { ...DESTINATION, baseUrl: "https://first.invalid/new-private-path" };
  const latest = { ...DESTINATION, baseUrl: "https://second.invalid/latest-private-path?token=synthetic" };
  const release = Promise.withResolvers<void>();
  events.on("release-start", () => release.resolve());
  const useClient: UseClient = (work) => session(async (client) => {
    if (refuseNextRead) {
      refuseNextRead = false;
      await client.getMind("missing-progress-owner");
    }
    const result = await work(client);
    if (firstRead) {
      firstRead = false;
      refuseNextRead = true;
    }
    return result;
  });
  const host: WindowHost = {
    async pick(source, identify) {
      // The native picker is exercised separately. Both inputs here use the real local preview.
      const docs = midRun || finalCheck || scenario === "interrupt" || scenario === "final-refusal" || scenario === "close-refusal"
        ? [A, B] : [source === "folder" ? A : B];
      if (scenario === "delayed-fresh" && starts >= 2) {
        docs[0] = { path: "雪线记录.md", bytes: "十一月，北坡雪线降至营地。" };
      }
      const entries = docs.map(({ bytes, path }) => ({ path, data: new TextEncoder().encode(bytes) }));
      return previewFolder({
        async list() {
          return { truncated: false, entries: entries.map(({ path, data }) => ({
            name: path, path, kind: "file", bytes: data.length, reason: null,
          })) };
        },
        async read(name) {
          const entry = entries.find((entry) => entry.path === name);
          if (!entry) throw new Error("Unknown fixture file");
          return { name, bytes: entry.data };
        },
        close() { entries.length = 0; },
      }, identify);
    },
    async discover() {
      discoveries++;
      if (scenario === "unknown" || (scenario === "lost" && discoveries > 1)) return null;
      if (scenario === "discovery-drift" && discoveries > 1) return discoveries === 2 ? moved : latest;
      if (scenario === "drift" && discoveries > 2) return moved;
      if (scenario === "blocked-change" && discoveries > 2) return latest;
      if (scenario === "overlap-change" && discoveries > 2) return moved;
      return DESTINATION;
    },
    async start(target) {
      if (scenario === "discovery-drift" && target.baseUrl !== latest.baseUrl) {
        throw new Error("The latest discovery must win");
      }
      starts++;
      const first = starts === 1;
      if (scenario === "delayed" || (scenario === "delayed-fresh" && starts === 3)) await release.promise;
      if (first && (scenario === "overlap-failure" || scenario === "overlap-change")) {
        await release.promise;
        if (scenario === "overlap-change") throw new DestinationChanged("DESTINATION_CHANGED", "A moved");
        throw new Error("A did not start");
      }
      if ((scenario === "start-refusal" && first) || (scenario === "delayed-fresh" && starts === 3)) {
        throw new Error("The host could not start");
      }
      const worker = scriptedHost({
        prepared: () => scenario === "drift" ? moved : target,
        answer(frame) {
          const shape = shapeOf(frame);
          const payload = JSON.parse(frame.payload);
          if (shape === "access") {
            if (midRun && first && payload.document_head.includes("备忘")) {
              return scenario === "blocked-change"
                ? new DestinationChanged("DESTINATION_CHANGED", "Changed before write")
                : new HubRefusal("PRELUDE_MODEL_LIST_NOT_PINNED", "The replacement is ambiguous");
            }
            sent.push({ head: payload.document_head, note: payload.source_note ?? null });
            if (midRun) return '{"access":"none","anchors":[],"date_quote":null}';
          }
          if (midRun) return shape === "judgments" ? '{"judgments":[]}' : '{"decisions":[]}';
          const role = shape === "access" ? "access" : shape === "claims" ? "extractor" :
            shape === "judgments" ? "synthesis" : "reviewer";
          const judge = scenario !== "overlap-change" && scenario !== "overlap-failure";
          const reply = answer({ role, payload: frame.payload, documentId: payload.claims ? "document" : null }, judge);
          return JSON.stringify(reply.value);
        },
      });
      // Exercise hub refusal, streaming and reclaim handling on the second document only.
      let rpc: HubSession | undefined;
      return {
        prepare: () => worker.prepare(),
        prompt(frame, id, onWritten) {
          if (!first || !(finalCheck || scenario === "interrupt" || scenario === "final-refusal" ||
              scenario === "close-refusal") || shapeOf(frame) !== "access" ||
              !JSON.parse(frame.payload).document_head.includes("备忘")) return worker.prompt(frame, id);
          const payload = JSON.parse(frame.payload);
          let onFrame: ((frame: FrameView) => void) | null | undefined;
          const raw: RawSession = {
            async turn(_request: TurnRequestView) {
              if (scenario === "state-error" || scenario === "state-timeout") {
                commands.push("get_state");
                throw new Error(scenario === "state-error" ? "get_state failed" : "the frame timed out");
              }
              commands.push("get_state");
              commands.push("prompt");
              if (scenario === "write-error") throw new Error("private-write-error");
              sent.push({ head: payload.document_head, note: payload.source_note ?? null });
              onFrame?.({ kind: "status", seq: 1, message: "running" });
              throw new Error("the prompt did not answer");
            },
            async cancel() {},
            async close() {
              return {
                reason: "shutdown", leaderExit: "gone", treeExit: "gone", survivors: 0,
                abort: "not_requested", cleanup: "done", escalatedToKill: false, class: "reclaimed",
              };
            },
          };
          const streaming: RawSession = {
            turn: (request, frameListener) => {
              onFrame = frameListener;
              return raw.turn(request);
            },
            cancel: () => raw.cancel(),
            close: () => raw.close(),
          };
          rpc = new HubSession(streaming, "pure_reasoning");
          return rpc.turn(
            { prompt: frame.payload, outputSchema: frame.outputSchema, consent: target },
            undefined,
            onWritten,
          ).then((result) => ({
            text: result.text,
            delivery: result.delivery,
            stopReason: result.stopReason,
            frames: result.frames,
          }));
        },
        async close() {
          await rpc?.close();
          worker.close();
          if (first && scenario === "final-refusal") refuseNextRead = true;
          if (first && scenario === "close-refusal") throw new Error("The host failed after dispatch");
        },
      };
    },
  };
  mount(() => <MindWindow useClient={useClient} host={host} />);
}

void start();
