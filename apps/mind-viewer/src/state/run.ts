import type { IngestRunSummary, IngestStatusView, MindHandle, RunContributions } from "mindcore";

export interface RunRead {
  status: IngestStatusView;
  contributions: RunContributions | null;
}

export type RunBarAction = "continue" | "judge" | "close" | "retry";

export interface RunBarModel {
  kind: "running" | "interrupted" | "failed" | "completed" | "already" | "unreadable";
  title: string;
  note: string | null;
  uncertain: string[];
  documents: { path: string; settled: boolean }[];
  actions: { id: RunBarAction; label: string }[];
}

export type RunBarCause =
  | "closed"
  | "timeout"
  | "rate_limited"
  | "quota_exceeded"
  | "model_not_found"
  | "context_overflow"
  | "protocol_error"
  | "request";

export interface RunBarInput {
  /** Only the host knows whether it is currently driving an unfinished run. */
  live: boolean;
  cause?: RunBarCause | null;
  delivery?: "blocked" | "sent";
}

export const RUNNING_TITLE = "正在分析";
const CONTINUE = { id: "continue", label: "继续分析" } as const;
const JUDGE = { id: "judge", label: "看判断" } as const;
const CLOSE = { id: "close", label: "关闭" } as const;

/** The caller's unfinished run leads the listing, then the newest finished run. */
export async function latestRun(handle: MindHandle): Promise<IngestRunSummary | null> {
  const runs = await handle.listIngestRuns();
  return runs[0] ?? null;
}

/** Propagate either read failure to the shell; missing evidence is never a zero delta. */
export async function readRun(handle: MindHandle, runId: string): Promise<RunRead> {
  const status = await handle.ingestStatus(runId);
  const contributions = status.state === "completed" ? await handle.runContributions(runId) : null;
  return { status, contributions };
}

export function unreadableBar(): RunBarModel {
  return {
    kind: "unreadable",
    title: "现在无法读取分析进度，请再试一次。",
    note: null,
    uncertain: [],
    documents: [],
    actions: [{ id: "retry", label: "重试" }],
  };
}

export function alreadyAnalyzedBar(): RunBarModel {
  return {
    kind: "already",
    title: "这批材料已经分析过：没有新的证据，没有新增或修改任何条目。",
    note: null,
    uncertain: [],
    documents: [],
    actions: [CLOSE],
  };
}

export function runBarOf(read: RunRead, name: string, input: RunBarInput): RunBarModel {
  const { status, contributions } = read;
  const total = status.totalDocuments;
  if (status.state === "completed") {
    if (!contributions || contributions.runId !== status.runId) return unreadableBar();
    const revised = contributions.revisedCognitionAppendSeqs.length;
    // Revisions are also appends, but must not count as new judgments.
    const added = contributions.memoryRecordIds.length + contributions.knowledgeEntryIds.length +
      contributions.cognitionAppendSeqs.length - revised;
    let silent = 0;
    for (const document of status.documents) {
      if (document.state === "nothing_to_infer") silent += 1;
    }
    const delta = added === 0 && revised === 0
      ? `没有属于${name}视角的新增内容`
      : `新增 ${added} 条${revised > 0 ? `，更新 ${revised} 个判断` : ""}`;
    const clause = silent > 0 ? `；其中 ${silent} 份没有与${name}有关的内容` : "";
    return {
      kind: "completed",
      title: `分析完成：${total} 份文档，${delta}${clause}。`,
      note: null,
      uncertain: [],
      documents: [],
      actions: revised > 0 ? [JUDGE, CLOSE] : [CLOSE],
    };
  }

  const documents: RunBarModel["documents"] = [];
  const uncertain: string[] = [];
  for (const document of status.documents) {
    const path = document.path;
    if (document.state === "uncertain") {
      const subject = path ? `「${path}」` : "有一份文档";
      if (input.delivery === "blocked") {
        uncertain.push(`${subject}的这次请求没有发出。这份文档没有计入，也没有显示。`);
      } else if (input.delivery === "sent") {
        uncertain.push(`${subject}的结果还不确定：已经发出，但没有收到可以确认的回答。它没有计入，也没有显示。`);
      } else {
        uncertain.push(`${subject}的结果还不确定。它没有计入，也没有显示。`);
      }
    }
    if (path) documents.push({ path, settled: document.state === "settled" });
  }
  const count = `${status.settledDocuments}/${total} 份文档`;
  // A terminal failure has no next step, even while the driver is returning its last answer.
  if (status.state === "failed" || status.state === "partial") {
    return {
      kind: "failed",
      title: `分析未能完成，已计入 ${count}。`,
      note: null,
      uncertain,
      documents,
      actions: [CLOSE],
    };
  }
  if (input.live) {
    return { kind: "running", title: `${RUNNING_TITLE} · ${count}`, note: null, uncertain, documents, actions: [] };
  }
  let cause = "";
  if (input.cause === "closed") cause = "（应用被关闭）";
  if (input.cause === "timeout") cause = input.delivery === "sent" ? "（模型没有在限定时间内回答）" : "（请求超时）";
  if (input.cause === "rate_limited") cause = "（请求过于频繁，请稍后继续分析）";
  if (input.cause === "quota_exceeded") cause = "（当前模型额度已用尽，请检查账户或切换模型后继续分析）";
  if (input.cause === "model_not_found") cause = "（所选模型当前不可用，请切换模型后继续分析）";
  if (input.cause === "context_overflow") cause = "（当前内容超出模型上下文上限，请缩减批次后继续分析）";
  if (input.cause === "protocol_error") cause = "（分析工具响应异常或超出单轮内存上限，请稍后继续分析）";
  if (input.cause === "request") cause = "（请求失败）";
  return {
    kind: "interrupted",
    title: `分析在 ${count}后中断${cause}`,
    note: "已完成的文档已经计入，其余的还没有结果，也不会重复。",
    uncertain,
    documents,
    actions: [CONTINUE],
  };
}
