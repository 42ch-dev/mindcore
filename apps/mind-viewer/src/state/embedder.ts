// Optional semantic retrieval settings and the bridge to the private `viewer-embedder` module.
// Every network, probe or embedder failure degrades to lexical retrieval: callers get `false` /
// `null` and opening a Mind never fails because of the embedder.
import { signal } from "nsh";
import { Storage } from "nsh";
import type { MindcoreClient } from "mindcore";
import { attach as attachNative, embed as embedNative, probe as probeNative } from "viewer-embedder";

/** The embedder settings kept under one host `Storage` key. */
export interface EmbedderConfig {
  enabled: boolean;
  endpoint: string;
  model: string;
}

/** The default OpenAI-compatible endpoint offered before the user edits it. */
export const DEFAULT_EMBEDDER_ENDPOINT = "127.0.0.1:11434/v1/embeddings";

/** The default embedding model offered before the user edits it. */
export const DEFAULT_EMBEDDER_MODEL = "nomic-embed-text";

/** The host `Storage` key holding the semantic embedder settings. */
export const EMBEDDER_STORAGE_KEY = "semanticEmbedder";

export const EMBEDDER_ENDPOINT_REQUIRED = "请先填写目标地址。";
export const EMBEDDER_MODEL_REQUIRED = "请先填写模型名称。";

/** The vector query shape `assembleMindFrame` accepts on `retrieval.query`. */
export interface FrameVectorQueryLike {
  vector: number[];
  identity: { providerId: string; modelId: string; modelVersion: string; dim: number };
}

/** The one embed call the context preview needs from an enabled embedder. */
export interface EmbedderBridge {
  embedQuery(text: string): Promise<FrameVectorQueryLike | null>;
}

export type EmbedderStatus = "off" | "reachable" | "unreachable" | "unknown";

export interface EmbedderStore {
  config: () => EmbedderConfig;
  status: () => EmbedderStatus;
  draft: () => string;
  model: () => string;
  busy: () => boolean;
  error: () => string | null;
  load(): Promise<void>;
  setDraft(value: string): void;
  setModel(value: string): void;
  setEnabled(enabled: boolean): Promise<void>;
  checkConnection(): Promise<boolean>;
  retry(): Promise<boolean>;
  disable(): Promise<void>;
  /** `undefined` while disabled, so no caller can reach the endpoint. */
  bridge(): EmbedderBridge | undefined;
}

function defaultConfig(): EmbedderConfig {
  return { enabled: false, endpoint: DEFAULT_EMBEDDER_ENDPOINT, model: DEFAULT_EMBEDDER_MODEL };
}

// In-memory mirror used when host Storage throws or is unavailable in isolated unit tests.
let memoryConfig: EmbedderConfig | null = null;

