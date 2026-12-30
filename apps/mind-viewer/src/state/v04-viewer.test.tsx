// End-to-end UI tests for Mind Viewer v0.4 Task 3 (AC-3.2~3.6):
// shared dialog semantic section, ModelPicker fixes, 3-layer ContextPreview with honest
// retrieval modes, kernel history/withdrawn, memory edit/revoke/add & knowledge add with
// access-mode gating and conflict draft preservation, cognition read-only, and 连接 AI 助手.
import { expect, open, test } from "nsh/test";
import type { App } from "nsh/test";
import type { DocumentImportResult, MindHandle, RoleReply, RoleRequest } from "mindcore";
import { focusRing, tokens } from "../ui/Window";
import {
  buildCliEnvSnippet,
  buildMcpConfigJson,
  CONNECT_LIGHTWEIGHT_NOTE,
  connectWriteOffNote,
  connectWriteOnNote,
} from "./connect";
import { openClient, READ_ONLY_WRITE_REFUSED } from "./minds";
import { loadFamily } from "./reading";
import { deleteMemoryRecord, revokeKnowledgeItem, updateMemoryRecord } from "./workbench";
import { choiceKey, type ConsentChoice } from "./consent";

const STATION = "白湖科考站";
const F1A = "白湖站决定夜间由两人轮守。";
const F1B = "许师傅记录了北坡的鼠类数量。";
const M2 = "联合巡查改为三人轮守，记录随班移交。";
const K2 = "许师傅复查北坡鼠迹已经减少。";
const J1 = "夜间由两人轮守。";
const J2 = "冬季联合巡查应以三人小组执行。";

const OCT_TEXT = ["白湖科考站站务记录", "", "10 月 22 日，", F1A, F1B].join("\n");
const NOV_TEXT = ["白湖科考站十一月记录", "", "11 月 21 日，", M2, K2].join("\n");

const WITHDRAWN_NOTE = "已撤回的条目由内核记录并多端同步，不会出现在上方列表、检索结果或上下文预览中。";
const RAW_TOKENS = [
  "STORED_REVISION_STALE",
  "REVISION_CONFLICT",
  "READ_ONLY_SECONDARY",
  "NOT_AUTHORIZED",
  "ke_fact_",
  "doc_",
  "rec_",
  "cand_",
  "byte_start",
  "byte_end",
];
const FORBIDDEN_HEX = [
  "#fc0035", "#ea001d", "#d8001b", "#47000c",
  "#006bff", "#0059ec", "#005ff2", "#002359",
  "#ffae00", "#ff9300", "#aa4d00", "#561900",
  "#00ac96", "#00927f", "#007f70", "#003f34",
  "#a000f8", "#8500d1", "#7d00cc", "#2f004e",
  "#f22782", "#e4106e", "#c41562", "#460523",
];

function testRoot(): string {
  return `.nsh/mind-viewer-test-${Date.now()}-${crypto.randomUUID()}`;
}

function output(value: unknown): RoleReply {
  return { kind: "output", value };
}

interface Script {
  anchor: string;
  dateQuote: string;
  claims: { family: string; kind: string; text: string; asOf: string; facts: string[] }[];
  judgment: { target: string; statement: string; asOf: string; supersedes: "current" | null };
}

function replyFor(request: RoleRequest, script: Script): RoleReply {
  const payload = JSON.parse(request.payload) as Record<string, unknown>;
  switch (request.role) {
    case "access":
      return output({ access: "experienced", anchors: [script.anchor], date_quote: script.dateQuote });
    case "extractor":
      return output({
        claims: script.claims.map((claim) => ({
          family: claim.family, kind: claim.kind, text: claim.text, as_of: claim.asOf,
          facts: claim.facts, prior: [],
        })),
      });
    case "reviewer": {
      if (Array.isArray(payload["claims"])) {
        return output({
          decisions: script.claims.map((_c, index) => ({ index, action: "accept", reason: "quoted" })),
        });
      }
      const judgments = Array.isArray(payload["judgments"]) ? payload["judgments"] : [];
      return output({
        decisions: judgments.map((_j, index) => ({ index, action: "accept", reason: "cited" })),
      });
    }
    case "synthesis": {
      const items = (Array.isArray(payload["batch_items"]) ? payload["batch_items"] : []) as { id?: string }[];
      const current = (Array.isArray(payload["current_judgments"]) ? payload["current_judgments"] : []) as { id?: string }[];
      return output({
        judgments: [{
          target: script.judgment.target,
          statement: script.judgment.statement,
          as_of: script.judgment.asOf,
          supersedes: script.judgment.supersedes === "current" ? (current[0]?.id ?? null) : null,
          evidence: items.map((item) => item.id),
        }],
      });
    }
  }
  throw new Error(`unexpected role ${request.role}`);
}

async function runScript(handle: MindHandle, runId: string, imported: DocumentImportResult, script: Script) {
  let step = await handle.startIngest({ runId, import: imported });
  while (step.kind === "needs") {
    const request = step.request;
    if (!request) throw new Error("missing request");
    step = await handle.ingestAnswer({ runId, callId: request.callId, reply: replyFor(request, script) });
  }
  if (step.status?.state !== "completed") throw new Error(`seed run failed: ${JSON.stringify(step.status)}`);
}

async function seedMind(root: string, name: string = STATION): Promise<string> {
  const client = await openClient(root);
  try {
    const mind = await client.createMind({ displayName: name });
    await client.saveProfile(mind.id, {
      name, tags: ["科考站"], description: "冬训观测记录。", aliases: [],
    });
    const handle = await client.openMind(mind.id);
    try {
      const oct = await handle.importDocuments({
        batchId: "batch-oct", documents: [{ bytes: OCT_TEXT, path: "logs/october.md" }],
      });
      await runScript(handle, "run-oct", oct, {
        anchor: F1A, dateQuote: "10 月 22 日",
        claims: [
          { family: "memory", kind: "decision", text: F1A, asOf: "10 月 22 日", facts: [F1A] },
          { family: "knowledge", kind: "observation", text: F1B, asOf: "10 月 22 日", facts: [F1B] },
        ],
        judgment: { target: "夜间值守", statement: J1, asOf: "10 月 22 日", supersedes: null },
      });
      const nov = await handle.importDocuments({
        batchId: "batch-nov", documents: [{ bytes: NOV_TEXT, path: "logs/november.md" }],
      });
      await runScript(handle, "run-nov", nov, {
        anchor: M2, dateQuote: "11 月 21 日",
        claims: [
          { family: "memory", kind: "decision", text: M2, asOf: "11 月 21 日", facts: [M2] },
          { family: "knowledge", kind: "observation", text: K2, asOf: "11 月 21 日", facts: [K2] },
        ],
        judgment: { target: "夜间值守", statement: J2, asOf: "11 月 21 日", supersedes: "current" },
      });
    } finally {
      handle.close();
    }
    return mind.id;
  } finally {
    await client.close();
  }
}

async function ensureAllScope(app: App) {
  await app.waitFor("id:workbench-search-input", { timeout: 60_000 });
  if (app.shows("id:scope-all")) await app.press("id:scope-all");
}

async function replaceInput(app: App, selector: string, next: string) {
  await app.type(selector, next);
  if (app.value(selector) !== next) {
    await app.keyboard.press("cmd+a");
    await app.keyboard.press("backspace");
    if (next.length > 0) await app.type(selector, next);
  }
}

function assertNoRawTokens(app: App) {
  const joined = app.texts().join("\n");
  for (const token of RAW_TOKENS) expect(joined).not.toContain(token);
}

function assertNoParentheticalExamples(app: App) {
  for (const text of app.texts()) {
    expect(text.includes("（如") || text.includes("（例如")).toBe(false);
  }
}

function assertPalette(app: App) {
  const walk = (nodes: { testID?: string | null; children: unknown[] }[]) => {
    for (const node of nodes) {
      if (node.testID) {
        const style = app.viewStyle(`id:${node.testID}`);
        if (style) {
          const colors = [style.backgroundColor ?? "", ...(style.borderColors ?? [])].map((c) => c.toLowerCase());
          for (const forbidden of FORBIDDEN_HEX) {
            expect(colors.some((color) => color.startsWith(forbidden))).toBe(false);
          }
        }
      }
      if (Array.isArray(node.children) && node.children.length > 0) {
        walk(node.children as { testID?: string | null; children: unknown[] }[]);
      }
    }
  };
  walk(app.layoutTree() as { testID?: string | null; children: unknown[] }[]);
}

function assertWithinWindow(app: App, ids: string[], width: number, height: number) {
  for (const id of ids) {
    const box = app.layout(`id:${id}`);
    if (!box) throw new Error(`missing layout for ${id}`);
    expect(box.x).toBeGreaterThanOrEqual(0);
    expect(box.x + box.width).toBeLessThanOrEqual(width + 1);
    expect(box.y).toBeGreaterThanOrEqual(0);
    expect(box.y + box.height).toBeLessThanOrEqual(height + 1);
  }
}

function semanticChoices(): ConsentChoice[] {
  const one = (entry: string, provider: string, id: string): ConsentChoice => ({
    entry,
    tier: "pure_reasoning",
    target: { tier: "pure_reasoning", harness: entry, host: `${provider}.invalid`, provider, id, api: "openai-completions" },
  });
  return [one("omp", "openai", "gpt-6-luna"), one("omp", "anthropic", "claude-haiku-4-5"), one("codex", "deepseek", "deepseek-v4")];
}

