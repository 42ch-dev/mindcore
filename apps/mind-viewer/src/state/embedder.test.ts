// Optional semantic retrieval settings: normalization, default-off persistence, corrupt
// Storage fallback, disabled/invalid calls and the shared store's validation and status.
import { expect, test } from "nsh/test";
import { Storage } from "nsh";
import {
  DEFAULT_EMBEDDER_ENDPOINT,
  EMBEDDER_ENDPOINT_REQUIRED,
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

test("embedderConfigProblem requires a non-empty endpoint", () => {
  expect(embedderConfigProblem({ enabled: false, endpoint: "   " })).toBe(EMBEDDER_ENDPOINT_REQUIRED);
  expect(embedderConfigProblem({ enabled: true, endpoint: "" })).toBe(EMBEDDER_ENDPOINT_REQUIRED);
  expect(embedderConfigProblem({ enabled: false, endpoint: DEFAULT_EMBEDDER_ENDPOINT })).toBeNull();
});

test("loadEmbedderConfig defaults off and falls back on missing or corrupt Storage", async () => {
  await Storage.removeItem(EMBEDDER_STORAGE_KEY);
  expect(await loadEmbedderConfig()).toEqual({
    enabled: false,
    endpoint: DEFAULT_EMBEDDER_ENDPOINT,
  });

  await saveEmbedderConfig({ enabled: true, endpoint: "https://embed.example/v1/embeddings" });
  expect(await loadEmbedderConfig()).toEqual({
    enabled: true,
    endpoint: "https://embed.example/v1/embeddings",
  });

  await Storage.setItem(EMBEDDER_STORAGE_KEY, "{not json");
  expect(await loadEmbedderConfig()).toEqual({
    enabled: false,
    endpoint: DEFAULT_EMBEDDER_ENDPOINT,
  });

  await Storage.setItem(EMBEDDER_STORAGE_KEY, JSON.stringify({ enabled: "yes", endpoint: 3 }));
  expect(await loadEmbedderConfig()).toEqual({
    enabled: false,
    endpoint: DEFAULT_EMBEDDER_ENDPOINT,
  });

  await Storage.removeItem(EMBEDDER_STORAGE_KEY);
});

test("probeEmbedder and embedQuery degrade to false and null without throwing", async () => {
  // Disabled retrieval never reaches the module, even for an otherwise valid call.
  expect(await embedQuery({ enabled: false, endpoint: "http://127.0.0.1:9/v1/embeddings" }, "查询")).toBeNull();
  // Empty endpoint or empty text never reaches the module.
  expect(await embedQuery({ enabled: true, endpoint: "   " }, "查询")).toBeNull();
  expect(await embedQuery({ enabled: true, endpoint: DEFAULT_EMBEDDER_ENDPOINT }, "   ")).toBeNull();
  // An invalid scheme is refused by the module without any network call.
  expect(await probeEmbedder({ enabled: true, endpoint: "ftp://127.0.0.1/e" })).toBe(false);
  expect(await embedQuery({ enabled: true, endpoint: "ftp://127.0.0.1/e" }, "查询")).toBeNull();
  expect(await probeEmbedder({ enabled: true, endpoint: "   " })).toBe(false);
  // Attachment catches failures from the native module and never throws.
  expect(() =>
    attachEmbedder({} as never, { enabled: false, endpoint: "" }),
  ).not.toThrow();
});

test("createEmbedderStore validates endpoint, probes unreachable once and toggles off cleanly", async () => {
  await Storage.removeItem(EMBEDDER_STORAGE_KEY);
  const store = createEmbedderStore();
  await store.load();
  expect(store.config()).toEqual({ enabled: false, endpoint: DEFAULT_EMBEDDER_ENDPOINT });
  expect(store.status()).toBe("off");
  expect(store.draft()).toBe(DEFAULT_EMBEDDER_ENDPOINT);

  store.setDraft("   ");
  await store.setEnabled(true);
  expect(store.error()).toBe(EMBEDDER_ENDPOINT_REQUIRED);
  expect(store.config().enabled).toBe(false);

  store.setDraft("ftp://127.0.0.1/e");
  await store.setEnabled(true);
  expect(store.error()).toBeNull();
  expect(store.config()).toEqual({ enabled: true, endpoint: "ftp://127.0.0.1/e" });
  expect(store.status()).toBe("unreachable");
  expect(await store.retry()).toBe(false);

  expect(store.bridge()).toBeDefined();
  await store.disable();
  expect(store.config().enabled).toBe(false);
  expect(store.status()).toBe("off");
  expect(store.bridge()).toBeUndefined();

  await saveEmbedderConfig({ enabled: false, endpoint: DEFAULT_EMBEDDER_ENDPOINT });
});

test("load probes a persisted enabled config so the identity cache fills and bridge matches enabled", async () => {
  await Storage.removeItem(EMBEDDER_STORAGE_KEY);
  await saveEmbedderConfig({ enabled: true, endpoint: "ftp://127.0.0.1/e" });
  const store = createEmbedderStore();
  await store.load();
  expect(store.config()).toEqual({ enabled: true, endpoint: "ftp://127.0.0.1/e" });
  expect(store.status()).toBe("unreachable");
  expect(store.bridge()).toBeDefined();
  expect(await store.bridge()?.embedQuery("查询")).toBeNull();
  await saveEmbedderConfig({ enabled: false, endpoint: DEFAULT_EMBEDDER_ENDPOINT });
});
