// The Mind list and the definition this window reads and writes: one owning client over the
// app's own authority root, every read and write through the generated `mindcore` module.
import { MindcoreClient } from "mindcore";
import type { MindInfo, ProfileInput, ProfileView } from "mindcore";
import process from "process";
import { attachEmbedder, loadEmbedderConfig } from "./embedder";

/** The one local tenant and caller: this app is a single-user desktop reader. */
const TENANT = "local";
const PRINCIPAL = "local_viewer";
/** The module's own definition bounds, checked here before anything is created (integration §4). */
const MAX_TAGS = 16;
const MAX_ALIASES = 32;
const MAX_TERM_CHARS = 200;
const MAX_DESCRIPTION_CHARS = 2_000;

/** The authority root the host's own data directory gives, or `null` when it has none. */
export function hostAuthorityRoot(): string | null {
  const dataDir = process.dataDir;
  return dataDir ? `${dataDir}/mindcore` : null;
}

/** The effective access mode a `MindcoreClient` serves under. */
export type AccessMode = "read_write" | "shared_sqlite" | "read_only";

export async function openClient(
  authorityRoot: string | null,
  options?: { withJournal?: boolean },
): Promise<MindcoreClient> {
  if (!authorityRoot) {
    throw new Error("the host gave no authority root");
  }
  const withJournal = options?.withJournal !== false;
  const client = await MindcoreClient.open({
    authorityRoot,
    tenant: TENANT,
    principalId: PRINCIPAL,
    ...(withJournal ? { journalDir: `${authorityRoot}/tenants/${TENANT}` } : {}),
    mode: "auto",
  });
  // Every Mind opened from this client sees the configured embedder before its first query.
  try {
    attachEmbedder(client, await loadEmbedderConfig());
  } catch {
    // Attachment failure never blocks opening a client; retrieval stays lexical.
  }
  return client;
}

function refusalReason(error: unknown): string | null {
  const refusal = MindcoreClient.parseRefusal(error);
  const details = refusal?.details;
  if (typeof details !== "object" || details === null || Array.isArray(details)) {
    return null;
  }
  const reason = (details as Record<string, unknown>).reason;
  return typeof reason === "string" ? reason : null;
}

/** Whether a thrown value is the retryable writer-lock refusal (`STORE_WRITER_LOCKED`). */
export function isStoreWriterLocked(error: unknown): boolean {
  return refusalReason(error) === "STORE_WRITER_LOCKED";
}

/** Whether a thrown value is the retryable read-only secondary refusal (`READ_ONLY_SECONDARY`). */
export function isReadOnlySecondary(error: unknown): boolean {
  return refusalReason(error) === "READ_ONLY_SECONDARY";
}

/** Normalizes the wire access mode string returned by `MindcoreClient`. */
export function normalizeAccessMode(value: string): AccessMode {
  if (value === "shared_sqlite") return "shared_sqlite";
  if (value === "read_only") return "read_only";
  return "read_write";
}

/** One Mind as the rail shows it: its name, and the definition it saved or `null`. */
export interface MindEntry {
  id: string;
  name: string;
  definition: ProfileView | null;
  production: MindInfo["production"];
}

/** What the user typed into the creation form, before any field is split. */
export interface DefinitionDraft {
  name: string;
  tags: string;
  description: string;
  aliases: string;
}

