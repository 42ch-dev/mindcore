// The consent one batch is sent under: the sanitized destination, the batch's
// own identity and the saved definition the run pins. A changed destination,
// batch or definition no longer matches, and the run asks again instead of
// sending under the old agreement.
import { createHash } from "crypto";

import type { HostDestination } from "./destination";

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

/** What one consent covers, and nothing beyond it. */
export interface ConsentBinding {
  /** The host, provider, model and API the material may reach. */
  destination: HostDestination;
  /** This batch's identity, so another batch never falls under this consent. */
  batchDigest: string;
  /** The saved definition the run pins, so a changed definition asks again. */
  profileDigest: string;
}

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
  destination: HostDestination,
  batch: string,
  profileDigest: string,
): ConsentBinding {
  if (
    destination.host.length === 0 ||
    destination.provider.length === 0 ||
    destination.id.length === 0 ||
    destination.api.length === 0
  ) {
    throw new Error("the consent destination is incomplete");
  }
  if (batch.length === 0 || profileDigest.length === 0) {
    throw new Error("the consent batch is incomplete");
  }
  return { destination, batchDigest: batch, profileDigest };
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
  return (
    sameDestination(left.destination, right.destination) &&
    left.batchDigest === right.batchDigest &&
    left.profileDigest === right.profileDigest
  );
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

/**
 * The sentence the user agrees to, naming the destination by host, provider and
 * model together: the host is where the material goes and the provider and
 * model are who reads it.
 */
export function consentSentence(binding: ConsentBinding, subject: ConsentSubject): string {
  const { host, provider, id } = binding.destination;
  const material =
    subject.sourceNote == null
      ? `这 ${subject.documents} 份文档和「${subject.name}」的定义`
      : `这 ${subject.documents} 份文档、「${subject.name}」的定义和本批备注`;
  const original = subject.sourceNote === undefined ? "本批原有备注（如有）也会发送。" : "";
  return `同意后，${material}将发送到 ${host} 上的 ${provider} / ${id}。${original}`;
}