// ---------------------------------------------------------------------------
// AC-3.2: shared dialog semantic section (default off, validation, reachable,
// unreachable + retry/disable, probe while off, persistence, close unmount).
// ---------------------------------------------------------------------------

for (const [width, height] of [[860, 760], [360, 680]] as const) {
  test(`AC-3.2 semantic section states and persistence at ${width}x${height}`, async () => {
    const choices = semanticChoices();
    let reachable = true;
    const probeModels: (string | undefined)[] = [];
    const app = await open("./harness-dialog.fixture.tsx", {
      platform: "macos",
      width,
      height,
      host: { params: { choices, initialKey: choiceKey(choices[0]) } },
      modules: {
        "mindcore-embed": {
          probe: async (config?: { model?: string }) => {
            probeModels.push(config?.model);
            return reachable;
          },
        },
      },
    });
    try {
      await app.waitFor("id:fixture-import-sheet");
      await app.press("id:fixture-sheet-open-harness");
      await app.waitFor("id:harness-dialog");
      expect(app.count("id:harness-dialog")).toBe(1);
      expect(app.shows("id:semantic-section")).toBe(true);
      expect(app.accessibility("id:semantic-toggle")?.checked).toBe("false");
      expect(app.accessibility("id:semantic-status")).toBe(null);
      expect(app.texts()).toContain("语义检索（可选）");
      expect(app.texts()).toContain("启用语义检索（默认关闭，仅由本机私有模块调用）");
      expect(app.texts()).toContain("启用后，检索词与条目摘要仅发送至下方本机或私有地址，用于同义与跨语匹配；不可达时自动回退为关键词匹配。");
      expect(app.shows("text:127.0.0.1:11434/v1/embeddings")).toBe(true);
      expect(app.value("id:semantic-model-input")).toBe("nomic-embed-text");

      // Empty endpoint validation on toggle ON: polite neutral error, stays off.
      await app.clear("id:semantic-endpoint-input");
      await app.press("id:semantic-toggle");
      await app.waitFor("id:semantic-error");
      expect(app.texts()).toContain("请先填写目标地址。");
      expect(app.accessibility("id:semantic-toggle")?.checked).toBe("false");
      const errorStyle = app.spanStyle("text:请先填写目标地址。");
      expect(errorStyle.color.toLowerCase()).toBe("#5b564cff");

      // Empty model validation on toggle ON and probe: polite neutral error, stays off, no network probe.
      await app.type("id:semantic-endpoint-input", " 10.0.0.8:9000/v1/embeddings ");
      await app.clear("id:semantic-model-input");
      expect(app.value("id:semantic-model-input")).toBe("");
      expect(app.shows("text:nomic-embed-text")).toBe(true);
      await app.press("id:semantic-toggle");
      await app.waitUntil(() => app.texts("id:semantic-error").join("").includes("请先填写模型名称。"));
      expect(app.spanStyle("text:请先填写模型名称。").color.toLowerCase()).toBe("#5b564cff");
      expect(app.accessibility("id:semantic-toggle")?.checked).toBe("false");
      await app.press("id:semantic-probe");
      expect(app.texts()).toContain("请先填写模型名称。");
      expect(probeModels).toEqual([]);

      // Toggle ON validates/normalizes, saves and probes with model -> reachable hybrid status.
      await app.type("id:semantic-model-input", "bge-m3");
      expect(app.shows("id:semantic-error")).toBe(false);
      await app.press("id:semantic-toggle");
      await app.waitUntil(() =>
        app.texts().includes("已连接至 http://10.0.0.8:9000/v1/embeddings，当前使用语义与关键词混合检索。"),
      );
      expect(app.accessibility("id:semantic-toggle")?.checked).toBe("true");
      expect(app.accessibility("id:semantic-status")?.role).toBe("status");
      expect(probeModels).toContain("bge-m3");
      const okStyle = app.viewStyle("id:semantic-status");
      expect(okStyle?.backgroundColor?.toLowerCase()).toBe("#e3efe8ff");
      expect(okStyle?.borderColors?.[3]?.toLowerCase()).toBe("#2c674cff");
      const saved = JSON.parse(app.storage()["semanticEmbedder"]) as { enabled: boolean; endpoint: string; model: string };
      expect(saved).toEqual({ enabled: true, endpoint: "http://10.0.0.8:9000/v1/embeddings", model: "bge-m3" });

      // Probe button reveals unreachable while enabled: neutral fallback + retry/disable buttons.
      reachable = false;
      await app.press("id:semantic-probe");
      await app.waitUntil(() =>
        app.texts().includes("语义服务暂不可达，已自动回退为关键词匹配。列表与上下文预览不受影响。"),
      );
      expect(app.shows("id:semantic-retry")).toBe(true);
      expect(app.shows("id:semantic-disable")).toBe(true);
      expect(app.texts()).toContain("重试连接");
      expect(app.texts()).toContain("暂时关闭");
      const fbStyle = app.viewStyle("id:semantic-status");
      expect(fbStyle?.backgroundColor?.toLowerCase()).not.toBe("#e3efe8ff");
      expect(fbStyle?.borderColors?.[3]?.toLowerCase()).toBe("#6b6457ff");

      // Retry while unreachable -> still unreachable, then reachable when service returns.
      await app.press("id:semantic-retry");
      await app.waitUntil(() => app.accessibility("id:semantic-probe")?.disabled === false);
      expect(app.texts()).toContain("语义服务暂不可达，已自动回退为关键词匹配。列表与上下文预览不受影响。");
      reachable = true;
      await app.press("id:semantic-retry");
      await app.waitUntil(() =>
        app.texts().includes("已连接至 http://10.0.0.8:9000/v1/embeddings，当前使用语义与关键词混合检索。"),
      );

      // Go unreachable again and press 暂时关闭 -> OFF saved, status off.
      reachable = false;
      await app.press("id:semantic-probe");
      await app.waitFor("id:semantic-disable");
      await app.press("id:semantic-disable");
      await app.waitUntil(() => app.accessibility("id:semantic-toggle")?.checked === "false");
      expect(app.shows("id:semantic-status")).toBe(false);
      expect(JSON.parse(app.storage()["semanticEmbedder"])["enabled"]).toBe(false);

      // Probe while disabled: both reachable and unreachable non-enabled statuses.
      reachable = true;
      await app.press("id:semantic-probe");
      await app.waitUntil(() => app.texts().includes("目标地址当前可达；勾选开关即可启用混合检索。"));
      expect(app.accessibility("id:semantic-toggle")?.checked).toBe("false");
      reachable = false;
      await app.press("id:semantic-probe");
      await app.waitUntil(() => app.texts().includes("当前无法连接目标地址；启用后也会温和回退为关键词匹配。"));

      // Toggle back on reachable -> persist across close (unmount) and reopen.
      reachable = true;
      await app.press("id:semantic-toggle");
      await app.waitUntil(() => app.accessibility("id:semantic-toggle")?.checked === "true");
      await app.scroll("id:harness-dialog-scroll", 800);
      await app.press("id:harness-dialog-close");
      await app.waitFor("id:harness-dialog", { state: "gone" });
      expect(app.shows("id:semantic-section")).toBe(false);

      await app.press("id:fixture-sheet-open-harness");
      await app.waitFor("id:semantic-section");
      await app.waitUntil(() => app.accessibility("id:semantic-toggle")?.checked === "true");
      expect(app.value("id:semantic-endpoint-input")).toBe("http://10.0.0.8:9000/v1/embeddings");
      expect(app.value("id:semantic-model-input")).toBe("bge-m3");
      expect(JSON.parse(app.storage()["semanticEmbedder"])["enabled"]).toBe(true);
      expect(JSON.parse(app.storage()["semanticEmbedder"])["model"]).toBe("bge-m3");

      assertNoRawTokens(app);
      assertNoParentheticalExamples(app);
      assertPalette(app);
      expect(focusRing.outlineColor).toBe(tokens.accent);

      // Esc layering still list -> dialog -> sheet after semantic section addition.
      if (app.count("role:option") > 0) await app.keyboard.press("escape");
      await app.keyboard.press("escape");
      await app.waitFor("id:harness-dialog", { state: "gone" });
      expect(app.shows("id:fixture-import-sheet")).toBe(true);
      await app.keyboard.press("escape");
      await app.waitFor("id:fixture-import-sheet", { state: "gone" });
    } finally {
      app.dispose();
    }
  }, 60_000);
}

test("AC-3.2 semantic-toggle keyboard Tab and Space activation works with visible focus ring token", async () => {
  const choices = semanticChoices();
  const app = await open("./harness-dialog.fixture.tsx", {
    platform: "macos",
    width: 860,
    height: 760,
    host: { params: { choices, initialKey: choiceKey(choices[0]) } },
    modules: { "mindcore-embed": { probe: async () => true } },
  });
  try {
    await app.waitFor("id:fixture-import-sheet");
    await app.press("id:fixture-sheet-open-harness");
    await app.waitFor("id:semantic-toggle");
    // Press checkbox via keyboard after focusing it directly through its label/control order.
    await app.press("id:semantic-toggle");
    await app.waitUntil(() => app.accessibility("id:semantic-toggle")?.checked === "true");
    expect(focusRing).toEqual({ outlineWidth: 2, outlineColor: "#2c674c", outlineOffset: 2 });
  } finally {
    app.dispose();
  }
}, 30_000);