/** The status line of a Mind whose definition did not save. */
export const UNFINISHED_STATUS = "创建未完成";
/** The status line of a created Mind with a saved definition and no material yet. */
export const BLANK_STATUS = "还没有材料";
/** Why a Mind without a saved definition cannot be imported to yet. */
export const UNFINISHED_SENTENCE = "定义还没有保存，暂时不能导入资料。";
/** What an empty Mind reads where its items would be. */
export const BLANK_SENTENCE = "这个 Mind 还是空的。导入一个文件夹或 ZIP，解析检查后再开始分析。";
/** A definition carrying more terms than one Mind may hold. */
export const TAGS_TOO_MANY = "标签最多 16 个，请删减后再试。";
/** A definition carrying more aliases than one Mind may hold. */
export const ALIASES_TOO_MANY = "别名或关键词最多 32 个，请删减后再试。";
/** A tag or alias longer than one term may be. */
export const TERM_TOO_LONG = "每个标签或别名最多 200 个字符。";
/** A description longer than one may be. */
export const DESCRIPTION_TOO_LONG = "简介最多 2000 个字符。";
/** The required name is empty: the form's one invalid state. */
export const NAME_REQUIRED = "请先填写名称。";
/** A Mind could not be created at all. */
export const CREATE_FAILED = "现在无法创建 Mind，请再试一次。";
/** A definition did not save. */
export const SAVE_FAILED = "定义没有保存，请再试一次。";
/** The Mind list could not be read at all. */
export const LOAD_FAILED = "现在无法读取 Mind 列表，请再试一次。";
/** Quiet status sentence shown while the viewer opened as a read-only secondary. */
export const READ_ONLY_STATUS = "只读模式：另一个进程正在写入。你可以继续浏览所有内容。";
/** Quiet status sentence shown while the viewer shares SQLite alongside an exclusive writer. */
export const SHARED_SQLITE_STATUS = "共享 SQLite 模式：可继续审核待审候选；资料导入与版本库写入暂为只读，你可以继续浏览所有内容。";
/** Button label that asks the client to retry acquiring writer ownership. */
export const READ_ONLY_PROMOTE_LABEL = "重试获取写入权限";
/** Button label while a writer-promotion attempt is in flight. */
export const READ_ONLY_PROMOTE_BUSY = "正在尝试获取写入权限…";
/** Inline feedback when retry-promote finds the lock still held by another process. */
export const READ_ONLY_STILL_LOCKED = "写入权限仍被另一个进程占用，当前保持只读模式。";
/** Inline feedback when retry-promote finds the exclusive lock still held in shared SQLite mode. */
export const SHARED_SQLITE_STILL_LOCKED = "写入权限仍被另一个进程占用，当前保持共享 SQLite 模式。";
/** Inline feedback when retry-promote fails for another reason. */
export const READ_ONLY_PROMOTE_FAILED = "暂时无法获取写入权限，请稍后再试。";
/** Honest refusal message when a write is attempted while downgraded to read-only. */
export const READ_ONLY_WRITE_REFUSED = "当前为只读模式，未能保存更改。请重试获取写入权限后再试。";
/** Honest refusal message when an exclusive write is attempted while in shared SQLite mode. */
export const SHARED_SQLITE_WRITE_REFUSED = "当前为共享 SQLite 模式，无法执行此写入。请重试获取写入权限后再试。";

/** A name neither a definition nor a display label supplied, which this app never writes. */
const UNNAMED = "未命名";

/** One draft with nothing typed. */
export function emptyDraft(): DefinitionDraft {
  return { name: "", tags: "", description: "", aliases: "" };
}

/** Whether the draft has no name to create or finish a Mind with. */
export function hasNoName(draft: DefinitionDraft): boolean {
  return draft.name.trim() === "";
}

/**
 * What the definition would be refused for, before the Mind is created or its definition saved.
 * The module enforces the same bounds; asking first keeps a refused definition from leaving a
 * Mind behind that only reads 创建未完成.
 */
export function definitionProblem(draft: DefinitionDraft): string | null {
  const definition = definitionOf(draft);
  if (definition.tags.length > MAX_TAGS) {
    return TAGS_TOO_MANY;
  }
  if (definition.aliases.length > MAX_ALIASES) {
    return ALIASES_TOO_MANY;
  }
  if (
    definition.tags.some((term) => [...term].length > MAX_TERM_CHARS) ||
    definition.aliases.some((term) => [...term].length > MAX_TERM_CHARS)
  ) {
    return TERM_TOO_LONG;
  }
  const description = definition.description;
  if (description && [...description].length > MAX_DESCRIPTION_CHARS) {
    return DESCRIPTION_TOO_LONG;
  }
  return null;
}

