// Test-only scripted replies for the loopback provider.
//
// The loopback provider normally answers fixed JSON so the process-boundary
// test can prove the real omp child reached it. This opt-in responder answers
// the real role frames instead, from the author-reviewed corpus that
// crates/mindcore-runtime/tests/viewer_baseline.rs also drives: the access
// decision, the claims of each absorbed chunk and the judgments of each batch
// are read from `fixtures/viewer-baseline/annotation.json` and its pinned
// bytes, never from a second dataset. Nothing here ships with the app and
// nothing answers outside the fixture's --annotated entry.
import fs from "node:fs";
import path from "node:path";
import { createHash } from "node:crypto";
import { fileURLToPath } from "node:url";

const here = path.dirname(fileURLToPath(import.meta.url));

export const ANNOTATION_ROOT = path.resolve(here, "..", "viewer-baseline");
export const ANNOTATED_MODEL = "synthetic-model";
export const METHODOLOGY = "mindcore-perspective-v2";

const ACCESS_DECISIONS = new Set(["experienced", "learned", "receipt", "own_record", "none"]);
const FAMILIES = new Set(["memory", "knowledge"]);
const CLAIM_KINDS = { memory: "observation", knowledge: "condition" };
const MAX_CLAIMS = 32;
const MAX_BATCH_ITEMS = 256;
const MAX_CURRENT_JUDGMENTS = 128;
const MAX_JUDGMENT_EVIDENCE = 8;

const refused = (reason) => ({ ok: false, reason });
const answered = (value) => ({ ok: true, text: JSON.stringify(value) });

function isObject(value) {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}

function ensure(condition, message) {
  if (!condition) {
    throw new Error(message);
  }
}

function occurrences(text, passage) {
  let count = 0;
  for (let at = text.indexOf(passage); at !== -1; at = text.indexOf(passage, at + 1)) {
    count += 1;
  }
  return count;
}

function sha256Hex(bytes) {
  return createHash("sha256").update(bytes).digest("hex");
}

function sameStrings(left, right) {
  return (
    Array.isArray(left) &&
    left.length === right.length &&
    left.every((value, index) => value === right[index])
  );
}

/**
 * Reads and validates the pinned corpus, then indexes it by the ids the
 * annotation gives. The checks are the byte, span, item and judgment
 * integrity the public baseline also loads, plus the receipt quotes the
 * library would locate: a drifted fixture fails here instead of answering.
 */
