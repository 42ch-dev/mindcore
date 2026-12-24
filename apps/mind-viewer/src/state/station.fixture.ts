import type { RoleReply, RoleRequest } from "mindcore";

export const A = { path: "巡护/观测记录-10月22日.md", bytes: "# 观测记录 · 10 月 22 日\n观测：华山松结实良好。\n" };
export const B = { path: "补给/备忘-11月28日.md", bytes: "# 备忘 · 11 月 28 日\n补给船 11 月 28 日到站。\n" };

// Only the reasoning is scripted. The generated module owns admission, checkpoints and settlement.
export function answer(request: Pick<RoleRequest, "role" | "payload" | "documentId">, judge = false): RoleReply {
  const data = JSON.parse(request.payload);
  switch (request.role) {
    case "access": {
      const first = data.document_head.includes("观测记录");
      return { kind: "output", value: {
        access: "experienced",
        anchors: [first ? "观测：华山松结实良好。" : "补给船 11 月 28 日到站。"],
        date_quote: first ? "观测记录 · 10 月 22 日" : "备忘 · 11 月 28 日",
      } };
    }
    case "extractor": {
      const first = data.chunk_text.includes("观测：");
      return { kind: "output", value: { claims: [{
        family: first ? "memory" : "knowledge",
        kind: "observation",
        text: first ? "华山松结实良好。" : "补给船 11 月 28 日到站。",
        as_of: first ? "10 月 22 日" : "11 月 28 日",
        facts: [first ? "观测：华山松结实良好。" : "补给船 11 月 28 日到站。"],
        prior: [],
      }] } };
    }
    case "reviewer": {
      const claims: unknown[] = request.documentId ? data.claims : data.judgments;
      const decisions = claims.map((_, index) => ({
        index, action: "accept", reason: "supported",
        ...(request.documentId ? { kind: null } : {}), content: null,
      }));
      return { kind: "output", value: { decisions } };
    }
    case "synthesis": {
      if (!judge) return { kind: "output", value: { judgments: [] } };
      const current = data.current_judgments[0];
      return { kind: "output", value: { judgments: [{
        target: "north_slope",
        statement: current ? "北坡幼苗需要防鼠网。" : "北坡幼苗需要防鼠。",
        as_of: current ? "11 月 28 日" : "10 月 22 日",
        supersedes: current?.id ?? null,
        evidence: [data.batch_items[0].id],
      }] } };
    }
  }
}