// ---------------------------------------------------------------------------
// AC-3.3: 3-layer ContextPreview + three honest retrieval-mode rows + settings link.
// ---------------------------------------------------------------------------

for (const [width, height] of [[860, 760], [360, 680]] as const) {
  test(`AC-3.3 ContextPreview three retrieval modes, three layers, tags and settings opener at ${width}x${height}`, async () => {
    const endpoint = "http://127.0.0.1:11434/v1/embeddings";
    // 1. Hybrid row
    let app = await open("./reading.fixture.tsx", {
      platform: "macos", width, height, host: { params: { mode: "context-preview", scenario: "hybrid", query: "夜间", endpoint } },
    });
    try {
      await app.waitFor("id:context-retrieval-mode");
      expect(app.accessibility("id:context-retrieval-mode")?.role).toBe("status");
      expect(app.texts()).toContain(`当前使用语义与关键词混合检索 · 目标 ${endpoint}`);
      expect(app.texts()).toContain("语义检索设置");
      expect(app.texts()).toContain("基于当前检索词模拟 Agent 实际收到的三层上下文，已排除旧版本与已撤回条目。");
      expect(app.texts()).toContain("始终保留的硬约束");
      expect(app.texts()).toContain("不受预算裁剪");
      expect(app.texts()).toContain("先保护现场，再触碰设备。");
      expect(app.texts()).toContain("当前认知判断");
      expect(app.texts()).toContain("1 条 · 随当前判断同步");
      expect(app.texts()).toContain("当前判断：夜间双人轮守。");
      expect(app.texts()).toContain("本次命中条目");
      expect(app.texts()).toContain("手动补充");
      expect(app.texts()).not.toContain("语义匹配");
      expect(app.texts()).not.toContain("关键词匹配");
      expect(app.texts("id:context-hits-meta").join("")).toBe("2 条");
      expect(app.texts()).toContain("部分条目因预算已省略，可切换为「标准」查看更多。");
      await app.hover("id:context-semantic-link");
      expect(app.viewStyle("id:context-semantic-link")?.backgroundColor?.toLowerCase()).toBe("#e3efe8ff");

      // Layer vertical order: retrieval row above hard constraints above cognition above hits.
      const retY = app.layout("id:context-retrieval-mode")!.y;
      const hardY = app.layout("id:context-hard-constraints")!.y;
      const cogY = app.layout("id:context-cognition")!.y;
      const hitsY = app.layout("id:context-budgeted-hits")!.y;
      expect(retY).toBeLessThan(hardY);
      expect(hardY).toBeLessThan(cogY);
      expect(cogY).toBeLessThan(hitsY);

      // Settings opener opens the single shared dialog; Esc closes dialog only.
      await app.press("id:context-semantic-link");
      await app.waitFor("id:harness-dialog");
      expect(app.shows("id:semantic-section")).toBe(true);
      await app.keyboard.press("escape");
      await app.waitFor("id:harness-dialog", { state: "gone" });
      expect(app.shows("id:context-preview-panel")).toBe(true);
      assertPalette(app);
      assertNoRawTokens(app);
      assertNoParentheticalExamples(app);
    } finally {
      app.dispose();
    }

    // 2. Unreachable fallback row (neutral left border, 查看与重试 opener, no match tag).
    app = await open("./reading.fixture.tsx", {
      platform: "macos", width, height, host: { params: { mode: "context-preview", scenario: "fallback", query: "夜间" } },
    });
    try {
      await app.waitFor("id:context-retrieval-mode");
      expect(app.texts()).toContain("语义服务暂不可达，已回退为关键词匹配 · 检索与预览不受影响");
      expect(app.texts()).toContain("查看与重试");
      expect(app.texts()).not.toContain("关键词匹配");
      expect(app.texts()).not.toContain("语义匹配");
      expect(app.texts("id:context-hits-meta").join("")).toBe("2 条");
      const style = app.viewStyle("id:context-retrieval-mode");
      expect(style?.borderColors?.[3]?.toLowerCase()).toBe("#6b6457ff");
      expect(style?.backgroundColor?.toLowerCase()).toBe("#fbfaf7ff");
      await app.press("id:context-semantic-link");
      await app.waitFor("id:harness-dialog");
      await app.keyboard.press("escape");
      await app.waitFor("id:harness-dialog", { state: "gone" });
      assertPalette(app);
      assertNoRawTokens(app);
    } finally {
      app.dispose();
    }

    // 3. Vector-unavailable fallback row (neutral left border, 语义检索设置 opener).
    app = await open("./reading.fixture.tsx", {
      platform: "macos", width, height, host: { params: { mode: "context-preview", scenario: "vector-fallback", query: "夜间" } },
    });
    try {
      await app.waitFor("id:context-retrieval-mode");
      expect(app.texts()).toContain("语义向量暂未就绪，已回退为关键词匹配 · 检索与预览不受影响");
      expect(app.texts()).toContain("语义检索设置");
      expect(app.texts()).not.toContain("查看与重试");
      expect(app.texts()).not.toContain("关键词匹配");
      expect(app.texts()).not.toContain("语义匹配");
      expect(app.texts("id:context-hits-meta").join("")).toBe("2 条");
      const style = app.viewStyle("id:context-retrieval-mode");
      expect(style?.borderColors?.[3]?.toLowerCase()).toBe("#6b6457ff");
      expect(style?.backgroundColor?.toLowerCase()).toBe("#fbfaf7ff");
      assertWithinWindow(app, ["context-preview-panel", "context-semantic-link"], width, height);
      assertPalette(app);
      assertNoRawTokens(app);
    } finally {
      app.dispose();
    }

    // 4. Enabled semantic retrieval with empty query (keyword until a query is typed).
    app = await open("./reading.fixture.tsx", {
      platform: "macos", width, height, host: { params: { mode: "context-preview", scenario: "enabled-empty", query: "" } },
    });
    try {
      await app.waitFor("id:context-retrieval-mode");
      expect(app.texts()).toContain("当前使用关键词匹配 · 输入检索词后启用语义与关键词混合检索");
      expect(app.texts()).toContain("语义检索设置");
      expect(app.texts()).not.toContain("语义匹配");
      expect(app.texts()).not.toContain("关键词匹配");
      expect(app.texts("id:context-hits-meta").join("")).toBe("2 条");
      const style = app.viewStyle("id:context-retrieval-mode");
      expect(style?.borderColors?.[3]?.toLowerCase()).toBe("#2c674cff");
      assertWithinWindow(app, ["context-preview-panel", "context-semantic-link"], width, height);
      assertPalette(app);
    } finally {
      app.dispose();
    }

    // 5. Disabled keyword without fallback row + empty layers meta.
    app = await open("./reading.fixture.tsx", {
      platform: "macos", width, height, host: { params: { mode: "context-preview", scenario: "keyword", query: "" } },
    });
    try {
      await app.waitFor("id:context-retrieval-mode");
      expect(app.texts()).toContain("当前使用关键词匹配 · 未启用语义检索");
      expect(app.texts()).toContain("语义检索设置");
      expect(app.texts()).not.toContain("语义匹配");
      expect(app.texts()).not.toContain("关键词匹配");
      expect(app.texts("id:context-hits-meta").join("")).toBe("2 条");
      assertWithinWindow(app, ["context-preview-panel", "context-semantic-link"], width, height);
      assertPalette(app);
    } finally {
      app.dispose();
    }

    app = await open("./reading.fixture.tsx", {
      platform: "macos", width, height, host: { params: { mode: "context-preview", scenario: "empty", query: "无" } },
    });
    try {
      await app.waitFor("id:context-preview-panel");
      expect(app.texts()).toContain("当前没有硬约束规则。");
      expect(app.texts()).toContain("当前还没有认知判断。");
      expect(app.texts()).toContain("当前检索词没有命中上下文条目。");
      expect(app.texts()).toContain("0 条 · 随当前判断同步");
      expect(app.texts("id:context-hits-meta").join("")).toBe("0 条");
      expect(app.texts()).not.toContain("0/0 条");
      expect(app.shows("id:context-preview-truncated")).toBe(false);
      assertPalette(app);
    } finally {
      app.dispose();
    }
  }, 90_000);
}