export function loadCorpus(root = ANNOTATION_ROOT) {
  const source = path.join(root, "annotation.json");
  let annotation;
  try {
    annotation = JSON.parse(fs.readFileSync(source, "utf8"));
  } catch (error) {
    throw new Error(`${source}: ${error.message}`);
  }
  ensure(isObject(annotation), "annotation.json is not an object");

  const viewsById = new Map();
  const viewByName = new Map();
  for (const view of annotation.views ?? []) {
    ensure(["individual", "collective"].includes(view.kind), `view ${view.id} has kind ${view.kind}`);
    ensure(typeof view.name === "string" && view.name.trim().length > 0, `view ${view.id} has no name`);
    ensure(!viewsById.has(view.id), `duplicate view ${view.id}`);
    ensure(!viewByName.has(view.name), `duplicate view name ${view.name}`);
    viewsById.set(view.id, view);
    viewByName.set(view.name, view);
  }

  const documents = [];
  const documentById = new Map();
  const documentByPath = new Map();
  const spanIndex = new Map();
  for (const document of annotation.documents ?? []) {
    ensure(
      ["october", "november"].includes(document.batch),
      `document ${document.id} has batch ${document.batch}`,
    );
    ensure(
      typeof document.path === "string" && document.path.length > 0,
      `document ${document.id} has no path`,
    );
    ensure(!documentById.has(document.id), `duplicate document ${document.id}`);
    const bytes = fs.readFileSync(path.join(root, document.file));
    ensure(
      bytes.length === document.bytes,
      `${document.file} holds ${bytes.length} bytes, the annotation pins ${document.bytes}`,
    );
    const digest = sha256Hex(bytes);
    ensure(
      digest === document.sha256,
      `${document.file} hashes ${digest}, the annotation pins ${document.sha256}`,
    );
    const text = bytes.toString("utf8");
    ensure(
      Buffer.from(text, "utf8").equals(bytes),
      `${document.file} is not valid UTF-8, the annotation pins its bytes`,
    );
    const spans = new Map();
    for (const span of document.spans ?? []) {
      ensure(
        Number.isInteger(span.start) &&
          Number.isInteger(span.end) &&
          span.start >= 0 &&
          span.start <= span.end &&
          span.end <= bytes.length,
        `span ${span.id} lies outside ${document.file}`,
      );
      ensure(span.start !== span.end, `span ${span.id} is empty in ${document.file}`);
      ensure(
        (span.start === bytes.length || (bytes[span.start] & 0xc0) !== 0x80) &&
          (span.end === bytes.length || (bytes[span.end] & 0xc0) !== 0x80),
        `span ${span.id} does not lie on char boundaries of ${document.file}`,
      );
      const passage = bytes.subarray(span.start, span.end).toString("utf8");
      ensure(
        passage === span.text,
        `span ${span.id} holds ${JSON.stringify(passage)}, the annotation says ${JSON.stringify(span.text)}`,
      );
      ensure(Array.isArray(span.roles) && span.roles.length > 0, `span ${span.id} carries no role`);
      ensure(
        !span.pm || span.roles.includes("access"),
        `span ${span.id} is marked pm but is not an access line`,
      );
      ensure(!spans.has(span.id), `duplicate span ${span.id}`);
      spans.set(span.id, span);
      ensure(!spanIndex.has(span.id), `duplicate span ${span.id}`);
      spanIndex.set(span.id, { document: document.id, span });
    }
    const access = document.access ?? {};
    for (const key of Object.keys(access)) {
      ensure(viewsById.has(key), `${document.id} decides for unknown view ${key}`);
    }
    for (const view of viewsById.values()) {
      const decision = access[view.id];
      ensure(
        isObject(decision),
        `${document.id} has no access decision for ${view.id}`,
      );
      ensure(
        ACCESS_DECISIONS.has(decision.decision),
        `${document.id}/${view.id} decides ${decision.decision}`,
      );
      const quotes = decision.quotes ?? [];
      ensure(Array.isArray(quotes), `${document.id}/${view.id} quotes are not a list`);
      ensure(
        decision.decision === "none" ? quotes.length === 0 : quotes.length >= 1 && quotes.length <= 8,
        `${document.id}/${view.id} carries ${quotes.length} quotes for ${decision.decision}`,
      );
      for (const id of quotes) {
        const span = spans.get(id);
        ensure(isObject(span), `${document.id}/${view.id} quotes ${id}, not one of its spans`);
        ensure(
          occurrences(text, span.text) === 1,
          `${document.id}/${view.id} quotes ${id}, which does not occur exactly once`,
        );
      }
      if (decision.date != null) {
        const span = spans.get(decision.date);
        ensure(isObject(span), `${document.id}/${view.id} dates to ${decision.date}, not one of its spans`);
        const at = text.indexOf(span.text);
        ensure(
          at !== -1 && text.indexOf(span.text, at + 1) === -1,
          `${document.id}/${view.id} dates to ${decision.date}, which does not occur exactly once`,
        );
        ensure(
          !/\d$/.test(text.slice(0, at)) && !/^\d/.test(text.slice(at + span.text.length)),
          `${document.id}/${view.id} dates to ${decision.date} inside a longer number`,
        );
      }
    }
    const record = { ...document, text, spans };
    documents.push(record);
    documentById.set(document.id, record);
    ensure(
      !documentByPath.has(document.path),
      `duplicate document path ${document.path}`,
    );
    documentByPath.set(document.path, record);
  }

  const excludedPaths = new Set();
  for (const entry of annotation.excluded ?? []) {
    ensure(["october", "november"].includes(entry.batch), `excluded ${entry.path} has batch ${entry.batch}`);
    ensure(
      ["pdf", "image", "audio", "text", "system"].includes(entry.type),
      `excluded ${entry.path} has type ${entry.type}`,
    );
    ensure(
      (entry.reason === "empty_file") === (entry.bytes === 0),
      `excluded ${entry.path} declares ${entry.bytes} bytes for reason ${entry.reason}`,
    );
    const key = `${entry.batch}:${entry.path}`;
    ensure(!excludedPaths.has(key), `duplicate excluded path ${entry.path}`);
    excludedPaths.add(key);
    ensure(!documentByPath.has(entry.path), `excluded ${entry.path} repeats a pinned document path`);
  }

  const items = new Map();
  const itemsByView = new Map();
  for (const view of viewsById.keys()) {
    itemsByView.set(view, []);
  }
  for (const item of annotation.items ?? []) {
    ensure(FAMILIES.has(item.family), `item ${item.id} has family ${item.family}`);
    ensure(item.date.length > 0 && item.text.trim().length > 0, `item ${item.id} has no date or statement`);
    ensure(viewsById.has(item.view), `item ${item.id} names an unknown view`);
    ensure(!items.has(item.id), `duplicate item ${item.id}`);
    ensure(
      Array.isArray(item.facts) && item.facts.length >= 1 && item.facts.length <= MAX_JUDGMENT_EVIDENCE,
      `item ${item.id} carries ${item.facts?.length} facts`,
    );
    const facts = item.facts.map((id) => {
      const span = spanIndex.get(id);
      ensure(isObject(span), `item ${item.id} quotes ${id}, which is not an annotated span`);
      return span;
    });
    const record = { ...item, facts };
    items.set(item.id, record);
    itemsByView.get(item.view).push(record);
  }

  const judgmentsById = new Map();
  const judgmentsByView = new Map();
  for (const view of viewsById.keys()) {
    judgmentsByView.set(view, []);
  }
  for (const judgment of annotation.judgments ?? []) {
    ensure(
      judgment.text.trim().length > 0 && judgment.date.length > 0,
      `judgment ${judgment.id} has no date or statement`,
    );
    ensure(viewsById.has(judgment.view), `judgment ${judgment.id} names an unknown view`);
    ensure(!judgmentsById.has(judgment.id), `duplicate judgment ${judgment.id}`);
    ensure(
      Array.isArray(judgment.evidence) &&
        judgment.evidence.length >= 1 &&
        judgment.evidence.length <= MAX_JUDGMENT_EVIDENCE,
      `judgment ${judgment.id} carries ${judgment.evidence?.length} evidence ids`,
    );
    for (const id of judgment.evidence) {
      const item = items.get(id);
      ensure(isObject(item), `judgment ${judgment.id} cites ${id}, which is not an annotated item`);
      ensure(
        item.view === judgment.view,
        `judgment ${judgment.id} cites ${id} of another perspective`,
      );
    }
    judgmentsById.set(judgment.id, judgment);
    judgmentsByView.get(judgment.view).push(judgment);
  }
  for (const judgment of annotation.judgments ?? []) {
    let current = judgment;
    let steps = 0;
    while (current.supersedes != null) {
      steps += 1;
      ensure(
        steps <= judgmentsById.size,
        `judgment ${judgment.id} supersedes a chain that never reaches a root`,
      );
      const previous = judgmentsById.get(current.supersedes);
      ensure(
        isObject(previous),
        `judgment ${judgment.id} supersedes ${current.supersedes}, which is not annotated`,
      );
      ensure(
        previous.view === judgment.view,
        `judgment ${judgment.id} supersedes a judgment of another perspective`,
      );
      current = previous;
    }
  }

  const targetOf = (judgment) => {
    let current = judgment;
    while (current.supersedes != null) {
      current = judgmentsById.get(current.supersedes);
    }
    return current.id;
  };

  return {
    root,
    annotation,
    viewsById,
    viewByName,
    documents,
    documentById,
    documentByPath,
    itemsById: items,
    itemsByView,
    judgmentsById,
    judgmentsByView,
    targetOf,
  };
}

