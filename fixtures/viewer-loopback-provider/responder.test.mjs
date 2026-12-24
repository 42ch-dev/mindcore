// Scoped checks for the test-only annotated loopback provider. Every expected
// result is read back against the author-reviewed corpus the public baseline
// test loads, and every server check takes an ephemeral port: the fixed echo
// proof keeps 127.0.0.1:43119 to itself.
import { describe, expect, test } from "bun:test";
import { spawnSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import {
  ANNOTATED_MODEL,
  ANNOTATION_ROOT,
  METHODOLOGY,
  answerCompletion,
  loadCorpus,
  resolveDocuments,
} from "./responder.mjs";
import { FIXED_RESPONSE, LOOPBACK_PORT, startLoopbackProvider } from "./server.mjs";

const corpus = loadCorpus();
const annotation = corpus.annotation;

function documentOf(id) {
  const document = annotation.documents.find((candidate) => candidate.id === id);
  if (!document) throw new Error(`document ${id} is not annotated`);
  return document;
}

function itemOf(id) {
  const item = annotation.items.find((candidate) => candidate.id === id);
  if (!item) throw new Error(`item ${id} is not annotated`);
  return item;
}

function judgmentOf(id) {
  const judgment = annotation.judgments.find((candidate) => candidate.id === id);
  if (!judgment) throw new Error(`judgment ${id} is not annotated`);
  return judgment;
}

function judgmentByText(text) {
  const judgment = annotation.judgments.find((candidate) => candidate.text === text);
  if (!judgment) throw new Error(`judgment ${text} is not annotated`);
  return judgment;
}

function spanOf(id) {
  for (const document of annotation.documents) {
    const span = document.spans.find((candidate) => candidate.id === id);
    if (span) return span;
  }
  throw new Error(`span ${id} is not annotated`);
}

const spanText = (id) => spanOf(id).text;

function spanDocument(id) {
  for (const document of annotation.documents) {
    if (document.spans.some((candidate) => candidate.id === id)) return document.id;
  }
  throw new Error(`span ${id} is not annotated`);
}

function targetOf(id) {
  let judgment = judgmentOf(id);
  while (judgment.supersedes != null) {
    judgment = judgmentOf(judgment.supersedes);
  }
  return judgment.id;
}

function perspectiveOf(id) {
  const view = annotation.views.find((candidate) => candidate.id === id);
  if (!view) throw new Error(`view ${id} is not annotated`);
  return { name: view.name, tags: view.tags, description: view.description, aliases: view.aliases };
}

function frame(members) {
  return {
    instructions: "answer the one role frame",
    output_schema: { type: "object" },
    ...members,
  };
}

function completion(frameValue, extra = {}) {
  return {
    model: ANNOTATED_MODEL,
    messages: [{ role: "user", content: [{ type: "text", text: JSON.stringify(frameValue) }] }],
    ...extra,
  };
}

function answer(body, options = {}) {
  const outcome = answerCompletion(
    corpus,
    typeof body === "string" ? body : JSON.stringify(body),
    options,
  );
  if (!outcome.ok) throw new Error(`the provider refused: ${outcome.reason}`);
  return JSON.parse(outcome.text);
}

function refusal(body, options = {}) {
  const outcome = answerCompletion(
    corpus,
    typeof body === "string" ? body : JSON.stringify(body),
    options,
  );
  expect(outcome.ok).toBe(false);
  return outcome.reason ?? "";
}

function accessFrame(viewId, documentId) {
  const document = documentOf(documentId);
  const text = fs.readFileSync(path.join(ANNOTATION_ROOT, document.file), "utf8");
  return frame({
    methodology: METHODOLOGY,
    leg: "access",
    perspective: perspectiveOf(viewId),
    source_note: null,
    document_head: text,
    document_tail: "",
  });
}

function receiptOf(documentId, viewId) {
  const document = documentOf(documentId);
  const decision = document.access[viewId];
  return {
    access: decision.decision,
    anchors: (decision.quotes ?? []).map(spanText),
    date_quote: decision.date == null ? null : spanText(decision.date),
  };
}

function documentsFrame(viewId, documentId, options = {}) {
  const document = documentOf(documentId);
  const text = fs.readFileSync(path.join(ANNOTATION_ROOT, document.file), "utf8");
  return frame({
    methodology: METHODOLOGY,
    leg: "documents",
    perspective: perspectiveOf(viewId),
    source_note: null,
    document: {
      id: `entry-${documentId}`,
      version: 1,
      path: document.path,
      ...receiptOf(documentId, viewId),
    },
    chunk_text: options.chunk ?? text,
    cited_items: [],
    ...(options.claims === undefined ? {} : { claims: options.claims }),
  });
}

function batchItems(viewId, batch) {
  const documents = annotation.documents
    .filter((document) => document.batch === batch)
    .map((document) => document.id);
  return annotation.items
    .filter(
      (item) =>
        item.view === viewId &&
        item.facts.length > 0 &&
        item.facts.every((fact) => documents.includes(spanDocument(fact))),
    )
    .map((item, index) => ({
      id: `item-${index + 1}`,
      family: item.family,
      text: item.text,
      as_of: item.date,
      facts: item.facts.map((fact) => {
        const owner = spanDocument(fact);
        const receipt = receiptOf(owner, viewId);
        return {
          text: spanText(fact),
          document_id: `entry-${owner}`,
          version: 1,
          document_date: receipt.date_quote,
        };
      }),
    }));
}

function batchIdOf(batch, itemId) {
  const text = itemOf(itemId).text;
  const entry = batch.find((item) => item.text === text);
  if (!entry) throw new Error(`item ${itemId} is not in the batch`);
  return entry.id;
}

function currentOf(judgmentId, runtimeId) {
  const judgment = judgmentOf(judgmentId);
  return {
    id: runtimeId,
    target: targetOf(judgmentId),
    statement: judgment.text,
    as_of: judgment.date,
    facts: judgment.evidence.flatMap((itemId) => itemOf(itemId).facts.map(spanText)),
    evidence: judgment.evidence.map((_, index) => `prior-${index + 1}`),
  };
}

function synthesisFrame(viewId, batch, current = []) {
  return frame({
    methodology: METHODOLOGY,
    leg: "judgments",
    perspective: perspectiveOf(viewId),
    source_note: null,
    batch_items: batch,
    current_judgments: current,
  });
}

function judgmentFrame(viewId, batch, current, judgments) {
  return { ...synthesisFrame(viewId, batch, current), judgments };
}

function claimItemIds(claims) {
  return claims.map((claim) => itemOfByText(claim.text).id);
}

function itemOfByText(text) {
  const item = annotation.items.find((candidate) => candidate.text === text);
  if (!item) throw new Error(`the claim ${text} is not an annotated item`);
  return item;
}

function assertClaimFacts(claims) {
  for (const claim of claims) {
    const item = itemOfByText(claim.text);
    expect(claim.family).toBe(item.family);
    expect(claim.kind).toBe(item.family === "memory" ? "observation" : "condition");
    expect(claim.as_of).toBe(item.date);
    expect(claim.facts).toEqual(item.facts.map(spanText));
    expect(claim.prior).toEqual([]);
  }
}

function sseText(raw) {
  return raw
    .split("\n\n")
    .filter((block) => block.startsWith("data: "))
    .map((block) => block.slice("data: ".length))
    .filter((data) => data !== "[DONE]")
    .map((data) => JSON.parse(data))
    .map((chunk) => chunk.choices[0].delta.content ?? "")
    .join("");
}

function post(port, body) {
  return fetch(`http://127.0.0.1:${port}/v1/chat/completions`, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: typeof body === "string" ? body : JSON.stringify(body),
  });
}