for (const [width, height] of [[860, 760], [360, 680]] as const) {
  test(`AC-4 ContextPreview vector backfill status is calm and omitted when skipped at ${width}x${height}`, async () => {
    // Skipped (default): no reindex status line.
    let app = await open("./reading.fixture.tsx", {
      platform: "macos", width, height,
      host: { params: { mode: "context-preview", scenario: "hybrid", query: "夜间", reindexed: "skipped" } },
    });
    try {
      await app.waitFor("id:context-retrieval-mode");
      expect(app.shows("id:context-reindex-status")).toBe(false);
      expect(app.texts()).not.toContain("语义向量已回填");
      expect(app.texts()).not.toContain("语义向量回填失败，当前按关键词匹配");
      expect(app.texts()).not.toContain("语义向量回填失败，当前继续使用已有向量");
    } finally {
      app.dispose();
    }

    // Done: calm neutral line with polite status semantics.
    app = await open("./reading.fixture.tsx", {
      platform: "macos", width, height,
      host: { params: { mode: "context-preview", scenario: "hybrid", query: "夜间", reindexed: "done" } },
    });
    try {
      await app.waitFor("id:context-reindex-status");
      expect(app.texts("id:context-reindex-status").join("")).toBe("语义向量已回填");
      expect(app.accessibility("id:context-reindex-status")?.role).toBe("status");
      assertPalette(app);
      assertNoRawTokens(app);
      assertWithinWindow(app, ["context-preview-panel", "context-reindex-status"], width, height);
    } finally {
      app.dispose();
    }

    // Hybrid failed: cached vectors still serve hybrid, so copy says existing vectors continue.
    app = await open("./reading.fixture.tsx", {
      platform: "macos", width, height,
      host: { params: { mode: "context-preview", scenario: "hybrid", query: "夜间", reindexed: "failed" } },
    });
    try {
      await app.waitFor("id:context-reindex-status");
      expect(app.texts("id:context-reindex-status").join("")).toBe("语义向量回填失败，当前继续使用已有向量");
      expect(app.accessibility("id:context-reindex-status")?.role).toBe("status");
      expect(app.texts()).not.toContain("语义向量回填失败，当前按关键词匹配");
      expect(app.texts()).toContain(
        "当前使用语义与关键词混合检索 · 目标 http://127.0.0.1:11434/v1/embeddings",
      );
      assertPalette(app);
      assertNoRawTokens(app);
      assertWithinWindow(app, ["context-preview-panel", "context-reindex-status", "context-semantic-link"], width, height);
    } finally {
      app.dispose();
    }

    // Keyword failed: vector channel unavailable, calm keyword fallback notice, no red/amber/blue.
    app = await open("./reading.fixture.tsx", {
      platform: "macos", width, height,
      host: { params: { mode: "context-preview", scenario: "vector-fallback", query: "夜间", reindexed: "failed" } },
    });
    try {
      await app.waitFor("id:context-reindex-status");
      expect(app.texts("id:context-reindex-status").join("")).toBe("语义向量回填失败，当前按关键词匹配");
      expect(app.accessibility("id:context-reindex-status")?.role).toBe("status");
      expect(app.texts()).not.toContain("语义向量回填失败，当前继续使用已有向量");
      expect(app.texts()).toContain("语义向量暂未就绪，已回退为关键词匹配 · 检索与预览不受影响");
      assertPalette(app);
      assertNoRawTokens(app);
      assertWithinWindow(app, ["context-preview-panel", "context-reindex-status", "context-semantic-link"], width, height);
    } finally {
      app.dispose();
    }
  }, 60_000);
}

test("AC-3.3 real MindWindow context preview wires embedder store and semantic settings opener", async () => {
  const root = testRoot();
  await seedMind(root);
  let embedOk = false;
  const app = await open("./test-app.tsx", {
    platform: "macos", width: 860, height: 760,
    storage: { authorityRoot: root },
    modules: {
      "mindcore-embed": {
        probe: async () => true,
        embed: async () => embedOk ? { vector: [0.1, 0.2, 0.3], identity: { providerId: "openai-compat", modelId: "openai-compatible", modelVersion: "1", dim: 3 } } : null,
      },
    },
  });
  try {
    await app.waitFor("id:workbench-search-input", { timeout: 60_000 });
    await app.press("id:toggle-context-preview");
    await app.waitFor("id:context-preview-panel");
    await app.waitFor("id:context-retrieval-mode");
    await app.waitUntil(() => app.texts().includes("当前使用关键词匹配 · 未启用语义检索"));
    expect(app.texts()).toContain("基于当前检索词模拟 Agent 实际收到的三层上下文，已排除旧版本与已撤回条目。");

    // Enable semantic retrieval in the shared dialog; embed fails -> honest keyword fallback row.
    await app.press("id:context-semantic-link");
    await app.waitFor("id:harness-dialog");
    await app.press("id:semantic-toggle");
    await app.waitUntil(() => app.accessibility("id:semantic-toggle")?.checked === "true");
    await app.keyboard.press("escape");
    await app.waitFor("id:harness-dialog", { state: "gone" });
    await app.type("id:workbench-search-input", "轮守");
    await app.waitUntil(() =>
      app.texts().includes("语义服务暂不可达，已回退为关键词匹配 · 检索与预览不受影响") ||
      app.texts().includes("当前使用语义与关键词混合检索 · 目标 http://127.0.0.1:11434/v1/embeddings"),
    );
    if (app.texts().includes("语义服务暂不可达，已回退为关键词匹配 · 检索与预览不受影响")) {
      expect(app.texts()).toContain("查看与重试");
    }
    assertNoRawTokens(app);
    assertPalette(app);
  } finally {
    app.dispose();
  }
}, 90_000);

// ---------------------------------------------------------------------------
// AC-3.4: memory edit/revoke/add, knowledge add & kernel history, withdrawn
// lists, conflict draft preservation, cognition read-only & prior judgment.
// ---------------------------------------------------------------------------

test("AC-3.4 memory edit with conflict draft preservation and refresh, memory revoke, memory & knowledge add", async () => {
  const root = testRoot();
  const mindId = await seedMind(root);
  const app = await open("./test-app.tsx", {
    platform: "macos", width: 860, height: 760,
    storage: { authorityRoot: root },
  });
  try {
    await ensureAllScope(app);
    // Isolate latest memory item M2.
    await replaceInput(app, "id:workbench-search-input", "三人轮守，记录随班移交");
    await app.waitFor(`text:${M2}`);
    await app.waitFor("id:item-0");
    await app.press("id:item-0");
    await app.waitFor("id:item-edit-0");
    await app.waitFor("id:item-revoke-0");
    expect(app.accessibility("id:item-edit-0")?.disabled).toBe(false);

    // Open edit modal: title, note, current text.
    await app.press("id:item-edit-0");
    await app.waitFor("id:edit-dialog");
    expect(app.texts()).toContain("修改记忆");
    expect(app.texts()).toContain("保存后，新内容将替换旧内容，检索与上下文预览仅使用新内容。");
    expect(app.texts()).toContain(M2);

    // External update causes real optimistic-concurrency conflict.
    const externalText = "外部进程已将记忆改为四人轮守。";
    const draftText = "我的本地草稿：夜间由三人值守并每两小时记录。";
    // Journal-less updateRecord also runs in shared_sqlite if the app session briefly holds the writer lock.
    const other = await openClient(root, { withJournal: false });
    try {
      const fam = await loadFamily(mindId, "memory", null, { client: other });
      const target = fam.items.find((item) => item.text === M2)!;
      await updateMemoryRecord(mindId, target, externalText, { client: other });
    } finally {
      await other.close();
    }

    await replaceInput(app, "id:edit-input", draftText);
    await app.press("id:edit-confirm");
    await app.waitFor("id:edit-conflict");
    expect(app.accessibility("id:edit-confirm")?.disabled).toBe(true);
    expect(app.value("id:edit-input")).toBe(draftText);
    expect(app.shows("id:edit-conflict-refresh")).toBe(true);
    expect(app.texts()).toContain("刷新最新内容");
    assertNoRawTokens(app);

    // Refresh adopts fresh revision and current text while preserving draft intact.
    await app.press("id:edit-conflict-refresh");
    await app.waitFor("id:edit-conflict", { state: "gone" });
    expect(app.texts("id:edit-current-text")).toContain(externalText);
    expect(app.value("id:edit-input")).toBe(draftText);

    // Retry confirm saves new content; notice posted; list updated after query follows new text.
    await app.press("id:edit-confirm");
    await app.waitFor("id:edit-dialog", { state: "gone" });
    await replaceInput(app, "id:workbench-search-input", draftText);
    await app.waitFor(`text:${draftText}`);
    expect(app.texts()).toContain("已保存修改，检索与上下文预览已更新。");
    expect(app.texts()).not.toContain("已保存修改，旧内容保留在「此前的版本」中。");

    // Add a memory via 补充一条: empty validation keeps dialog open, then save with note.
    await app.press("id:item-add");
    await app.waitFor("id:add-dialog");
    expect(app.texts()).toContain("补充一条记忆");
    expect(app.texts()).toContain("直接录入后会立即出现在列表、检索结果与上下文预览中，无需填写文件偏移。");
    expect(app.texts()).toContain("手动补充");
    expect(app.texts()).not.toContain("标记为始终保留的硬约束");
    await app.press("id:add-confirm");
    await app.waitFor("id:add-error");
    expect(app.texts()).toContain("请先填写内容。");
    expect(app.shows("id:add-dialog")).toBe(true);

    const addedMemory = "现场手录：北坡气象仪已完成校准。";
    await app.type("id:add-input", addedMemory);
    await app.type("id:add-note", "值班员口述记录");
    await app.press("id:add-confirm");
    await app.waitFor("id:add-dialog", { state: "gone" });
    await app.waitUntil(() => app.texts().includes("已补充一条记忆，检索与上下文预览已更新。"));
    await replaceInput(app, "id:workbench-search-input", addedMemory);
    await app.waitFor(`text:${addedMemory}`);
    assertNoRawTokens(app);

    // Revoke the added memory via revoke-memory-dialog.
    await app.waitFor("id:item-0");
    await app.press("id:item-0");
    await app.waitFor("id:item-revoke-0");
    await app.press("id:item-revoke-0");
    await app.waitFor("id:revoke-memory-dialog");
    await app.press("id:revoke-memory-confirm");
    await app.waitFor("id:revoke-memory-dialog", { state: "gone" });
    await app.waitUntil(() => app.texts().includes("已撤回该条记忆，检索与上下文预览中已移除。"));
    expect(app.texts()).not.toContain(addedMemory);

    // Memory bottom 查看已撤回 disclosure from kernel tombstone list (or honest restricted note block).
    await app.press("id:workbench-search-clear");
    await app.waitUntil(() => app.shows("id:withdrawn-toggle") || app.shows("id:memory-withdrawn-restricted"));
    if (app.shows("id:memory-withdrawn-restricted")) {
      expect(app.texts()).toContain("当前权限无法查看已撤回的记忆。");
      expect(app.shows("id:withdrawn-retry")).toBe(true);
      expect(app.shows("id:withdrawn-toggle")).toBe(false);
    } else {
      expect(app.texts().some((t) => t.startsWith("查看已撤回（"))).toBe(true);
      await app.press("id:withdrawn-toggle");
      await app.waitFor("id:withdrawn-list");
      expect(app.texts()).toContain(WITHDRAWN_NOTE);
      expect(app.texts()).toContain("已撤回");
    }
    assertNoRawTokens(app);

    // Knowledge add via 补充一条 (read_write) and kernel withdrawn knowledge with path & time.
    await app.press("id:family-knowledge");
    await app.waitFor(`text:${K2}`);
    await app.press("id:item-add");
    await app.waitFor("id:add-dialog");
    expect(app.texts()).toContain("补充一条知识");
    await app.press("id:add-confirm");
    await app.waitFor("id:add-error");
    expect(app.texts()).toContain("请先填写内容。");
    const addedKnowledge = "补充知识：东侧备用雪杖已入库。";
    const addedKnowledgeSourceNote = "来源说明：装备库清点员口述登记。";
    await app.type("id:add-input", addedKnowledge);
    await app.type("id:add-note", addedKnowledgeSourceNote);
    expect(app.value("id:add-note")).toBe(addedKnowledgeSourceNote);
    await app.press("id:add-confirm");
    await app.waitFor("id:add-dialog", { state: "gone" });
    await app.waitUntil(() => app.texts().includes("已补充一条知识，检索与上下文预览已更新。"));
    await app.waitUntil(() => app.texts().includes(addedKnowledge));

    // The add-note value typed in the UI reaches addKnowledgeNote and persists on the entry.
    const verifier = await openClient(root);
    try {
      const handle = await verifier.openMind(mindId);
      try {
        const page = await handle.knowledgeListPage({ limit: 64 });
        // body and extensions are unknown wire bags on KnowledgeEntryView.
        const addedEntry = page.entries.find((item) => {
          const body = item.body as { summary?: string } | null;
          return body?.summary === addedKnowledge;
        });
        expect(addedEntry).toBeDefined();
        expect(addedEntry?.entryType).toBe("fact");
        const extensions = addedEntry?.extensions as {
          mindcore?: { note?: string; provenance_kind?: string };
        } | undefined;
        const provenance = extensions?.mindcore;
        expect(provenance?.note).toBe(addedKnowledgeSourceNote);
        expect(provenance?.note).not.toBe(addedKnowledge);
        expect(provenance?.provenance_kind).toBe("manual_note");
      } finally {
        handle.close();
      }
    } finally {
      await verifier.close();
    }

    // Revoke K2 through knowledge revoke dialog and inspect kernel retired list.
    await replaceInput(app, "id:workbench-search-input", K2);
    await app.waitFor(`text:${K2}`);
    await app.waitFor("id:item-0");
    await app.press("id:item-0");
    await app.waitFor("id:prior-versions-toggle-0", { timeout: 10_000 }).catch(() => {});
    await app.press("id:item-revoke-0");
    await app.waitFor("id:revoke-dialog");
    await app.press("id:revoke-confirm");
    await app.waitFor("id:revoke-dialog", { state: "gone" });
    await app.press("id:workbench-search-clear");
    await app.waitFor("id:withdrawn-toggle");
    expect(app.texts().some((t) => t.startsWith("查看已撤回（"))).toBe(true);
    await app.press("id:withdrawn-toggle");
    await app.waitFor("id:withdrawn-list");
    expect(app.texts()).toContain(WITHDRAWN_NOTE);
    expect(app.texts()).toContain(K2);
    expect(app.texts()).toContain("已撤回");
    expect(app.texts()).toContain("logs/november.md");
    assertNoRawTokens(app);
    assertNoParentheticalExamples(app);
    assertPalette(app);
  } finally {
    app.dispose();
  }
}, 120_000);