/** Resolves a document id or a pinned path, so a scripted fault names a real source. */
export function resolveDocuments(corpus, selectors = []) {
  return new Set(
    selectors.map((selector) => {
      const document = corpus.documentById.get(selector) ?? corpus.documentByPath.get(selector);
      if (!document) {
        throw new Error(`the scripted document ${JSON.stringify(selector)} is not pinned`);
      }
      return document.id;
    }),
  );
}

function messageText(content) {
  if (typeof content === "string") {
    return content;
  }
  if (Array.isArray(content) && content.length === 1) {
    const part = content[0];
    if (isObject(part) && part.type === "text" && typeof part.text === "string") {
      return part.text;
    }
  }
  return null;
}

function receiptOf(document, view) {
  const decision = document.access[view.id];
  return {
    access: decision.decision,
    anchors: (decision.quotes ?? []).map((id) => document.spans.get(id).text),
    date_quote: decision.date == null ? null : document.spans.get(decision.date).text,
  };
}

function claimFor(item, chunk) {
  const facts = [];
  for (const fact of item.facts) {
    if (occurrences(chunk, fact.span.text) !== 1) {
      return null;
    }
    facts.push(fact.span.text);
  }
  return {
    family: item.family,
    kind: CLAIM_KINDS[item.family],
    text: item.text,
    as_of: item.date,
    facts,
    prior: [],
  };
}