/** The definition a draft asks for: trimmed, split on commas, without empty terms. */
export function definitionOf(draft: DefinitionDraft): ProfileInput {
  const description = draft.description.trim();
  return {
    name: draft.name.trim(),
    tags: splitTerms(draft.tags),
    description: description === "" ? null : description,
    aliases: splitTerms(draft.aliases),
  };
}

/** One committed Mind, whose definition saved or did not. */
export interface StartedMind {
  id: string;
  definition: ProfileView | null;
}

/**
 * Commits a draft: the Mind first, then its definition. A definition that does not save leaves
 * the Mind committed and unfinished, which is the state 完成创建 continues; nothing is deleted.
 */
export async function startMind(client: MindcoreClient, draft: DefinitionDraft): Promise<StartedMind> {
  const mind = await client.createMind({ displayName: draft.name.trim() });
  try {
    return { id: mind.id, definition: await saveDefinition(client, mind.id, draft) };
  } catch {
    return { id: mind.id, definition: null };
  }
}

/** Saves a definition under an existing Mind and answers what was stored. */
export function saveDefinition(client: MindcoreClient, mindId: string, draft: DefinitionDraft): Promise<ProfileView> {
  return client.saveProfile(mindId, definitionOf(draft));
}

export interface UseClient {
  <T>(work: (client: MindcoreClient) => Promise<T>): Promise<T>;
  /** Optional journal-less client runner for pure-SQLite candidate review in `shared_sqlite` mode. */
  review?: <T>(work: (client: MindcoreClient) => Promise<T>) => Promise<T>;
}

/** Runs one pure-SQLite candidate review call without attaching `journalDir`. */
export async function runCandidateReview<T>(
  root: string | null,
  work: (client: MindcoreClient) => Promise<T>,
): Promise<T> {
  const client = await openClient(root, { withJournal: false });
  try {
    return await work(client);
  } finally {
    await client.close();
  }
}

// A store has one owner per process. Overlapping reads and analysis borrow the journaled client
// until the last operation ends; pure-SQLite review drains active borrowers before swapping to a
// journal-less client so `shared_sqlite` review succeeds without hitting `STORE_ALREADY_OPEN`.
export function createSession(root: string | null, opener: typeof openClient = openClient): UseClient {
  let opening: Promise<MindcoreClient> | undefined;
  let closing: Promise<void> | undefined;
  let borrowers = 0;
  let reviewPending = 0;
  let idleWaiters: (() => void)[] = [];
  let reviewQueue: Promise<void> = Promise.resolve();
  let reviewGate: Promise<void> | undefined;
  let releaseReviewGate: (() => void) | undefined;

  function notifyIdle() {
    if (borrowers !== 0 || idleWaiters.length === 0) return;
    const waiters = idleWaiters;
    idleWaiters = [];
    for (const wake of waiters) wake();
  }

  function waitForIdle(): Promise<void> {
    if (borrowers === 0) return Promise.resolve();
    return new Promise((resolve) => idleWaiters.push(resolve));
  }

  async function runWithJournal<T>(work: (client: MindcoreClient) => Promise<T>): Promise<T> {
    while (reviewGate || closing) {
      await (reviewGate ?? closing);
    }
    borrowers++;
    let hasWorkError = false;
    let client: MindcoreClient | undefined;
    try {
      client = await (opening ??= opener(root));
      return await work(client);
    } catch (error) {
      hasWorkError = true;
      throw error;
    } finally {
      if (--borrowers === 0) {
        opening = undefined;
        try {
          if (client) {
            const closePromise = client.close();
            // Settling `closing` independently keeps waiters from inheriting a close rejection
            // while the caller that triggered close still receives the error if `work` succeeded.
            closing = closePromise.then(() => undefined, () => undefined);
            try {
              await closePromise;
            } catch (closeError) {
              if (!hasWorkError) throw closeError;
            } finally {
              closing = undefined;
            }
          }
        } finally {
          notifyIdle();
        }
      }
    }
  }

  function runReview<T>(work: (client: MindcoreClient) => Promise<T>): Promise<T> {
    if (reviewPending === 0) {
      reviewGate = new Promise((resolve) => {
        releaseReviewGate = resolve;
      });
    }
    reviewPending++;
    const task = reviewQueue.then(async () => {
      await waitForIdle();
      if (closing) await closing;
      let hasWorkError = false;
      let client: MindcoreClient | undefined;
      try {
        client = await opener(root, { withJournal: false });
        return await work(client);
      } catch (error) {
        hasWorkError = true;
        throw error;
      } finally {
        try {
          if (client) {
            const closePromise = client.close();
            closing = closePromise.then(() => undefined, () => undefined);
            try {
              await closePromise;
            } catch (closeError) {
              if (!hasWorkError) throw closeError;
            } finally {
              closing = undefined;
            }
          }
        } finally {
          reviewPending--;
          if (reviewPending === 0) {
            const release = releaseReviewGate;
            reviewGate = undefined;
            releaseReviewGate = undefined;
            release?.();
          }
        }
      }
    });
    reviewQueue = task.then(() => undefined, () => undefined);
    return task;
  }

  const session: UseClient = (work) => runWithJournal(work);
  session.review = runReview;
  return session;
}