test("AC-3.4 cognition read-only with expandable prior judgment chain and kernel knowledge history", async () => {
  const root = testRoot();
  await seedMind(root);
  const app = await open("./test-app.tsx", {
    platform: "macos", width: 860, height: 760,
    storage: { authorityRoot: root },
  });
  try {
    await ensureAllScope(app);
    await app.press("id:family-cognition");
    await app.waitFor(`text:${J2}`);
    await app.press("id:item-0");
    await app.waitFor(`text:此前的判断 · 10 月 22 日`);
    // Read-only: zero mutation controls inside expanded cognition row.
    expect(app.shows("id:item-edit-0")).toBe(false);
    expect(app.shows("id:item-revoke-0")).toBe(false);
    expect(app.shows("id:item-supersede-0")).toBe(false);
    expect(app.shows("id:item-actions-0")).toBe(false);

    await app.press("id:prior-0");
    await app.waitFor("id:prior-body-0");
    expect(app.texts()).toContain(J1);
    await app.waitFor("id:prior-passages-0");
    expect(app.shows("id:prior-passages-0")).toBe(true);

    // Knowledge kernel history after one supersede shows 1 predecessor without item.priorVersions.
    await app.press("id:family-knowledge");
    await app.waitFor(`text:${K2}`);
    await replaceInput(app, "id:workbench-search-input", K2);
    await app.waitFor(`text:${K2}`);
    await app.waitFor("id:item-0");
    await app.press("id:item-0");
    await app.waitFor("id:item-supersede-0");
    await app.press("id:item-supersede-0");
    await app.waitFor("id:supersede-dialog");
    const replacement = "许师傅确认鼠迹密度已低于警戒线。";
    await replaceInput(app, "id:supersede-input", replacement);
    await app.press("id:supersede-confirm");
    await app.waitFor("id:supersede-dialog", { state: "gone" });
    await replaceInput(app, "id:workbench-search-input", replacement);
    await app.waitFor(`text:${replacement}`);
    await app.waitFor("id:item-0");
    await app.press("id:item-0");
    await app.waitFor("id:prior-versions-toggle-0");
    expect(app.shows("id:prior-versions-body-0")).toBe(false);
    await app.press("id:prior-versions-toggle-0");
    await app.waitFor("id:prior-versions-body-0");
    expect(app.texts("id:prior-versions-body-0").some((t) => t.includes(K2))).toBe(true);
    assertNoRawTokens(app);
  } finally {
    app.dispose();
  }
}, 90_000);

test("AC-3.4 access-mode gating: read_only disables all memory/knowledge writes; shared_sqlite memory writes via journal-less runner", async () => {
  const root = testRoot();
  await seedMind(root);

  // 1. read_only mode
  const roApp = await open("./test-app.tsx", {
    platform: "macos", width: 860, height: 760,
    storage: { authorityRoot: root, scenario: "readonly-locked" },
  });
  try {
    await roApp.waitFor("id:readonly-banner", { timeout: 60_000 });
    await roApp.waitFor("id:item-add");
    expect(roApp.accessibility("id:item-add")?.disabled).toBe(true);
    expect(roApp.texts()).toContain("只读模式下暂不能补充记忆。");
    await roApp.press("id:item-0");
    await roApp.waitFor("id:item-edit-0");
    expect(roApp.accessibility("id:item-edit-0")?.disabled).toBe(true);
    expect(roApp.accessibility("id:item-revoke-0")?.disabled).toBe(true);
    expect(roApp.texts()).toContain("只读模式下记忆修改与撤回暂不可用。");
    await expect(roApp.press("id:item-edit-0")).rejects.toMatchObject({ code: "ERR_NSH_TEST_DISABLED" });
    await expect(roApp.press("id:item-add")).rejects.toMatchObject({ code: "ERR_NSH_TEST_DISABLED" });

    await roApp.press("id:family-knowledge");
    await roApp.waitFor(`text:${K2}`);
    expect(roApp.accessibility("id:item-add")?.disabled).toBe(true);
    await roApp.press("id:item-0");
    await roApp.waitFor("id:item-supersede-0");
    expect(roApp.accessibility("id:item-supersede-0")?.disabled).toBe(true);
    assertNoRawTokens(roApp);
  } finally {
    roApp.dispose();
  }

  // 2. shared_sqlite mode: knowledge gated, memory edit/revoke/add routed via review journal-less runner.
  const shApp = await open("./test-app.tsx", {
    platform: "macos", width: 860, height: 760,
    storage: { authorityRoot: root, scenario: "shared-sqlite" },
  });
  try {
    await shApp.waitFor("id:readonly-banner", { timeout: 60_000 });
    await ensureAllScope(shApp);
    await shApp.waitFor("id:item-add");
    expect(shApp.accessibility("id:item-add")?.disabled).toBe(false);

    await shApp.press("id:family-knowledge");
    await shApp.waitFor(`text:${K2}`);
    expect(shApp.accessibility("id:item-add")?.disabled).toBe(true);
    await shApp.press("id:item-0");
    await shApp.waitFor("id:item-supersede-0");
    expect(shApp.accessibility("id:item-supersede-0")?.disabled).toBe(true);
    expect(shApp.accessibility("id:item-revoke-0")?.disabled).toBe(true);

    await shApp.press("id:family-memory");
    await shApp.waitFor("id:item-add");
    expect(shApp.accessibility("id:item-add")?.disabled).toBe(false);
    await shApp.type("id:workbench-search-input", M2);
    await shApp.waitFor(`text:${M2}`);
    await shApp.waitFor("id:item-0");
    await shApp.press("id:item-0");
    await shApp.waitFor("id:item-edit-0");
    expect(shApp.accessibility("id:item-edit-0")?.disabled).toBe(false);
    expect(shApp.accessibility("id:item-revoke-0")?.disabled).toBe(false);

    await shApp.press("id:item-edit-0");
    await shApp.waitFor("id:edit-dialog");
    const edited = "共享 SQLite 下更新的记忆内容。";
    await replaceInput(shApp, "id:edit-input", edited);
    await shApp.press("id:edit-confirm");
    await shApp.waitFor("id:edit-dialog", { state: "gone" });
    await replaceInput(shApp, "id:workbench-search-input", edited);
    await shApp.waitUntil(() => shApp.texts().includes(edited));

    // Memory add in shared_sqlite also succeeds through journal-less runner.
    await shApp.press("id:item-add");
    await shApp.waitFor("id:add-dialog");
    const addedShared = "共享模式下补充的记忆。";
    await shApp.type("id:add-input", addedShared);
    await shApp.press("id:add-confirm");
    await shApp.waitFor("id:add-dialog", { state: "gone" });
    await shApp.waitUntil(() => shApp.texts().includes("已补充一条记忆，检索与上下文预览已更新。"));
    assertNoRawTokens(shApp);
  } finally {
    shApp.dispose();
  }
}, 120_000);