describe("the annotated corpus", () => {
  test("rejects empty access spans before scanning and still rejects repeated quotes", () => {
    const root = fs.mkdtempSync(path.join(os.tmpdir(), "viewer-annotation."));
    try {
      fs.cpSync(ANNOTATION_ROOT, root, { recursive: true });
      const source = path.join(root, "annotation.json");
      const copy = JSON.parse(fs.readFileSync(source, "utf8"));
      const document = copy.documents.find(({ id }) => id === "D1");
      const span = document.spans.find(({ id }) => id === document.access.A.quotes[0]);
      span.end = span.start;
      span.text = "";
      fs.writeFileSync(source, JSON.stringify(copy));

      // A synchronous empty-string search can stall the test runner's own timeout.
      const result = spawnSync(
        process.execPath,
        ["-e", 'import { loadCorpus } from "./responder.mjs"; loadCorpus(process.argv[1]);', root],
        { cwd: import.meta.dirname, encoding: "utf8", timeout: 2_000 },
      );
      if (result.error) throw result.error;
      expect(result.status).toBe(1);
      expect(result.stderr).toContain(`span ${span.id} is empty`);

      const bytes = fs.readFileSync(path.join(root, document.file));
      span.text = "北坡";
      span.start = bytes.indexOf(span.text);
      span.end = span.start + Buffer.byteLength(span.text);
      fs.writeFileSync(source, JSON.stringify(copy));
      expect(() => loadCorpus(root)).toThrow(/does not occur exactly once/);
    } finally {
      fs.rmSync(root, { recursive: true, force: true });
    }
  });

  test("loads from the pinned bytes and refuses a drifted copy", () => {
    const root = fs.mkdtempSync(path.join(os.tmpdir(), "viewer-annotation."));
    try {
      fs.cpSync(ANNOTATION_ROOT, root, { recursive: true });
      const file = path.join(root, documentOf("D1").file);
      fs.writeFileSync(file, `${fs.readFileSync(file, "utf8")} `);
      expect(() => loadCorpus(root)).toThrow(/the annotation pins/);
    } finally {
      fs.rmSync(root, { recursive: true, force: true });
    }
  });
});