/** Every Mind this caller may see, each read with its definition from MindCore. */
export async function readMinds(client: MindcoreClient): Promise<MindEntry[]> {
  const entries: MindEntry[] = [];
  for (const mind of await client.listMinds()) {
    entries.push(await readMind(client, mind));
  }
  return entries;
}

export function statusLine({ production, definition }: MindEntry): string {
  const count = production.documentCount;
  switch (production.kind) {
    case "unfinished_setup":
      if (!definition) return UNFINISHED_STATUS;
      break;
    case "blank":
      if (definition && count === 0) return BLANK_STATUS;
      break;
    case "readable":
      if (definition && count != null && Number.isSafeInteger(count) && count > 0) return `${count} 份文档`;
      break;
    case "interrupted":
      if (definition) return "分析中断";
      break;
  }
  return "状态暂不可用";
}

export function stateSentence(entry: MindEntry): string {
  const status = statusLine(entry);
  switch (status) {
    case UNFINISHED_STATUS:
      return UNFINISHED_SENTENCE;
    case BLANK_STATUS:
      return BLANK_SENTENCE;
    case "状态暂不可用":
      return "暂时无法读取这个 Mind 的资料状态。";
    case "分析中断": {
      const run = entry.production.run;
      if (run && Number.isSafeInteger(run.totalDocuments) && run.totalDocuments > 0 &&
          Number.isSafeInteger(run.settledDocuments) && run.settledDocuments >= 0 &&
          run.settledDocuments <= run.totalDocuments) {
        return `分析在 ${run.settledDocuments}/${run.totalDocuments} 份文档后中断。`;
      }
      return "分析中断，暂时无法读取进度。";
    }
    default:
      return `已导入 ${status}。`;
  }
}

/** The perspective rule the definition fixes, with the entity's name read into it. */
export function perspectiveSentence(name: string): string {
  return `只取${name}经历、读到和被告知的内容；没有向${name}披露的私下内容不算进来。`;
}

async function readMind(client: MindcoreClient, mind: MindInfo): Promise<MindEntry> {
  const handle = await client.openMind(mind.id);
  try {
    const definition = await handle.profile();
    return { id: mind.id, name: definition?.name ?? mind.displayName ?? UNNAMED, definition, production: mind.production };
  } finally {
    handle.close();
  }
}

function splitTerms(text: string): string[] {
  return text
    .split(/[,，、;；]/)
    .map((term) => term.trim())
    .filter((term) => term.length > 0);
}