function accessAnswer(corpus, frame, view, uncertain) {
  const head = frame.document_head;
  const tail = frame.document_tail;
  if (typeof head !== "string" || head.length === 0 || typeof tail !== "string") {
    return refused("the access frame carries no bounded document window");
  }
  const document = corpus.documents.find((candidate) => candidate.text === head + tail);
  if (!document) {
    return refused("the access window is not one pinned document");
  }
  if (uncertain.has(document.id)) {
    // A deliberately unconfirmed answer: it cannot satisfy the access schema,
    // so the document stays uncertain and is never counted.
    return answered({ scripted: "uncertain", document: document.id });
  }
  return answered(receiptOf(document, view));
}

function documentsAnswer(corpus, frame, view, uncertain) {
  const named = frame.document;
  if (!isObject(named) || typeof named.path !== "string") {
    return refused("the documents frame names no pinned path");
  }
  const document = corpus.documentByPath.get(named.path);
  if (!document) {
    return refused(`the source ${JSON.stringify(named.path)} is not pinned`);
  }
  const receipt = receiptOf(document, view);
  if (
    named.access !== receipt.access ||
    !sameStrings(named.anchors, receipt.anchors) ||
    (named.date_quote ?? null) !== receipt.date_quote
  ) {
    return refused(`the receipt of ${document.id} differs from the annotation for ${view.id}`);
  }
  if (uncertain.has(document.id)) {
    return answered({ scripted: "uncertain", document: document.id });
  }
  const chunk = frame.chunk_text;
  if (typeof chunk !== "string" || chunk.length === 0 || !document.text.includes(chunk)) {
    return refused(`the chunk is not part of ${document.id}`);
  }
  if (!Array.isArray(frame.cited_items)) {
    return refused("the documents frame carries no cited items");
  }
  for (const cited of frame.cited_items) {
    if (
      !isObject(cited) ||
      !(corpus.itemsByView.get(view.id) ?? []).some((item) => item.text === cited.text)
    ) {
      return refused(`a cited item is not annotated for ${view.id}`);
    }
  }

  if (frame.claims === undefined) {
    const claims = corpus.itemsByView
      .get(view.id)
      .filter((item) => item.facts.every((fact) => fact.document === document.id))
      .map((item) => claimFor(item, chunk))
      .filter((claim) => claim !== null);
    if (claims.length > MAX_CLAIMS) {
      return refused(`the chunk yields ${claims.length} claims, over the bound`);
    }
    return answered({ claims });
  }

  const claims = frame.claims;
  if (!Array.isArray(claims) || claims.length > MAX_CLAIMS) {
    return refused("the claims under review are not a bounded list");
  }
  const decisions = [];
  for (const [index, claim] of claims.entries()) {
    if (!isObject(claim) || claim.index !== index) {
      return refused(`claim ${index} carries no matching index`);
    }
    if (!(corpus.itemsByView.get(view.id) ?? []).some((item) => item.text === claim.text)) {
      return refused(`claim ${index} is not an annotated item of ${view.id}`);
    }
    decisions.push({ index, action: "accept", reason: "supported", kind: null, content: null });
  }
  return answered({ decisions });
}