describe("access", () => {
  test("each of the three views reads only the October source it is entitled to", () => {
    expect(answer(completion(accessFrame("A", "D1")))).toEqual({
      access: "own_record",
      anchors: [spanText("D1.1")],
      date_quote: spanText("D1.t"),
    });
    expect(answer(completion(accessFrame("B", "D1")))).toEqual({
      access: "none",
      anchors: [],
      date_quote: null,
    });
    expect(answer(completion(accessFrame("C", "D1")))).toEqual({
      access: "none",
      anchors: [],
      date_quote: null,
    });
    expect(answer(completion(accessFrame("A", "D2")))).toEqual({
      access: "none",
      anchors: [],
      date_quote: null,
    });
    expect(answer(completion(accessFrame("B", "D2")))).toEqual({
      access: "own_record",
      anchors: [spanText("D2.1")],
      date_quote: spanText("D2.t"),
    });
  });

  test("a shared source is read by all three views, a station record only by the station", () => {
    for (const view of ["A", "B", "C"]) {
      expect(answer(completion(accessFrame(view, "D4")))).toEqual({
        access: "receipt",
        anchors: [spanText("D4.4")],
        date_quote: spanText("D4.4"),
      });
    }
    expect(answer(completion(accessFrame("A", "D3")))).toEqual({
      access: "experienced",
      anchors: [spanText("D3.1")],
      date_quote: spanText("D3.t"),
    });
    expect(answer(completion(accessFrame("C", "D3")))).toEqual({
      access: "receipt",
      anchors: [spanText("D3.8")],
      date_quote: spanText("D3.t"),
    });
    expect(answer(completion(accessFrame("C", "D11")))).toEqual({
      access: "receipt",
      anchors: [spanText("D11.3")],
      date_quote: spanText("D11.3"),
    });
  });

  test("the November batch is admitted by the same three views", () => {
    expect(answer(completion(accessFrame("A", "D8")))).toEqual({
      access: "experienced",
      anchors: [spanText("D8.1")],
      date_quote: spanText("D8.t"),
    });
    expect(answer(completion(accessFrame("B", "D8")))).toEqual({
      access: "experienced",
      anchors: [spanText("D8.1")],
      date_quote: spanText("D8.t"),
    });
    expect(answer(completion(accessFrame("C", "D8")))).toEqual({
      access: "receipt",
      anchors: [spanText("D8.6")],
      date_quote: spanText("D8.6"),
    });
    for (const view of ["A", "B", "C"]) {
      expect(answer(completion(accessFrame(view, "D9")))).toEqual({
        access: "receipt",
        anchors: [spanText("D9.3")],
        date_quote: spanText("D9.3"),
      });
    }
  });
});

