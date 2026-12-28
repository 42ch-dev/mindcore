// Optional semantic retrieval settings: normalization, default-off persistence, corrupt
// Storage fallback, disabled/invalid calls and the shared store's validation and status.
import { expect, test } from "nsh/test";
import { Storage } from "nsh";
import {
  DEFAULT_EMBEDDER_ENDPOINT,
  DEFAULT_EMBEDDER_MODEL,
  EMBEDDER_ENDPOINT_REQUIRED,
  EMBEDDER_MODEL_REQUIRED,
  EMBEDDER_STORAGE_KEY,
  attachEmbedder,
  createEmbedderStore,
  embedQuery,
  embedderConfigProblem,
  loadEmbedderConfig,
  normalizeEmbedderEndpoint,
  probeEmbedder,
  saveEmbedderConfig,
} from "./embedder";

test("normalizeEmbedderEndpoint trims, adds http:// only when no scheme and keeps explicit schemes", () => {
  expect(normalizeEmbedderEndpoint("  127.0.0.1:11434/v1/embeddings  ")).toBe(
    "http://127.0.0.1:11434/v1/embeddings",
  );
  expect(normalizeEmbedderEndpoint("https://embed.example/v1/embeddings")).toBe(
    "https://embed.example/v1/embeddings",
  );
  expect(normalizeEmbedderEndpoint("http://localhost:8080/e")).toBe("http://localhost:8080/e");
  // Other schemes are left for the private Rust module to reject.
  expect(normalizeEmbedderEndpoint("ftp://example/e")).toBe("ftp://example/e");
  expect(normalizeEmbedderEndpoint("   ")).toBe("");
});

test("embedderConfigProblem requires a non-empty endpoint and model", () => {
  expect(embedderConfigProblem({ enabled: false, endpoint: "   ", model: DEFAULT_EMBEDDER_MODEL })).toBe(EMBEDDER_ENDPOINT_REQUIRED);
  expect(embedderConfigProblem({ enabled: true, endpoint: "", model: DEFAULT_EMBEDDER_MODEL })).toBe(EMBEDDER_ENDPOINT_REQUIRED);
  expect(embedderConfigProblem({ enabled: false, endpoint: DEFAULT_EMBEDDER_ENDPOINT, model: "   " })).toBe(EMBEDDER_MODEL_REQUIRED);
  expect(embedderConfigProblem({ enabled: true, endpoint: DEFAULT_EMBEDDER_ENDPOINT, model: "" })).toBe(EMBEDDER_MODEL_REQUIRED);
  expect(embedderConfigProblem({ enabled: false, endpoint: DEFAULT_EMBEDDER_ENDPOINT, model: DEFAULT_EMBEDDER_MODEL })).toBeNull();
});

test("loadEmbedderConfig defaults off and falls back on missing or corrupt Storage", async () => {
  await Storage.removeItem(EMBEDDER_STORAGE_KEY);
  expect(await loadEmbedderConfig()).toEqual({
    enabled: false,
    endpoint: DEFAULT_EMBEDDER_ENDPOINT,
    model: DEFAULT_EMBEDDER_MODEL,
  });

  await saveEmbedderConfig({ enabled: true, endpoint: "https://embed.example/v1/embeddings", model: "bge-m3" });
  expect(await loadEmbedderConfig()).toEqual({
    enabled: true,
    endpoint: "https://embed.example/v1/embeddings",
    model: "bge-m3",
  });

  // A legacy persisted config without `model` fills the default model.
  await Storage.setItem(
    EMBEDDER_STORAGE_KEY,
    JSON.stringify({ enabled: true, endpoint: "https://legacy.example/v1/embeddings" }),
  );
  expect(await loadEmbedderConfig()).toEqual({
    enabled: true,
    endpoint: "https://legacy.example/v1/embeddings",
    model: DEFAULT_EMBEDDER_MODEL,
  });

  await Storage.setItem(EMBEDDER_STORAGE_KEY, "{not json");
  expect(await loadEmbedderConfig()).toEqual({
    enabled: false,
    endpoint: DEFAULT_EMBEDDER_ENDPOINT,
    model: DEFAULT_EMBEDDER_MODEL,
  });

  await Storage.setItem(EMBEDDER_STORAGE_KEY, JSON.stringify({ enabled: "yes", endpoint: 3 }));
  expect(await loadEmbedderConfig()).toEqual({
    enabled: false,
    endpoint: DEFAULT_EMBEDDER_ENDPOINT,
    model: DEFAULT_EMBEDDER_MODEL,
  });

  await Storage.setItem(EMBEDDER_STORAGE_KEY, JSON.stringify({ enabled: false, endpoint: "http://127.0.0.1/e", model: 3 }));
  expect(await loadEmbedderConfig()).toEqual({
    enabled: false,
    endpoint: DEFAULT_EMBEDDER_ENDPOINT,
    model: DEFAULT_EMBEDDER_MODEL,
  });

  await Storage.removeItem(EMBEDDER_STORAGE_KEY);
});