function judgmentsAnswer(corpus, frame, view) {
  const batch = frame.batch_items;
  const current = frame.current_judgments;
  if (!Array.isArray(batch) || batch.length > MAX_BATCH_ITEMS) {
    return refused("the batch items are not a bounded list");
  }
  if (!Array.isArray(current) || current.length > MAX_CURRENT_JUDGMENTS) {
    return refused("the current judgments are not a bounded list");
  }
  const items = corpus.itemsByView.get(view.id) ?? [];
  const annotated = corpus.judgmentsByView.get(view.id) ?? [];

  for (const entry of batch) {
    if (!isObject(entry) || typeof entry.id !== "string" || typeof entry.text !== "string") {
      return refused("a batch item is malformed");
    }
    const item = items.find((candidate) => candidate.text === entry.text);
    if (!item) {
      return refused(`the batch item is not annotated for ${view.id}`);
    }
    if (entry.family !== item.family || entry.as_of !== item.date) {
      return refused(`batch item ${entry.id} differs from its annotated identity`);
    }
    const facts = entry.facts;
    if (!Array.isArray(facts) || facts.length !== item.facts.length) {
      return refused(`batch item ${entry.id} carries the wrong number of facts`);
    }
    for (const [index, fact] of facts.entries()) {
      if (!isObject(fact) || fact.text !== item.facts[index].span.text) {
        return refused(`batch item ${entry.id} fact ${index} differs from the annotation`);
      }
    }
  }

  const currentByJudgment = new Map();
  const currentIds = new Set();
  for (const entry of current) {
    if (
      !isObject(entry) ||
      typeof entry.id !== "string" ||
      typeof entry.statement !== "string" ||
      typeof entry.target !== "string" ||
      !Array.isArray(entry.facts) ||
      !Array.isArray(entry.evidence)
    ) {
      return refused("a current judgment is malformed");
    }
    if (currentIds.has(entry.id)) {
      return refused(`the current judgment id ${entry.id} appears twice`);
    }
    currentIds.add(entry.id);
    const judgment = annotated.find((candidate) => candidate.text === entry.statement);
    if (!judgment) {
      return refused(`the current judgment is not annotated for ${view.id}`);
    }
    if (entry.target !== corpus.targetOf(judgment) || entry.as_of !== judgment.date) {
      return refused(`the current judgment ${entry.id} differs from its annotated identity`);
    }
    const named = currentByJudgment.get(judgment.id);
    if (named !== undefined) {
      return refused(
        `the current judgment ${judgment.id} is named by ${named.id} and ${entry.id}`,
      );
    }
    currentByJudgment.set(judgment.id, entry);
  }

  const superseded = new Set();
  for (const current of currentByJudgment.values()) {
    let ancestor = corpus.judgmentsById.get(
      annotated.find((candidate) => candidate.text === current.statement).id,
    ).supersedes;
    while (ancestor != null) {
      superseded.add(ancestor);
      ancestor = corpus.judgmentsById.get(ancestor).supersedes;
    }
  }

  if (frame.judgments === undefined) {
    const judgments = [];
    for (const judgment of annotated) {
      if (currentByJudgment.has(judgment.id) || superseded.has(judgment.id)) {
        // The statement is already current or superseded for its target: a repeat appends nothing.
        continue;
      }
      const evidence = [];
      let carried = true;
      for (const id of judgment.evidence) {
        const text = corpus.itemsById.get(id).text;
        const item = batch.find((entry) => entry.text === text);
        if (!item) {
          carried = false;
          break;
        }
        evidence.push(item.id);
      }
      if (!carried) {
        continue;
      }
      let supersedes = null;
      if (judgment.supersedes != null) {
        const previous = currentByJudgment.get(judgment.supersedes);
        if (!previous) {
          continue;
        }
        supersedes = previous.id;
      }
      judgments.push({
        target: corpus.targetOf(judgment),
        statement: judgment.text,
        as_of: judgment.date,
        supersedes,
        evidence,
      });
    }
    return answered({ judgments });
  }

  const judgments = frame.judgments;
  if (!Array.isArray(judgments)) {
    return refused("the judgments under review are not a list");
  }
  const decisions = [];
  for (const [index, judgment] of judgments.entries()) {
    if (
      !isObject(judgment) ||
      judgment.index !== index ||
      typeof judgment.statement !== "string" ||
      typeof judgment.target !== "string" ||
      typeof judgment.as_of !== "string" ||
      !Array.isArray(judgment.evidence)
    ) {
      return refused(`judgment ${index} is malformed`);
    }
    const annotatedJudgment = annotated.find((candidate) => candidate.text === judgment.statement);
    if (!annotatedJudgment) {
      return refused(`judgment ${index} is not annotated for ${view.id}`);
    }
    if (
      judgment.target !== corpus.targetOf(annotatedJudgment) ||
      judgment.as_of !== annotatedJudgment.date
    ) {
      return refused(`judgment ${index} differs from its annotated identity`);
    }
    decisions.push({ index, action: "accept", reason: "supported", content: null });
  }
  return answered({ decisions });
}