describe("extraction", () => {
  test("facts settle under the view that has a receipt and never under another", () => {
    const cases = [
      ["A", "D1", ["cy-m1", "cy-k1"]],
      ["B", "D1", []],
      ["C", "D1", []],
      ["A", "D3", ["cy-m2", "cy-m3", "cy-k2"]],
      ["B", "D3", ["xt-m3", "xt-m8", "xt-k3"]],
      ["C", "D3", ["st-m1"]],
      ["A", "D4", ["cy-m4"]],
      ["A", "D10", ["cy-m6", "cy-k4"]],
      ["B", "D8", ["xt-m5"]],
      ["C", "D8", ["st-m3"]],
      ["C", "D11", ["st-k1"]],
    ];
    for (const [view, document, expected] of cases) {
      const outcome = answer(completion(documentsFrame(view, document)));
      expect(Object.keys(outcome)).toEqual(["claims"]);
      expect(claimItemIds(outcome.claims)).toEqual(expected);
      assertClaimFacts(outcome.claims);
    }
  });

  test("a chunk yields a claim only when it carries every fact once", () => {
    const once = answer(completion(documentsFrame("A", "D4", { chunk: spanText("D4.2") })));
    expect(claimItemIds(once.claims)).toEqual(["cy-m4"]);

    const absent = answer(completion(documentsFrame("A", "D4", { chunk: spanText("D4.1") })));
    expect(absent.claims).toEqual([]);
  });

  test("the reviewer accepts exactly the claims and judgments it was given", () => {
    const extractor = answer(completion(documentsFrame("A", "D1")));
    const review = documentsFrame("A", "D1", {
      claims: extractor.claims.map((claim, index) => ({ index, ...claim })),
    });
    expect(answer(completion(review))).toEqual({
      decisions: extractor.claims.map((_, index) => ({
        index,
        action: "accept",
        reason: "supported",
        kind: null,
        content: null,
      })),
    });
    const empty = documentsFrame("B", "D1", { claims: [] });
    expect(answer(completion(empty))).toEqual({ decisions: [] });
  });
});

describe("judgments", () => {
  test("October settles one judgment per view from its own items", () => {
    const cases = [
      ["A", "cy-c1", ["cy-m1", "cy-m2"]],
      ["B", "xt-c1", ["xt-k3", "xt-m4"]],
      ["C", "st-c1", ["st-m1"]],
    ];
    for (const [view, id, evidence] of cases) {
      const batch = batchItems(view, "october");
      expect(batch.length).toBeGreaterThan(0);
      const outcome = answer(completion(synthesisFrame(view, batch, [])));
      expect(outcome.judgments).toHaveLength(1);
      const [judgment] = outcome.judgments;
      const annotated = judgmentOf(id);
      expect(judgmentByText(judgment.statement).id).toBe(id);
      expect(judgment.target).toBe(targetOf(id));
      expect(judgment.as_of).toBe(annotated.date);
      expect(judgment.supersedes).toBeNull();
      expect(judgment.evidence).toEqual(evidence.map((itemId) => batchIdOf(batch, itemId)));
    }
  });

  test("November revises the October judgment the run holds, and adds only new ones", () => {
    const octoberA = batchItems("A", "october");
    const novemberA = batchItems("A", "november");
    const [revised] = answer(
      completion(synthesisFrame("A", novemberA, [currentOf("cy-c1", "cog-c1")])),
    ).judgments;
    expect(judgmentByText(revised.statement).id).toBe("cy-c2");
    expect(revised.supersedes).toBe("cog-c1");
    expect(revised.evidence).toEqual(
      ["cy-k3", "cy-k4"].map((itemId) => batchIdOf(novemberA, itemId)),
    );
    expect(octoberA.length).toBeGreaterThan(0);

    const [revisedB] = answer(
      completion(synthesisFrame("B", batchItems("B", "november"), [currentOf("xt-c1", "cog-x1")])),
    ).judgments;
    expect(judgmentByText(revisedB.statement).id).toBe("xt-c2");
    expect(revisedB.supersedes).toBe("cog-x1");

    const c = answer(
      completion(synthesisFrame("C", batchItems("C", "november"), [currentOf("st-c1", "cog-s1")])),
    ).judgments;
    expect(c.map((judgment) => judgmentByText(judgment.statement).id).sort()).toEqual([
      "st-c2",
      "st-c3",
    ]);
    const revision = c.find((judgment) => judgment.statement === judgmentOf("st-c2").text);
    expect(revision.supersedes).toBe("cog-s1");
    const addition = c.find((judgment) => judgment.statement === judgmentOf("st-c3").text);
    expect(addition.supersedes).toBeNull();
  });

  test("the same current judgment twice is refused instead of overwritten", () => {
    const novemberA = batchItems("A", "november");
    // One runtime id for two different statements: the second would replace the first, so the
    // refusal names the runtime id itself, not either statement.
    expect(
      refusal(
        completion(
          synthesisFrame("A", novemberA, [currentOf("cy-c1", "cog-c1"), currentOf("cy-c2", "cog-c1")]),
        ),
      ),
    ).toContain("the current judgment id cog-c1 appears twice");
    // Two runtime ids for one annotated judgment: the same overwrite, so the refusal names both
    // ids the frame carried.
    expect(
      refusal(
        completion(
          synthesisFrame("A", novemberA, [currentOf("cy-c1", "cog-c1"), currentOf("cy-c1", "cog-c9")]),
        ),
      ),
    ).toContain("the current judgment cy-c1 is named by cog-c1 and cog-c9");
    // Distinct current judgments still read as before.
    expect(
      answer(
        completion(
          synthesisFrame("A", novemberA, [currentOf("cy-c1", "cog-c1"), currentOf("cy-c2", "cog-c2")]),
        ),
      ).judgments,
    ).toEqual([]);
  });

  test("a repeated current judgment appends nothing", () => {
    const novemberA = batchItems("A", "november");
    expect(
      answer(
        completion(
          synthesisFrame("A", novemberA, [currentOf("cy-c1", "cog-c1"), currentOf("cy-c2", "cog-c2")]),
        ),
      ).judgments,
    ).toEqual([]);
    expect(
      answer(
        completion(
          synthesisFrame("A", batchItems("A", "october"), [currentOf("cy-c1", "cog-c1")]),
        ),
      ).judgments,
    ).toEqual([]);
  });

  test("a current successor suppresses its superseded predecessors", () => {
    const octoberA = batchItems("A", "october");
    expect(
      answer(
        completion(synthesisFrame("A", octoberA, [currentOf("cy-c2", "cog-c2")])),
      ).judgments,
    ).toEqual([]);
    // The same sources still settle when no current successor exists.
    const settled = answer(completion(synthesisFrame("A", octoberA))).judgments;
    expect(settled.map((judgment) => judgmentByText(judgment.statement).id)).toEqual(["cy-c1"]);
    expect(settled[0].supersedes).toBeNull();
  });

  test("the judgment reviewer accepts every index it was given", () => {
    const batch = batchItems("A", "october");
    const synthesized = answer(completion(synthesisFrame("A", batch, []))).judgments;
    expect(
      answer(
        completion(
          judgmentFrame(
            "A",
            batch,
            [],
            synthesized.map((judgment, index) => ({ index, ...judgment })),
          ),
        ),
      ),
    ).toEqual({
      decisions: synthesized.map((_, index) => ({
        index,
        action: "accept",
        reason: "supported",
        content: null,
      })),
    });
    expect(answer(completion(judgmentFrame("A", batch, [], [])))).toEqual({ decisions: [] });
  });
});