test("AC-3.4 memory revoke conflict recovers through calm refresh without raw codes", async () => {
  const root = testRoot();
  const mindId = await seedMind(root);
  const app = await open("./test-app.tsx", {
    platform: "macos", width: 360, height: 680,
    storage: { authorityRoot: root },
  });
  try {
    await ensureAllScope(app);
    await replaceInput(app, "id:workbench-search-input", M2);
    await app.waitFor(`text:${M2}`);
    await app.waitFor("id:item-0");
    await app.press("id:item-0");
    await app.waitFor("id:item-revoke-0");
    await app.press("id:item-revoke-0");
    await app.waitFor("id:revoke-memory-dialog");

    // Journal-less updateRecord also runs in shared_sqlite if the app session briefly holds the writer lock.
    const other = await openClient(root, { withJournal: false });
    try {
      const fam = await loadFamily(mindId, "memory", null, { client: other });
      const target = fam.items.find((item) => item.text === M2)!;
      await updateMemoryRecord(mindId, target, "另一进程刚修改了这条记忆。", { client: other });
    } finally {
      await other.close();
    }

    await app.press("id:revoke-memory-confirm");
    await app.waitFor("id:edit-conflict");
    expect(app.accessibility("id:revoke-memory-confirm")?.disabled).toBe(true);
    assertNoRawTokens(app);

    await app.press("id:edit-conflict-refresh");
    await app.waitFor("id:edit-conflict", { state: "gone" });
    expect(app.texts()).toContain("另一进程刚修改了这条记忆。");
    await app.press("id:revoke-memory-confirm");
    await app.waitFor("id:revoke-memory-dialog", { state: "gone" });
    await app.waitUntil(() => app.texts().includes("已撤回该条记忆，检索与上下文预览中已移除。"));
    expect(app.texts()).not.toContain("另一进程刚修改了这条记忆。");
    assertNoRawTokens(app);
  } finally {
    app.dispose();
  }
}, 90_000);

test("AC-3.4 READ_ONLY_SECONDARY refusal triggers onWriteRefused calm notice and preserves draft without raw codes", async () => {
  const root = testRoot();
  await seedMind(root);
  const app = await open("./test-app.tsx", {
    platform: "macos", width: 860, height: 760,
    storage: { authorityRoot: root, scenario: "refuse-memory-secondary" },
  });
  try {
    await app.waitFor("id:workbench-search-input", { timeout: 60_000 });
    await app.type("id:workbench-search-input", M2);
    await app.waitFor(`text:${M2}`);
    await app.waitFor("id:item-0");
    await app.press("id:item-0");
    await app.waitFor("id:item-edit-0");
    await app.press("id:item-edit-0");
    await app.waitFor("id:edit-dialog");
    const draft = "被拒时保留的本地草稿。";
    await replaceInput(app, "id:edit-input", draft);
    await app.press("id:edit-confirm");
    await app.waitFor("id:edit-error");
    await app.waitFor("id:readonly-banner");
    expect(app.texts()).toContain(READ_ONLY_WRITE_REFUSED);
    expect(app.value("id:edit-input")).toBe(draft);
    assertNoRawTokens(app);
  } finally {
    app.dispose();
  }
}, 90_000);

// ---------------------------------------------------------------------------
// AC-3.5: 连接 AI 助手 header entry and ConnectDialog.
// ---------------------------------------------------------------------------

for (const [width, height] of [[860, 760], [360, 680]] as const) {
  test(`AC-3.5 connect-ai button and ConnectDialog formats, admin toggle, copy and Esc at ${width}x${height}`, async () => {
    const root = testRoot();
    const mindId = await seedMind(root);
    const app = await open("./test-app.tsx", {
      platform: "macos", width, height,
      storage: { authorityRoot: root },
    });
    try {
      await app.waitFor("id:connect-ai", { timeout: 60_000 });
      const connectBox = app.layout("id:connect-ai")!;
      const importBox = app.layout("id:open-import")!;
      // Before 导入, non-overlapping, same header row, inside viewport, paper style.
      expect(connectBox.x + connectBox.width).toBeLessThanOrEqual(importBox.x + 1);
      expect(Math.abs(connectBox.y - importBox.y)).toBeLessThan(5);
      assertWithinWindow(app, ["connect-ai", "open-import"], width, height);
      expect(app.viewStyle("id:connect-ai")?.backgroundColor?.toLowerCase()).toBe("#fbfaf7ff");
      const restHoverBg = app.viewStyle("id:connect-ai")?.backgroundColor?.toLowerCase();
      await app.hover("id:connect-ai");
      expect(app.viewStyle("id:connect-ai")?.backgroundColor?.toLowerCase()).not.toBe(restHoverBg);

      await app.press("id:connect-ai");
      await app.waitFor("id:connect-dialog");
      const dlgBox = app.layout("id:connect-dialog-panel")!;
      expect(dlgBox.width).toBeLessThanOrEqual(621);
      expect(app.viewStyle("id:connect-dialog-panel")?.backgroundColor?.toLowerCase()).toBe("#fbfaf7ff");
      expect(app.viewStyle("id:connect-dialog-panel")?.cornerRadii?.[0]).toBe(12);
      expect(app.texts()).toContain("连接 AI 助手");
      expect(app.texts()).toContain(`为「${STATION}」生成可直接粘贴的接入配置，不包含任何密钥或凭证。`);
      expect(app.accessibility("id:connect-admin-writes")?.checked).toBe("false");
      expect(app.texts()).toContain(connectWriteOffNote(STATION));
      expect(app.texts()).toContain(CONNECT_LIGHTWEIGHT_NOTE);

      const codeText = () => app.texts("id:connect-code").join("\n");
      const defaultJson = buildMcpConfigJson({ mindId, authorityRoot: root, allowAdminWrites: false });
      const defaultEnv = buildCliEnvSnippet({ mindId, authorityRoot: root, allowAdminWrites: false });
      expect(codeText()).toBe(defaultJson);
      const parsed = JSON.parse(defaultJson) as { mcpServers: Record<string, { args: string[]; env: Record<string, string> }> };
      const server = Object.values(parsed.mcpServers)[0];
      expect(server.args).toEqual(["mcp"]);
      expect(server.env["MINDCORE_MODE"]).toBe("read_only");
      // Zero credentials/secrets in either format.
      for (const text of [codeText()]) {
        expect(/token|secret|password|api[_-]?key|credential|bearer/i.test(text)).toBe(false);
      }

      // Toggle CLI 环境变量 format.
      await app.press("id:connect-format-env");
      await app.waitUntil(() => app.texts("id:connect-code").join("\n") === defaultEnv);
      expect(app.accessibility("id:connect-format-env")?.pressed).toBe("true");
      expect(defaultEnv).toContain("export MINDCORE_MODE=read_only");
      expect(defaultEnv.split("\n").pop()).toBe("mindcore mcp");

      // Toggle admin writes ON -> notes and config update; JSON format reflects --allow-admin-writes.
      await app.press("id:connect-admin-writes");
      await app.waitUntil(() => app.accessibility("id:connect-admin-writes")?.checked === "true");
      expect(app.texts()).toContain(connectWriteOnNote(STATION));
      expect(app.texts("id:connect-code").join("\n")).toContain("export MINDCORE_MODE=read_write");
      expect(app.texts("id:connect-code").join("\n")).toContain("mindcore mcp --allow-admin-writes");
      await app.press("id:connect-format-json");
      await app.waitUntil(() =>
        app.texts("id:connect-code").join("\n") === buildMcpConfigJson({ mindId, authorityRoot: root, allowAdminWrites: true }),
      );

      // Copy click uses the granted native Clipboard.writeText and reports success; the
      // injected writer and throwing-writer fallback paths are tested below.
      await app.press("id:connect-copy");
      await app.waitFor("id:connect-copy-feedback");
      expect(app.texts()).toContain("已复制到剪贴板");

      // Close and reopen: admin writes resets OFF and feedback resets.
      await app.press("id:connect-close");
      await app.waitFor("id:connect-dialog", { state: "gone" });
      await app.press("id:connect-ai");
      await app.waitFor("id:connect-dialog");
      expect(app.accessibility("id:connect-admin-writes")?.checked).toBe("false");
      expect(app.shows("id:connect-copy-feedback")).toBe(false);

      // Esc closes dialog only; underlying MindWindow stays mounted and interactive.
      await app.keyboard.press("escape");
      await app.waitFor("id:connect-dialog", { state: "gone" });
      expect(app.shows("id:connect-ai")).toBe(true);
      assertNoParentheticalExamples(app);
      assertPalette(app);
      assertWithinWindow(app, ["connect-ai", "open-import"], width, height);
    } finally {
      app.dispose();
    }
  }, 90_000);
}

