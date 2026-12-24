// The consent one batch is sent under: the sanitized destination, the batch's
// own identity and the saved definition the run pins. A changed destination,
// batch or definition no longer matches, and the run asks again instead of
// sending under the old agreement.
import { createHash } from "crypto";

import type { HostDestination } from "./destination";
import {
  structuredShotTarget,
  type PureReasoningTarget,
  type StructuredModel,
  type StructuredShotTarget,
} from "./tiers";

/**
 * One document the consent covers, as the preview answered it: the display
 * path, its exact text, the library's content digest and the two dispositions
 * the identity query decided.
 */
export interface AgreedDocument {
  /** Its path below the picked folder or the archive root, for display only. */
  path: string;
  /** Its exact UTF-8 text. */
  text: string;
  /** The library's lowercase content digest of that text. */
  digest: string;
  /** Whether the Mind already holds a live document for that content. */
  present: boolean;
  /** Whether a finished run settled every chunk of that pinned document. */
  analyzed: boolean;
  /** Whether this Mind may start from it: a present source nobody finished still is. */
  eligible: boolean;
}

/** A Tier 1 consent binding: the exact sealed host, provider, model and API. */
export interface PureReasoningBinding {
  tier: "pure_reasoning";
  /** The host, provider, model and API the material may reach. */
  destination: HostDestination;
  /** The canonical harness entry when it is known. */
  harness?: string;
  /** This batch's identity, so another batch never falls under this consent. */
  batchDigest: string;
  /** The saved definition the run pins, so a changed definition asks again. */
  profileDigest: string;
}

/** A Tier 2 consent binding: the harness, chosen/default model and closed permission mode. */
export interface StructuredShotBinding {
  tier: "structured_shot";
  harness: string;
  model: StructuredModel | null;
  permissionMode: "denyAll";
  batchDigest: string;
  profileDigest: string;
}

/** What one consent covers, and nothing beyond it. */
export type ConsentBinding = PureReasoningBinding | StructuredShotBinding;

/** The digest of one ordered identity list. */
export function digestOf(entries: readonly string[]): string {
  const hash = createHash("sha256");
  for (const entry of entries) {
    hash.update(`${entry}\u0000`);
  }
  return hash.digest("hex");
}

/**
 * The batch's digest: its documents in reviewed order, each with its display
 * path and the library's own content digest. Equal content under one path is
 * the same batch; a reordered, added or removed document is another.
 */
export function batchDigest(
  documents: readonly Pick<AgreedDocument, "path" | "digest">[],
  sourceNote: string | null,
): string {
  const entries = documents.map((document) => `${document.path}\u0000${document.digest}`);
  entries.push(JSON.stringify(sourceNote));
  return digestOf(entries);
}

/**
 * The digest of an existing run's pinned documents, in run order: the batch
 * identity a resumed run is consented under. A fresh batch is described by the
 * reviewed paths and the preview's digests; this one by the pins the journal
 * already holds.
 */
export function pinnedDigest(
  documents: readonly { documentId: string; version: number }[],
): string {
  return digestOf(documents.map((document) => `${document.documentId}\u0000${document.version}`));
}

/** Binds one consent, refusing a binding that could not cover anything. */
export function bindConsent(
  target: HostDestination | PureReasoningTarget | StructuredShotTarget,
  batch: string,
  profileDigest: string,
): ConsentBinding {
  if (batch.length === 0 || profileDigest.length === 0) {
    throw new Error("the consent batch is incomplete");
  }
  if ("tier" in target && target.tier === "structured_shot") {
    const structured = structuredShotTarget(target);
    if (structured === null) throw new Error("the structured-shot target is incomplete");
    return { ...structured, batchDigest: batch, profileDigest };
  }
  if (
    typeof target.host !== "string" || target.host.length === 0 ||
    typeof target.provider !== "string" || target.provider.length === 0 ||
    typeof target.id !== "string" || target.id.length === 0 ||
    typeof target.api !== "string" || target.api.length === 0
  ) {
    throw new Error("the consent destination is incomplete");
  }
  const harness = "harness" in target && typeof target.harness === "string" &&
      target.harness.trim().length > 0
    ? target.harness
    : undefined;
  return {
    tier: "pure_reasoning",
    ...(harness === undefined ? {} : { harness }),
    destination: {
      host: target.host,
      provider: target.provider,
      id: target.id,
      api: target.api,
    },
    batchDigest: batch,
    profileDigest,
  };
}