test("probeEmbedder and embedQuery degrade to false and null without throwing", async () => {
  const good = { enabled: true, endpoint: DEFAULT_EMBEDDER_ENDPOINT, model: DEFAULT_EMBEDDER_MODEL };
  // Disabled retrieval never reaches the module, even for an otherwise valid call.
  expect(await embedQuery({ ...good, enabled: false, endpoint: "http://127.0.0.1:9/v1/embeddings" }, "查询")).toBeNull();
  // Empty endpoint, model or text never reaches the module.
  expect(await embedQuery({ ...good, endpoint: "   " }, "查询")).toBeNull();
  expect(await embedQuery({ ...good, model: "   " }, "查询")).toBeNull();
  expect(await embedQuery(good, "   ")).toBeNull();
  // An invalid scheme is refused by the module without any network call.
  expect(await probeEmbedder({ ...good, endpoint: "ftp://127.0.0.1/e" })).toBe(false);
  expect(await embedQuery({ ...good, endpoint: "ftp://127.0.0.1/e" }, "查询")).toBeNull();
  expect(await probeEmbedder({ ...good, endpoint: "   " })).toBe(false);
  expect(await probeEmbedder({ ...good, model: "" })).toBe(false);
  // Attachment catches failures from the native module and never throws.
  expect(() =>
    attachEmbedder({} as never, { enabled: false, endpoint: "", model: "" }),
  ).not.toThrow();
});

test("createEmbedderStore validates endpoint and model, probes unreachable once and toggles off cleanly", async () => {
  await Storage.removeItem(EMBEDDER_STORAGE_KEY);
  let embedCalls = 0;
  let reachable = false;
  const store = createEmbedderStore({
    probe: async () => reachable,
    embed: async () => {
      embedCalls++;
      return { vector: [1, 0, 0], identity: { providerId: "viewer-embedder", modelId: "bge-m3", modelVersion: "1", dim: 3 } };
    },
  });
  await store.load();
  expect(store.config()).toEqual({
    enabled: false,
    endpoint: DEFAULT_EMBEDDER_ENDPOINT,
    model: DEFAULT_EMBEDDER_MODEL,
  });
  expect(store.status()).toBe("off");
  expect(store.draft()).toBe(DEFAULT_EMBEDDER_ENDPOINT);
  expect(store.model()).toBe(DEFAULT_EMBEDDER_MODEL);

  store.setDraft("   ");
  await store.setEnabled(true);
  expect(store.error()).toBe(EMBEDDER_ENDPOINT_REQUIRED);
  expect(store.config().enabled).toBe(false);

  store.setDraft("ftp://127.0.0.1/e");
  store.setModel("   ");
  await store.setEnabled(true);
  expect(store.error()).toBe(EMBEDDER_MODEL_REQUIRED);
  expect(store.config().enabled).toBe(false);
  expect(await store.checkConnection()).toBe(false);
  expect(store.error()).toBe(EMBEDDER_MODEL_REQUIRED);

  store.setModel("  bge-m3  ");
  await store.setEnabled(true);
  expect(store.error()).toBeNull();
  expect(store.config()).toEqual({
    enabled: true,
    endpoint: "ftp://127.0.0.1/e",
    model: "bge-m3",
  });
  expect(store.status()).toBe("unreachable");
  expect(await store.retry()).toBe(false);

  // While unreachable, the bridge short-circuits to null without calling native embed.
  const unreachableBridge = store.bridge();
  expect(unreachableBridge).toBeDefined();
  expect(await unreachableBridge?.embedQuery("查询")).toBeNull();
  expect(embedCalls).toBe(0);
  expect(store.status()).toBe("unreachable");

  // Probe/retry remains the recovery path that flips status back to reachable.
  reachable = true;
  expect(await store.retry()).toBe(true);
  expect(store.status()).toBe("reachable");
  const reachableBridge = store.bridge();
  expect(await reachableBridge?.embedQuery("查询")).not.toBeNull();
  expect(embedCalls).toBe(1);

  // A failing embed marks the endpoint unreachable so later previews short-circuit.
  const failing = createEmbedderStore({
    probe: async () => true,
    embed: async () => {
      embedCalls++;
      return null;
    },
  });
  await Storage.removeItem(EMBEDDER_STORAGE_KEY);
  await failing.load();
  failing.setDraft("ftp://127.0.0.1/e");
  failing.setModel("m");
  await failing.setEnabled(true);
  expect(failing.status()).toBe("reachable");
  const before = embedCalls;
  expect(await failing.bridge()?.embedQuery("查询")).toBeNull();
  expect(embedCalls).toBe(before + 1);
  expect(failing.status()).toBe("unreachable");
  expect(await failing.bridge()?.embedQuery("查询")).toBeNull();
  expect(embedCalls).toBe(before + 1);
  expect(await failing.checkConnection()).toBe(true);
  expect(failing.status()).toBe("reachable");

  await store.disable();
  expect(store.config().enabled).toBe(false);
  expect(store.config().model).toBe("bge-m3");
  expect(store.status()).toBe("off");
  expect(store.bridge()).toBeUndefined();

  await saveEmbedderConfig({
    enabled: false,
    endpoint: DEFAULT_EMBEDDER_ENDPOINT,
    model: DEFAULT_EMBEDDER_MODEL,
  });
});