describe("refusals", () => {
  test("an unrecognized request, perspective, source or receipt is refused", () => {
    const valid = accessFrame("A", "D1");
    expect(refusal(completion(valid, { tools: [{ type: "function" }] }))).toContain("tools");
    expect(refusal(completion(valid, { tool_choice: "auto" }))).toContain("tool_choice");
    expect(
      refusal({
        ...completion(valid),
        messages: [
          { role: "user", content: "one" },
          { role: "user", content: "two" },
        ],
      }),
    ).toContain("exactly one message");
    expect(
      refusal({
        ...completion(valid),
        messages: [{ role: "system", content: "context" }],
      }),
    ).toContain("user message");
    expect(refusal({ ...completion(valid), model: "other-model" })).toContain("not synthetic-model");
    expect(refusal(completion({ ...valid, perspective: { name: "陌生人" } }))).toContain(
      "not annotated",
    );
    expect(
      refusal(
        completion({
          ...valid,
          perspective: { ...perspectiveOf("A"), aliases: ["别人"] },
        }),
      ),
    ).toContain("differs from the annotated definition");
    expect(refusal(completion({ ...valid, leg: "deliberation" }))).toContain("leg");
    expect(refusal(completion({ ...valid, methodology: "mindcore-perspective-v1" }))).toContain(
      "methodology",
    );
    expect(refusal(completion({ ...valid, instructions: "" }))).toContain("instructions");
    expect(refusal(completion({ ...valid, output_schema: null }))).toContain("output schema");
    expect(
      refusal(completion({ ...valid, document_head: "an unknown source", document_tail: "" })),
    ).toContain("not one pinned document");
    expect(refusal("not json")).toContain("completion body");
    expect(
      refusal({
        ...completion(valid),
        messages: [{ role: "user", content: "not a frame" }],
      }),
    ).toContain("prompt is not one JSON document");
  });

  test("a document frame must keep its view's receipt and its pinned chunk", () => {
    const documents = documentsFrame("B", "D1");
    expect(
      refusal(
        completion({
          ...documents,
          document: { ...documents.document, path: "未知/文件.md" },
        }),
      ),
    ).toContain("not pinned");
    expect(
      refusal(
        completion({
          ...documents,
          document: { ...documents.document, access: "own_record" },
        }),
      ),
    ).toContain("differs from the annotation");
    expect(
      refusal(
        completion({
          ...documentsFrame("B", "D1"),
          perspective: perspectiveOf("A"),
        }),
      ),
    ).toContain("differs from the annotation");
    expect(
      refusal(completion({ ...documents, chunk_text: "not in the pinned document" })),
    ).toContain("not part of");
  });

  test("a judgment frame must name batch items and current judgments it holds", () => {
    const batch = batchItems("A", "october");
    expect(
      refusal(
        completion(synthesisFrame("A", [{ ...batch[0], text: "not an annotated item" }], [])),
      ),
    ).toContain("not annotated");
    expect(
      refusal(
        completion(
          synthesisFrame("A", batch, [
            { ...currentOf("cy-c1", "cog-c1"), statement: "not an annotated judgment" },
          ]),
        ),
      ),
    ).toContain("not annotated");
    expect(
      refusal(
        completion(
          synthesisFrame("A", batch, [{ ...currentOf("cy-c1", "cog-c1"), target: "other" }]),
        ),
      ),
    ).toContain("differs from its annotated identity");
  });
});