/** Whether two sanitized destinations name the same place. */
export function sameDestination(left: HostDestination, right: HostDestination): boolean {
  return (
    left.host === right.host &&
    left.provider === right.provider &&
    left.id === right.id &&
    left.api === right.api
  );
}

/** Whether a binding still covers exactly what it was taken for. */
export function sameBinding(left: ConsentBinding, right: ConsentBinding): boolean {
  if (
    left.batchDigest !== right.batchDigest ||
    left.profileDigest !== right.profileDigest ||
    left.tier !== right.tier
  ) {
    return false;
  }
  if (left.tier === "pure_reasoning" && right.tier === "pure_reasoning") {
    // A legacy single-destination consent names no harness; two named harnesses must agree.
    const sameHarness = left.harness === undefined || right.harness === undefined ||
      left.harness === right.harness;
    return sameDestination(left.destination, right.destination) && sameHarness;
  }
  if (left.tier === "structured_shot" && right.tier === "structured_shot") {
    const sameModel = left.model === null || right.model === null
      ? left.model === right.model
      : left.model.provider === right.model.provider && left.model.modelId === right.model.modelId;
    return (
      left.harness === right.harness &&
      left.permissionMode === right.permissionMode &&
      sameModel
    );
  }
  return false;
}

/** The count and definition the consent sentence names. */
export interface ConsentSubject {
  /** How many documents this batch sends. */
  documents: number;
  /** The definition's name, as the authority trimmed it. */
  name: string;
  /** Only a fresh batch knows the note. A resumed run's manifest is private. */
  sourceNote: string | null | undefined;
}

/** What a pure-reasoning sentence needs: exact destination fields, API optional for legacy callers. */
export type PureReasoningInput = Pick<HostDestination, "host" | "provider" | "id"> & {
  api?: string;
  tier?: "pure_reasoning";
  harness?: string;
};

export type ConsentTargetInput = PureReasoningInput | StructuredShotTarget;

/**
 * The sentence the user agrees to. Tier 1 names the exact host, provider,
 * model and API; Tier 2 discloses the harness, chosen or default model and
 * zero-tool mode, and never fabricates a host or base URL.
 */
export function consentSentence(
  target: ConsentTargetInput,
  { documents, name, sourceNote }: ConsentSubject,
): string {
  const note = sourceNote === undefined ? "、本批原有备注（如有）" : sourceNote === null ? "" : "、本批备注";
  const structured = structuredShotTarget(target);
  if (structured !== null) {
    const model = structured.model === null
      ? `${structured.harness} 的默认模型`
      : `${structured.model.provider === null ? "" : `${structured.model.provider} / `}${structured.model.modelId}`;
    return `同意后，这 ${documents} 份文档、「${name}」的定义${note}和相关的过往事实、判断及其证据（如有）将通过 ${structured.harness} 以零工具权限模式（denyAll）和模型 ${model} 读取，并发送到由 ${structured.harness} 自身配置管理的上游端点。`;
  }
  if (target.tier === "structured_shot") {
    throw new Error("the structured-shot target is incomplete");
  }
  const api = typeof target.api === "string" && target.api.length > 0 ? ` / ${target.api}` : "";
  const harness = typeof target.harness === "string" && target.harness.trim().length > 0
    ? `，${target.harness}`
    : "";
  return `同意后，这 ${documents} 份文档、「${name}」的定义${note}和相关的过往事实、判断及其证据（如有）将发送到 ${target.host} 上的 ${target.provider} / ${target.id}${api}（纯推理，8 步密封${harness}）。`;
}