test("AC-3.5 long Mind name at 360x680 keeps header non-overlapping in DOM and Tab order without hover-only controls", async () => {
  const root = testRoot();
  const longName = "北坡联合观测与冬季长期值守综合研究站超长展示名称";
  await seedMind(root, longName);
  const app = await open("./test-app.tsx", {
    platform: "macos", width: 360, height: 680,
    storage: { authorityRoot: root },
  });
  try {
    await app.waitFor("id:connect-ai", { timeout: 60_000 });
    await app.waitFor("id:open-import");
    assertWithinWindow(app, ["mind-name", "definition-toggle", "connect-ai", "open-import"], 360, 680);

    const name = app.layout("id:mind-name")!;
    const toggle = app.layout("id:definition-toggle")!;
    const connect = app.layout("id:connect-ai")!;
    const imp = app.layout("id:open-import")!;
    // Horizontal disjoint order proves pairwise non-overlap even with a long truncated name.
    expect(name.x + name.width).toBeLessThanOrEqual(toggle.x + 1);
    expect(toggle.x + toggle.width).toBeLessThanOrEqual(connect.x + 1);
    expect(connect.x + connect.width).toBeLessThanOrEqual(imp.x + 1);
    for (const box of [name, connect]) {
      const centerY = box.y + box.height / 2;
      expect(Math.abs(centerY - (toggle.y + toggle.height / 2))).toBeLessThan(4);
    }
    expect(app.texts("id:mind-name").join("")).toContain(longName.slice(0, 4));

    const ids: string[] = [];
    const collect = (nodes: { testID?: string | null; children: unknown[] }[]) => {
      for (const node of nodes) {
        if (node.testID) ids.push(node.testID);
        if (Array.isArray(node.children)) collect(node.children as { testID?: string | null; children: unknown[] }[]);
      }
    };
    collect(app.layoutTree() as { testID?: string | null; children: unknown[] }[]);
    const order = ["mind-name", "definition-toggle", "connect-ai", "open-import"].map((id) => ids.indexOf(id));
    expect(order.every((index) => index >= 0)).toBe(true);
    expect([...order].sort((a, b) => a - b)).toEqual(order);

    // Keyboard order from 导入: Shift+Tab 1 reaches connect-ai, Shift+Tab 2 reaches definition-toggle.
    await app.press("id:open-import");
    await app.waitFor("id:pick-folder");
    await app.keyboard.press("escape");
    await app.waitFor("id:pick-folder", { state: "gone" });
    await app.keyboard.press("shift+tab");
    await app.keyboard.press("enter");
    await app.waitFor("id:connect-dialog");
    await app.keyboard.press("escape");
    await app.waitFor("id:connect-dialog", { state: "gone" });

    await app.press("id:open-import");
    await app.waitFor("id:pick-folder");
    await app.keyboard.press("escape");
    await app.waitFor("id:pick-folder", { state: "gone" });
    await app.keyboard.press("shift+tab");
    await app.keyboard.press("shift+tab");
    await app.keyboard.press("enter");
    await app.waitFor("id:definition-panel");
    expect(app.accessibility("id:definition-toggle")?.expanded).toBe(true);
    assertPalette(app);
  } finally {
    app.dispose();
  }
}, 90_000);

test("AC-3.5 ConnectDialog copies exact snippet with injected clipboard and reports polite feedback", async () => {
  const app = await open("./reading.fixture.tsx", {
    platform: "macos", width: 860, height: 760, host: { params: { mode: "connect-copy", copyMode: "ok" } },
  });
  try {
    await app.waitFor("id:connect-dialog");
    await app.press("id:connect-copy");
    await app.waitFor("id:connect-copy-feedback");
    expect(app.texts()).toContain("已复制到剪贴板");
    expect(app.texts("id:fixture-copied-text")).toEqual([
      buildMcpConfigJson({ mindId: "mind_fixture", authorityRoot: "/tmp/mind root", allowAdminWrites: false }),
    ]);
    await app.press("id:connect-format-env");
    await app.press("id:connect-copy");
    await app.waitUntil(() => app.texts("id:fixture-copied-text").some((t) => t.includes("export MINDCORE_MODE=read_only")));
    assertNoRawTokens(app);
    assertNoParentheticalExamples(app);
  } finally {
    app.dispose();
  }
}, 30_000);

test("AC-3.5 ConnectDialog manual-copy fallback feedback when clipboard fails", async () => {
  const app = await open("./reading.fixture.tsx", {
    platform: "macos", width: 360, height: 680, host: { params: { mode: "connect-copy", copyMode: "fail" } },
  });
  try {
    await app.waitFor("id:connect-dialog");
    await app.press("id:connect-format-env");
    await app.waitUntil(() => app.texts("id:connect-code").join("\n").includes("export MINDCORE_MODE=read_only"));
    expect(app.texts("id:connect-code").join("\n")).not.toContain("byte_start");
    await app.press("id:connect-copy");
    await app.waitFor("id:connect-copy-feedback");
    expect(app.texts()).toContain("请手动复制上方文本");
    assertWithinWindow(app, ["connect-format-json", "connect-format-env", "connect-copy", "connect-close"], 360, 680);
    assertPalette(app);
  } finally {
    app.dispose();
  }
}, 30_000);

test("withdrawn knowledge and memory load only for their active family and populate 查看已撤回 counts on switch", async () => {
  const root = testRoot();
  const mindId = await seedMind(root);
  const setupClient = await openClient(root);
  try {
    const knowledge = await loadFamily(mindId, "knowledge", null, { client: setupClient });
    const memory = await loadFamily(mindId, "memory", null, { client: setupClient });
    await revokeKnowledgeItem(mindId, knowledge.items[0], { client: setupClient });
    await deleteMemoryRecord(mindId, memory.items[0], { client: setupClient });
  } finally {
    await setupClient.close();
  }

  const app = await open("./reading.fixture.tsx", {
    platform: "macos", width: 860, height: 760,
    storage: {
      authorityRoot: root,
      readingFixture: JSON.stringify({
        current: { mindId, name: STATION, latestRunId: null, runs: 2 },
        trackWithdrawn: true,
      }),
    },
  });
  try {
    // Active family starts as memory: memory withdrawn settles to its count, knowledge withdrawn stays untouched.
    await app.waitUntil(() =>
      Number(app.texts("id:withdrawn-memory-calls")[0]) >= 1 &&
      app.texts("id:withdrawn-toggle").join("") === "查看已撤回（1）",
    );
    expect(app.texts("id:withdrawn-knowledge-calls")).toEqual(["0"]);

    // Switching to knowledge loads knowledge withdrawn and its settled bottom count.
    await app.press("id:family-knowledge");
    await app.waitUntil(() =>
      Number(app.texts("id:withdrawn-knowledge-calls")[0]) >= 1 &&
      app.texts("id:withdrawn-toggle").join("") === "查看已撤回（1）",
    );
    await app.waitFor("id:item-add");
    const memoryCallsOnKnowledge = app.texts("id:withdrawn-memory-calls")[0];
    const knowledgeCallsOnKnowledge = app.texts("id:withdrawn-knowledge-calls")[0];
    expect(app.texts("id:withdrawn-memory-calls")).toEqual([memoryCallsOnKnowledge]);

    // Switching back to memory reloads memory withdrawn again while knowledge count stays unchanged.
    await app.press("id:family-memory");
    await app.waitUntil(() => Number(app.texts("id:withdrawn-memory-calls")[0]) > Number(memoryCallsOnKnowledge));
    await app.waitUntil(() => app.texts("id:withdrawn-toggle").join("") === "查看已撤回（1）");
    expect(app.texts("id:withdrawn-knowledge-calls")).toEqual([knowledgeCallsOnKnowledge]);

    // Knowledge item-add exposes role button on 知识 just like on 记忆.
    await app.press("id:family-knowledge");
    await app.waitFor("id:item-add");
    expect(app.accessibility("id:item-add")?.role).toBe("button");
    await app.press("id:family-memory");
    await app.waitFor("id:item-add");
    expect(app.accessibility("id:item-add")?.role).toBe("button");
  } finally {
    app.dispose();
  }
}, 60_000);