describe("controlled test conditions", () => {
  test("a named document can stay unconfirmed while the others settle", () => {
    const uncertain = resolveDocuments(corpus, ["D10"]);
    expect([...uncertain]).toEqual(["D10"]);
    const unanswered = JSON.parse(
      answerCompletion(corpus, JSON.stringify(completion(accessFrame("A", "D10"))), { uncertain })
        .text,
    );
    expect(unanswered.access).toBeUndefined();
    expect(unanswered.scripted).toBe("uncertain");
    expect(answer(completion(accessFrame("A", "D8"))).access).toBe("experienced");
    expect(() => resolveDocuments(corpus, ["D99"])).toThrow(/not pinned/);
  });

  test("the endpoint answers real frames, carries no tools and keeps the fixed echo", async () => {
    const annotated = startLoopbackProvider({ annotated: true, port: 0 });
    try {
      expect(annotated.port).not.toBe(LOOPBACK_PORT);
      const models = await (await fetch(`http://127.0.0.1:${annotated.port}/v1/models`)).json();
      expect(models.data).toEqual([{ id: "synthetic-model", object: "model" }]);
      const response = await post(annotated.port, completion(accessFrame("B", "D1")));
      expect(response.status).toBe(200);
      expect(JSON.parse(sseText(await response.text()))).toEqual({
        access: "none",
        anchors: [],
        date_quote: null,
      });
      const withTools = await post(
        annotated.port,
        completion(accessFrame("A", "D1"), { tools: [{ type: "function" }] }),
      );
      expect(withTools.status).toBe(400);
      expect(await withTools.text()).toContain("tools");
      expect((await fetch(`http://127.0.0.1:${annotated.port}/elsewhere`)).status).toBe(404);
    } finally {
      annotated.stop();
    }

    const echo = startLoopbackProvider({ port: 0 });
    try {
      expect(echo.port).not.toBe(LOOPBACK_PORT);
      const first = await post(echo.port, {
        model: "synthetic-model",
        messages: [{ role: "user", content: "any frame" }],
      });
      expect(first.status).toBe(200);
      expect(JSON.parse(sseText(await first.text()))).toEqual({ ...FIXED_RESPONSE, call: 1 });
      const second = await post(echo.port, {
        model: "synthetic-model",
        messages: [{ role: "user", content: "any frame" }],
      });
      expect(JSON.parse(sseText(await second.text()))).toEqual({ ...FIXED_RESPONSE, call: 2 });
      expect(echo.requests.map((request) => request.path)).toEqual([
        "/v1/chat/completions",
        "/v1/chat/completions",
      ]);
    } finally {
      echo.stop();
    }
  });

  test("a controlled interruption stops answering after the scripted count", async () => {
    const provider = startLoopbackProvider({ annotated: true, port: 0, failAfter: 1 });
    try {
      expect((await post(provider.port, completion(accessFrame("A", "D1")))).status).toBe(200);
      expect((await post(provider.port, completion(accessFrame("A", "D3")))).status).toBe(503);
    } finally {
      provider.stop();
    }
  });
});