test("load probes a persisted enabled config so the identity cache fills and bridge matches enabled", async () => {
  await Storage.removeItem(EMBEDDER_STORAGE_KEY);
  await saveEmbedderConfig({
    enabled: true,
    endpoint: "ftp://127.0.0.1/e",
    model: DEFAULT_EMBEDDER_MODEL,
  });
  const probed: { endpoint: string; model: string; enabled: boolean }[] = [];
  const store = createEmbedderStore({
    probe: async (config) => {
      probed.push({ endpoint: config.endpoint, model: config.model, enabled: config.enabled });
      return false;
    },
    embed: async () => null,
  });
  await store.load();
  expect(store.config()).toEqual({
    enabled: true,
    endpoint: "ftp://127.0.0.1/e",
    model: DEFAULT_EMBEDDER_MODEL,
  });
  expect(probed).toEqual([
    { enabled: true, endpoint: "ftp://127.0.0.1/e", model: DEFAULT_EMBEDDER_MODEL },
  ]);
  expect(store.status()).toBe("unreachable");
  expect(store.bridge()).toBeDefined();
  expect(await store.bridge()?.embedQuery("查询")).toBeNull();
  await saveEmbedderConfig({
    enabled: false,
    endpoint: DEFAULT_EMBEDDER_ENDPOINT,
    model: DEFAULT_EMBEDDER_MODEL,
  });
});

test("retry persists the edited draft endpoint and model before probing", async () => {
  await Storage.removeItem(EMBEDDER_STORAGE_KEY);
  await saveEmbedderConfig({ enabled: true, endpoint: "ftp://127.0.0.1/e", model: "old-model" });
  let reachable = false;
  const probed: { enabled: boolean; endpoint: string; model: string }[] = [];
  const embedded: { enabled: boolean; endpoint: string; model: string }[] = [];
  const store = createEmbedderStore({
    probe: async (config) => {
      probed.push(config);
      return reachable;
    },
    embed: async (config) => {
      embedded.push(config);
      return {
        vector: [1],
        identity: { providerId: "viewer-embedder", modelId: config.model, modelVersion: "1", dim: 1 },
      };
    },
  });
  await store.load();
  expect(store.status()).toBe("unreachable");
  probed.length = 0;

  // Editing the draft while enabled+unreachable makes retry save and probe the edited config.
  store.setDraft("  127.0.0.1:9000/e  ");
  store.setModel("  new-model  ");
  reachable = true;
  expect(await store.retry()).toBe(true);
  expect(store.status()).toBe("reachable");
  expect(store.config()).toEqual({
    enabled: true,
    endpoint: "http://127.0.0.1:9000/e",
    model: "new-model",
  });
  expect(store.draft()).toBe("http://127.0.0.1:9000/e");
  expect(store.model()).toBe("new-model");
  expect(probed).toEqual([
    { enabled: true, endpoint: "http://127.0.0.1:9000/e", model: "new-model" },
  ]);
  expect(JSON.parse((await Storage.getItem(EMBEDDER_STORAGE_KEY)) ?? "null")).toEqual({
    enabled: true,
    endpoint: "http://127.0.0.1:9000/e",
    model: "new-model",
  });
  expect(await store.bridge()?.embedQuery("查询")).not.toBeNull();
  expect(embedded).toEqual([
    { enabled: true, endpoint: "http://127.0.0.1:9000/e", model: "new-model" },
  ]);

  // An invalid draft model reports the error without probing or overwriting the saved config.
  store.setModel("   ");
  const probeCount = probed.length;
  expect(await store.retry()).toBe(false);
  expect(store.error()).toBe(EMBEDDER_MODEL_REQUIRED);
  expect(probed.length).toBe(probeCount);
  expect(store.config().model).toBe("new-model");

  await saveEmbedderConfig({
    enabled: false,
    endpoint: DEFAULT_EMBEDDER_ENDPOINT,
    model: DEFAULT_EMBEDDER_MODEL,
  });
});