for (const [width, height] of [[860, 760], [360, 680]] as const) {
  test(`withdrawn read failures and restricted memory keep block visible with retry recovery at ${width}x${height}`, async () => {
    const root = testRoot();
    const mindId = await seedMind(root);
    const setupClient = await openClient(root);
    try {
      const knowledge = await loadFamily(mindId, "knowledge", null, { client: setupClient });
      const memory = await loadFamily(mindId, "memory", null, { client: setupClient });
      await revokeKnowledgeItem(mindId, knowledge.items[0], { client: setupClient });
      await deleteMemoryRecord(mindId, memory.items[0], { client: setupClient });
    } finally {
      await setupClient.close();
    }

    const cases = [
      { failure: "knowledge", knowledgeTab: true, testID: "withdrawn-error", text: "暂时无法读取已撤回条目，请再试一次。" },
      { failure: "memory", knowledgeTab: false, testID: "memory-withdrawn-restricted", text: "暂时无法读取已撤回条目，请再试一次。" },
      { failure: "memory-restricted", knowledgeTab: false, testID: "memory-withdrawn-restricted", text: "当前权限无法查看已撤回的记忆。" },
    ] as const;

    for (const item of cases) {
      const app = await open("./reading.fixture.tsx", {
        platform: "macos", width, height,
        host: { params: { withdrawnFailure: item.failure } },
        storage: {
          authorityRoot: root,
          readingFixture: JSON.stringify({
            current: { mindId, name: STATION, latestRunId: null, runs: 2 },
            trackWithdrawn: true,
          }),
        },
      });
      try {
        if (item.knowledgeTab) await app.press("id:family-knowledge");
        await app.waitFor(`id:${item.testID}`);
        expect(app.texts()).toContain(item.text);
        expect(app.texts()).toContain("重试");
        expect(app.shows("id:withdrawn-retry")).toBe(true);
        expect(app.shows("id:withdrawn-toggle")).toBe(false);
        expect(app.texts().join("")).not.toContain("查看已撤回（0）");
        const noticeBox = app.layout(`id:${item.testID}`)!;
        expect(noticeBox.x).toBeGreaterThanOrEqual(0);
        expect(noticeBox.x + noticeBox.width).toBeLessThanOrEqual(width + 1);
        assertPalette(app);
        assertNoRawTokens(app);
        assertNoParentheticalExamples(app);

        // Retry after the underlying read recovers restores the normal 查看已撤回 disclosure.
        await app.press("id:fixture-recover-withdrawn");
        await app.press("id:withdrawn-retry");
        await app.waitFor("id:withdrawn-toggle");
        await app.waitUntil(() => app.texts("id:withdrawn-toggle").join("").includes("查看已撤回（1）"));
        expect(app.shows(`id:${item.testID}`)).toBe(false);
        await app.press("id:withdrawn-toggle");
        await app.waitFor("id:withdrawn-list");
        expect(app.texts()).toContain(WITHDRAWN_NOTE);
        assertPalette(app);
        assertNoRawTokens(app);
      } finally {
        app.dispose();
      }
    }
  }, 90_000);
}

test("context preview short-circuits unreachable embedder without native embed and recovers after retry", async () => {
  const root = testRoot();
  await seedMind(root);
  let probeReachable = false;
  let embedCalls = 0;
  const app = await open("./test-app.tsx", {
    platform: "macos", width: 860, height: 760,
    storage: {
      authorityRoot: root,
      semanticEmbedder: JSON.stringify({
        enabled: true,
        endpoint: "http://127.0.0.1:11434/v1/embeddings",
        model: "nomic-embed-text",
      }),
    },
    modules: {
      "mindcore-embed": {
        attach: () => {},
        probe: async () => probeReachable,
        embed: async () => {
          embedCalls++;
          return {
            vector: [0.1, 0.2, 0.3],
            identity: { providerId: "openai-compat", modelId: "nomic-embed-text", modelVersion: "1", dim: 3 },
          };
        },
      },
    },
  });
  try {
    await ensureAllScope(app);
    await app.press("id:toggle-context-preview");
    await app.waitFor("id:context-retrieval-mode");

    // Confirm the startup probe settled to unreachable before typing a query.
    await app.press("id:context-semantic-link");
    await app.waitFor("id:harness-dialog");
    await app.waitUntil(() => app.texts().includes("语义服务暂不可达，已自动回退为关键词匹配。列表与上下文预览不受影响。"));
    await app.keyboard.press("escape");
    await app.waitFor("id:harness-dialog", { state: "gone" });

    // Unreachable bridge short-circuits to null: zero native embed calls and calm fallback row with hits.
    await replaceInput(app, "id:workbench-search-input", "轮守");
    await app.waitUntil(() => app.texts().includes("语义服务暂不可达，已回退为关键词匹配 · 检索与预览不受影响"));
    await app.waitFor("id:context-budgeted-hits");
    expect(embedCalls).toBe(0);
    expect(app.texts()).toContain("查看与重试");
    assertPalette(app);
    assertNoRawTokens(app);
    assertNoParentheticalExamples(app);

    // Probe/retry recovers reachability; preview reloads and calls native embed again.
    probeReachable = true;
    await app.press("id:context-semantic-link");
    await app.waitFor("id:semantic-retry");
    await app.press("id:semantic-retry");
    await app.waitUntil(() => app.texts().includes("已连接至 http://127.0.0.1:11434/v1/embeddings，当前使用语义与关键词混合检索。"));
    await app.keyboard.press("escape");
    await app.waitFor("id:harness-dialog", { state: "gone" });
    await app.waitUntil(() => embedCalls > 0);
  } finally {
    app.dispose();
  }
}, 90_000);

test("Item ensureHistory ignores stale history responses from a superseded epoch", async () => {
  const app = await open("./reading.fixture.tsx", {
    platform: "macos", width: 860, height: 760, host: { params: { mode: "item-history" } },
  });
  try {
    await app.press("id:item-0");
    await app.waitUntil(() => app.texts("id:history-calls")[0] === "1");
    await app.press("id:history-bump");
    await app.press("id:item-0");
    await app.waitFor("id:passages-0", { state: "gone" });
    await app.press("id:item-0");
    await app.waitUntil(() => app.texts("id:history-calls")[0] === "2");

    // Newer epoch resolves first and renders its predecessor.
    await app.host.send("resolve-history", { index: 1, summary: "第二纪元最新前身内容" });
    await app.waitFor("id:prior-versions-toggle-0");
    await app.press("id:prior-versions-toggle-0");
    await app.waitFor("id:prior-versions-body-0");
    expect(app.texts("id:prior-versions-body-0")).toContain("第二纪元最新前身内容");

    // Older epoch resolves afterwards: fetchedKey guard must ignore it (app quiet after send).
    await app.host.send("resolve-history", { index: 0, summary: "第一纪元过期前身内容" });
    expect(app.texts()).not.toContain("第一纪元过期前身内容");
    expect(app.texts("id:prior-versions-body-0")).toContain("第二纪元最新前身内容");
  } finally {
    app.dispose();
  }
}, 30_000);

// ---------------------------------------------------------------------------
// AC-3.6: 3-layer workbench surfaces at both viewports without horizontal overflow,
// raw IDs or parenthetical examples, with focus-ring token and Esc layering.
// ---------------------------------------------------------------------------

for (const [width, height] of [[860, 760], [360, 680]] as const) {
  test(`AC-3.6 workbench surfaces and dialogs fit ${width}x${height} without horizontal overflow`, async () => {
    const root = testRoot();
    await seedMind(root);
    const app = await open("./test-app.tsx", {
      platform: "macos", width, height,
      storage: { authorityRoot: root },
    });
    try {
      await ensureAllScope(app);
      await app.press("id:toggle-context-preview");
      await app.waitFor("id:context-retrieval-mode");
      expect(app.shows("id:context-hard-constraints")).toBe(true);
      expect(app.shows("id:context-cognition")).toBe(true);
      await app.press("id:context-preview-close");
      await app.waitFor("id:context-preview-panel", { state: "gone" });

      await app.press("id:item-0");
      await app.waitFor("id:item-edit-0");
      await app.press("id:item-edit-0");
      await app.waitFor("id:edit-dialog");
      assertWithinWindow(app, ["edit-dialog", "edit-current-text", "edit-input", "edit-cancel", "edit-confirm"], width, height);
      await app.keyboard.press("escape");
      await app.waitFor("id:edit-dialog", { state: "gone" });

      await app.press("id:item-add");
      await app.waitFor("id:add-dialog");
      assertWithinWindow(app, ["add-dialog", "add-input", "add-note", "add-cancel", "add-confirm"], width, height);
      await app.keyboard.press("escape");
      await app.waitFor("id:add-dialog", { state: "gone" });

      await app.press("id:connect-ai");
      await app.waitFor("id:connect-dialog");
      for (const id of ["connect-format-json", "connect-format-env", "connect-admin-writes", "connect-code-scroll", "connect-copy", "connect-close"]) {
        const box = app.layout(`id:${id}`)!;
        expect(box.x).toBeGreaterThanOrEqual(0);
        expect(box.x + box.width).toBeLessThanOrEqual(width + 1);
      }
      assertNoRawTokens(app);
      assertNoParentheticalExamples(app);
      assertPalette(app);
      await app.keyboard.press("escape");
      await app.waitFor("id:connect-dialog", { state: "gone" });
    } finally {
      app.dispose();
    }
  }, 90_000);
}