/** Trims the endpoint, prepends `http://` when no scheme is present and keeps other schemes. */
export function normalizeEmbedderEndpoint(input: string): string {
  const trimmed = input.trim();
  if (trimmed === "") return "";
  if (/^[A-Za-z][A-Za-z0-9+.-]*:\/\//.test(trimmed)) return trimmed;
  return `http://${trimmed}`;
}

/** The local validation problem of a config, or `null` when it may be saved or probed. */
export function embedderConfigProblem(config: EmbedderConfig): string | null {
  if (normalizeEmbedderEndpoint(config.endpoint) === "") return EMBEDDER_ENDPOINT_REQUIRED;
  if (config.model.trim() === "") return EMBEDDER_MODEL_REQUIRED;
  return null;
}

function parseConfig(value: unknown): EmbedderConfig | null {
  if (typeof value !== "object" || value === null || Array.isArray(value)) return null;
  const record = value as Record<string, unknown>;
  if (typeof record["enabled"] !== "boolean" || typeof record["endpoint"] !== "string") {
    return null;
  }
  const model = record["model"];
  if (model !== undefined && typeof model !== "string") return null;
  // Legacy persisted configs predate the model field: fill the default model.
  return {
    enabled: record["enabled"],
    endpoint: record["endpoint"],
    model: typeof model === "string" ? model : DEFAULT_EMBEDDER_MODEL,
  };
}

/** Reads the persisted embedder settings, falling back to default-off on missing or corrupt data. */
export async function loadEmbedderConfig(): Promise<EmbedderConfig> {
  let raw: string | null;
  try {
    raw = await Storage.getItem(EMBEDDER_STORAGE_KEY);
  } catch {
    return { ...(memoryConfig ?? defaultConfig()) };
  }
  if (raw !== null && raw.length > 0) {
    try {
      const parsed = parseConfig(JSON.parse(raw) as unknown);
      if (parsed !== null) {
        memoryConfig = { ...parsed };
        return { ...parsed };
      }
    } catch {
      // Corrupt stored settings fall through to the default-off config below.
    }
  }
  const fallback = defaultConfig();
  memoryConfig = fallback;
  return { ...fallback };
}

/** Persists the embedder settings; a Storage refusal keeps the in-memory mirror. */
export async function saveEmbedderConfig(config: EmbedderConfig): Promise<void> {
  const copy = { enabled: config.enabled, endpoint: config.endpoint, model: config.model };
  memoryConfig = copy;
  try {
    await Storage.setItem(EMBEDDER_STORAGE_KEY, JSON.stringify(copy));
  } catch {
    // The in-memory mirror holds the setting while host Storage is unavailable.
  }
}

/** Probes the configured endpoint once; any failure answers `false` without throwing. */
export async function probeEmbedder(config: EmbedderConfig): Promise<boolean> {
  const endpoint = normalizeEmbedderEndpoint(config.endpoint);
  const model = config.model.trim();
  if (endpoint === "" || model === "") return false;
  try {
    return await probeNative({ enabled: config.enabled, endpoint, model });
  } catch {
    return false;
  }
}

/** Embeds one query text for frame assembly; disabled, empty input or any failure answers `null`. */
export async function embedQuery(
  config: EmbedderConfig,
  text: string,
): Promise<FrameVectorQueryLike | null> {
  if (!config.enabled) return null;
  const endpoint = normalizeEmbedderEndpoint(config.endpoint);
  const model = config.model.trim();
  if (endpoint === "" || model === "" || text.trim() === "") return null;
  try {
    return await embedNative({ enabled: config.enabled, endpoint, model }, text);
  } catch {
    return null;
  }
}

/** Installs the configured embedder on `client` before `openMind`; never throws. */
export function attachEmbedder(client: MindcoreClient, config: EmbedderConfig): void {
  try {
    if (!config.enabled) {
      attachNative(client, { enabled: false, endpoint: "", model: "" });
      return;
    }
    const endpoint = normalizeEmbedderEndpoint(config.endpoint);
    const model = config.model.trim();
    attachNative(client, { enabled: endpoint !== "" && model !== "", endpoint, model });
  } catch {
    // Opening a Mind must keep working: retrieval stays lexical.
  }
}

/** The probe and embed calls the store makes; tests may inject stand-ins. */
export interface EmbedderNative {
  probe(config: EmbedderConfig): Promise<boolean>;
  embed(config: EmbedderConfig, text: string): Promise<FrameVectorQueryLike | null>;
}

const DEFAULT_NATIVE: EmbedderNative = { probe: probeEmbedder, embed: embedQuery };

/** Shared reactive state behind the shared settings dialog, preview and Mind window. */
export function createEmbedderStore(native: EmbedderNative = DEFAULT_NATIVE): EmbedderStore {
  const configSignal = signal<EmbedderConfig>(defaultConfig());
  const statusSignal = signal<EmbedderStatus>("off");
  const draftSignal = signal<string>(DEFAULT_EMBEDDER_ENDPOINT);
  const modelSignal = signal<string>(DEFAULT_EMBEDDER_MODEL);
  const busySignal = signal<boolean>(false);
  const errorSignal = signal<string | null>(null);
  let probeSequence = 0;

  async function probe(config: EmbedderConfig): Promise<boolean> {
    const sequence = ++probeSequence;
    busySignal.set(true);
    errorSignal.set(null);
    let reachable = false;
    try {
      reachable = await native.probe(config);
    } catch {
      reachable = false;
    }
    if (sequence !== probeSequence) return reachable;
    busySignal.set(false);
    statusSignal.set(reachable ? "reachable" : "unreachable");
    return reachable;
  }

  async function load(): Promise<void> {
    const loaded = await loadEmbedderConfig();
    configSignal.set(loaded);
    draftSignal.set(loaded.endpoint);
    modelSignal.set(loaded.model);
    errorSignal.set(null);
    busySignal.set(false);
    if (!loaded.enabled) {
      probeSequence++;
      statusSignal.set("off");
      return;
    }
    statusSignal.set("unknown");
    // The probe learns the serving identity off the UI path so a later openClient attach installs it.
    await probe(loaded);
  }

  function setDraft(value: string): void {
    draftSignal.set(value);
    errorSignal.set(null);
  }

  function setModel(value: string): void {
    modelSignal.set(value);
    errorSignal.set(null);
  }

  async function setEnabled(enabled: boolean): Promise<void> {
    if (!enabled) {
      const current = configSignal();
      const endpoint = normalizeEmbedderEndpoint(draftSignal()) || current.endpoint;
      const model = modelSignal().trim() || current.model;
      const next: EmbedderConfig = { enabled: false, endpoint, model };
      configSignal.set(next);
      draftSignal.set(endpoint);
      modelSignal.set(model);
      await saveEmbedderConfig(next);
      probeSequence++;
      statusSignal.set("off");
      busySignal.set(false);
      errorSignal.set(null);
      return;
    }
    const endpoint = normalizeEmbedderEndpoint(draftSignal());
    const model = modelSignal().trim();
    const problem = embedderConfigProblem({ enabled: true, endpoint, model });
    if (problem !== null) {
      errorSignal.set(problem);
      return;
    }
    const next: EmbedderConfig = { enabled: true, endpoint, model };
    configSignal.set(next);
    draftSignal.set(endpoint);
    modelSignal.set(model);
    errorSignal.set(null);
    await saveEmbedderConfig(next);
    await probe(next);
  }

  async function checkConnection(): Promise<boolean> {
    const endpoint = normalizeEmbedderEndpoint(draftSignal());
    const model = modelSignal().trim();
    const problem = embedderConfigProblem({ enabled: true, endpoint, model });
    if (problem !== null) {
      errorSignal.set(problem);
      return false;
    }
    const next: EmbedderConfig = { enabled: configSignal().enabled, endpoint, model };
    configSignal.set(next);
    draftSignal.set(endpoint);
    modelSignal.set(model);
    errorSignal.set(null);
    await saveEmbedderConfig(next);
    return probe(next);
  }

  async function retry(): Promise<boolean> {
    const endpoint = normalizeEmbedderEndpoint(draftSignal());
    const model = modelSignal().trim();
    const problem = embedderConfigProblem({ enabled: true, endpoint, model });
    if (problem !== null) {
      errorSignal.set(problem);
      return false;
    }
    const next: EmbedderConfig = { enabled: configSignal().enabled, endpoint, model };
    configSignal.set(next);
    draftSignal.set(endpoint);
    modelSignal.set(model);
    errorSignal.set(null);
    await saveEmbedderConfig(next);
    return probe(next);
  }

  async function disable(): Promise<void> {
    const current = configSignal();
    const next: EmbedderConfig = {
      enabled: false,
      endpoint: current.endpoint,
      model: current.model,
    };
    configSignal.set(next);
    await saveEmbedderConfig(next);
    probeSequence++;
    statusSignal.set("off");
    busySignal.set(false);
    errorSignal.set(null);
  }

  function bridge(): EmbedderBridge | undefined {
    if (!configSignal().enabled) return undefined;
    return {
      embedQuery: async (text: string) => {
        const config = configSignal();
        if (!config.enabled || statusSignal() === "unreachable") return null;
        const query = await native.embed(config, text);
        if (query === null) {
          // Short-circuit later previews until an explicit probe or retry restores reachability.
          if (configSignal().enabled) statusSignal.set("unreachable");
          return null;
        }
        return query;
      },
    };
  }

  return {
    config: () => configSignal(),
    status: () => statusSignal(),
    draft: () => draftSignal(),
    model: () => modelSignal(),
    busy: () => busySignal(),
    error: () => errorSignal(),
    load,
    setDraft,
    setModel,
    setEnabled,
    checkConnection,
    retry,
    disable,
    bridge,
  };
}