/**
 * Answers one OpenAI-compatible completion body from the pinned corpus.
 * `options.uncertain` is the set of document ids whose access stays
 * unconfirmed. Any request, perspective, source, receipt or judged item the
 * annotation does not name is refused, never answered.
 */
export function answerCompletion(corpus, rawBody, options = {}) {
  let body;
  try {
    body = JSON.parse(rawBody);
  } catch {
    return refused("the completion body is not one JSON document");
  }
  if (!isObject(body)) {
    return refused("the completion body is not an object");
  }
  if (body.model !== ANNOTATED_MODEL) {
    return refused(`the request names model ${JSON.stringify(body.model)}, not ${ANNOTATED_MODEL}`);
  }
  if (body.tools !== undefined && (!Array.isArray(body.tools) || body.tools.length !== 0)) {
    return refused("the request carries tools");
  }
  if (body.tool_choice !== undefined) {
    return refused("the request carries tool_choice");
  }
  const messages = body.messages;
  if (!Array.isArray(messages) || messages.length !== 1) {
    return refused("the request does not carry exactly one message");
  }
  const message = messages[0];
  if (!isObject(message) || message.role !== "user") {
    return refused("the only message is not a user message");
  }
  const text = messageText(message.content);
  if (text === null) {
    return refused("the message content is not one text part");
  }
  let frame;
  try {
    frame = JSON.parse(text);
  } catch {
    return refused("the prompt is not one JSON document");
  }
  if (!isObject(frame)) {
    return refused("the prompt is not one JSON object");
  }
  if (frame.methodology !== METHODOLOGY) {
    return refused(`the methodology ${JSON.stringify(frame.methodology)} is not ${METHODOLOGY}`);
  }
  if (typeof frame.instructions !== "string" || frame.instructions.length === 0) {
    return refused("the frame carries no instructions");
  }
  if (!isObject(frame.output_schema)) {
    return refused("the frame carries no output schema");
  }
  if (!isObject(frame.perspective) || typeof frame.perspective.name !== "string") {
    return refused("the frame carries no perspective");
  }
  const view = corpus.viewByName.get(frame.perspective.name);
  if (!view) {
    return refused(`the perspective ${JSON.stringify(frame.perspective.name)} is not annotated`);
  }
  if (
    !sameStrings(frame.perspective.tags ?? [], view.tags ?? []) ||
    (frame.perspective.description ?? null) !== (view.description ?? null) ||
    !sameStrings(frame.perspective.aliases ?? [], view.aliases ?? [])
  ) {
    return refused(`the perspective ${view.id} differs from the annotated definition`);
  }
  const uncertain = options.uncertain ?? new Set();
  switch (frame.leg) {
    case "access":
      return accessAnswer(corpus, frame, view, uncertain);
    case "documents":
      return documentsAnswer(corpus, frame, view, uncertain);
    case "judgments":
      return judgmentsAnswer(corpus, frame, view);
    default:
      return refused(`the leg ${JSON.stringify(frame.leg)} is not this methodology's`);
  }
}
