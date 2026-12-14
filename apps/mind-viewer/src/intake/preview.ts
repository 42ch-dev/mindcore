// One preview for both containers: a folder the folder-source selection listed
// and a ZIP archive picked as bytes lose their container here.
//
// Each admitted document carries its exact UTF-8 text and its display-relative
// path; each item kept out carries one everyday reason. The canonical identity
// and the two dispositions come from the generated `mindcore` source query, so
// equal content is one document here exactly when the library says so. Nothing
// is written, extracted, sent or started.

import { FolderSource } from "folder-source";
import type {
  FolderListing,
  FolderPickOptions,
  FolderReason,
  SourceBytes,
} from "folder-source";

import {
  MAX_DOCUMENTS,
  REASONS,
  comparePaths,
  decodeSource,
  pathRefusal,
  type ExclusionReason,
} from "./normalize";
import {
  pickZipArchive,
  readZip,
  type PickedZipArchive,
  type ZipEntry,
  type ZipIntakeOptions,
} from "./zip";

/** One source the identity query answers for, in declared order. */
export interface IdentityBatch {
  documents: { bytes: string; path: string }[];
}

/** One source's canonical identity and the two dispositions a caller acts on. */
export interface Identity {
  /** The library's lowercase content digest of the exact bytes. */
  digest: string;
  /** Whether the Mind already holds a live document for that content. */
  present: boolean;
  /** Whether a finished run settled every chunk of that pinned document. */
  analyzed: boolean;
}

/**
 * The generated identity query: `(batch) => mind.sourceIdentities(batch)`.
 *
 * The preview never computes a digest itself; the library derives it from the
 * exact text, which is why the query is the only identity in this preview.
 */
export type Identify = (batch: IdentityBatch) => Promise<readonly Identity[]>;

/** One document the preview would import. */
export interface PreviewDocument {
  /** Its path below the picked folder or the archive root, for display only. */
  path: string;
  /** Its exact UTF-8 text, byte order mark and line endings included. */
  text: string;
  /** Its size in bytes. */
  bytes: number;
  /** The library's canonical identity of `text`. */
  digest: string;
  /** Whether the Mind already holds a live document for that content. */
  present: boolean;
  /** Whether a finished run settled every chunk of that pinned document. */
  analyzed: boolean;
  /** Whether this Mind may start from it: a present source nobody finished still is. */
  eligible: boolean;
  /** The later paths the same content appeared under, in the shared path order. */
  aliases: string[];
}

/** One item the preview keeps out, with the reason a user reads. */
export interface PreviewExclusion {
  /** Its path as the container named it, or the offending name as it stands. */
  path: string;
  /** Its size as the container declared it, or 0 when it has none to show. */
  bytes: number;
  /** Why it is kept out. */
  reason: ExclusionReason;
  /** The one everyday sentence for that reason. */
  sentence: string;
}

/** What one preview answered: the documents and everything kept out. */
export interface Preview {
  /** The admitted documents, by path, with their canonical identities. */
  documents: PreviewDocument[];
  /** The items kept out, by path. */
  excluded: PreviewExclusion[];
  /** Whether a container's entry or document bound stopped it. */
  truncated: boolean;
}

/** What the preview needs from a picked folder; `FolderSelection` satisfies it. */
export interface FolderIntake {
  /** The bounded walk of the picked folder. It reads and charges nothing. */
  list(): Promise<FolderListing>;
  /**
   * The bytes of one file `list` answered, by its listed name.
   *
   * The module answers the pick's byte bounds here: `TOO_LARGE` for a file past
   * the per-file bound, `BUDGET_EXHAUSTED` for one whose bytes would pass the
   * batch's, both before it reads anything.
   */
  read(name: string): Promise<SourceBytes>;
  /** Releases the selection, however the preview ends. */
  close(): void;
}

/** The preview vocabulary of the folder module's own listing reasons. */
const FOLDER_REASONS: Record<FolderReason, ExclusionReason> = {
  link: "link",
  depth: "depth",
  entries: "entries",
  not_file: "not_file",
  not_utf8: "not_utf8",
  unreadable: "unreadable",
};

/** The folder module's read-time refusals, in the preview's own words. */
const READ_REFUSALS: Record<string, ExclusionReason> = {
  TOO_LARGE: "size",
  BUDGET_EXHAUSTED: "total",
};

/** One admitted file before the identity query answers for it. */
interface Candidate {
  path: string;
  text: string;
  bytes: number;
}

/** Shows the system folder dialog, then previews the selection; `null` is a cancel. */
export async function pickFolder(
  identify: Identify,
  options?: FolderPickOptions,
): Promise<Preview | null> {
  return pickedFolder(await FolderSource.pick(options), identify);
}

/**
 * The picked folder as one preview: `null` for a cancelled dialog.
 *
 * The selection is closed however this ends, including a failed listing, a
 * refused read or a failed identity query. A file the module refused is an
 * excluded item, never a reason to fail the preview.
 */
export async function pickedFolder(
  selection: FolderIntake | null,
  identify: Identify,
): Promise<Preview | null> {
  return selection === null ? null : previewFolder(selection, identify);
}

/**
 * Previews one open folder selection, closing it on every path.
 *
 * The module charges the batch's bytes per read, so a file the preview's name
 * rule refuses is never read and never spends another file's budget.
 */
export async function previewFolder(
  selection: FolderIntake,
  identify: Identify,
): Promise<Preview> {
  try {
    const listing = await selection.list();
    const admitted: Candidate[] = [];
    const excluded: PreviewExclusion[] = [];
    for (const entry of listing.entries) {
      const container =
        entry.kind === "excluded" ? FOLDER_REASONS[entry.reason ?? "unreadable"] : null;
      const refused = exclusionOf(entry.path, entry.bytes, container);
      if (refused !== null) {
        excluded.push(refused);
        continue;
      }
      let source: SourceBytes;
      try {
        source = await selection.read(entry.name);
      } catch (error) {
        const code = (error as { code?: unknown } | null)?.code;
        if (code === "HANDLE_CLOSED") {
          throw error;
        }
        // The byte bounds answer here, after the name rule decided this file is
        // worth reading; anything else is a file that changed or vanished.
        const refusal = typeof code === "string" ? READ_REFUSALS[code] : undefined;
        excluded.push(exclusion(entry.path, entry.bytes, refusal ?? "unreadable"));
        continue;
      }
      admit(admitted, excluded, entry.path, source.bytes);
    }
    return await settle(admitted, excluded, listing.truncated, identify);
  } finally {
    selection.close();
  }
}

/** Shows the ZIP picker, then previews the archive; `null` is a cancel. */
export async function pickZip(
  identify: Identify,
  options?: ZipIntakeOptions,
): Promise<Preview | null> {
  const archive = await pickZipArchive(options);
  return archive === null ? null : previewZip(archive, identify, options);
}

/**
 * Previews one picked archive without inflating a member the preview would keep out.
 *
 * The reader's refusals (an oversized or malformed archive) are its own typed
 * errors; a member it refused is an excluded item.
 */
export async function previewZip(
  archive: PickedZipArchive,
  identify: Identify,
  options?: ZipIntakeOptions,
): Promise<Preview> {
  const listing = readZip(archive.bytes, {
    ...options,
    select: (path) => pathRefusal(path) === null,
  });
  const admitted: Candidate[] = [];
  const excluded: PreviewExclusion[] = [];
  for (const entry of listing.entries) {
    const container = entry.kind === "excluded" ? zipReason(entry) : null;
    const refused = exclusionOf(entry.path, entry.size, container);
    if (refused !== null) {
      excluded.push(refused);
      continue;
    }
    if (entry.bytes === null) {
      throw new Error(`the archive admitted \`${entry.path}\` without its bytes`);
    }
    admit(admitted, excluded, entry.path, entry.bytes);
  }
  return await settle(admitted, excluded, listing.truncated, identify);
}

/** Why the ZIP reader kept one entry out, in the preview's own words. */
function zipReason(entry: ZipEntry): ExclusionReason {
  const reason = entry.reason;
  if (reason === null) {
    throw new Error(`the archive listed \`${entry.path}\` as excluded without a reason`);
  }
  if (reason === "not_selected") {
    // The reader skipped a member the preview's own rule refuses; the rule is
    // asked again so the item reaches the user with that reason, not a generic one.
    const refused = pathRefusal(entry.path);
    if (refused === null) {
      throw new Error(`the archive skipped \`${entry.path}\`, but no preview rule refuses it`);
    }
    return refused;
  }
  switch (reason) {
    case "size":
    case "total":
    case "entries":
    case "depth":
    case "link":
      return reason;
    case "name_not_utf8":
      return "not_utf8";
    case "encrypted":
      return "encrypted";
    case "unsupported_compression":
      return "unsupported";
    case "corrupt":
      return "corrupt";
    case "absolute_path":
    case "path_escape":
      return "unsafe_path";
    case "invalid_name":
      return "invalid_name";
    case "duplicate":
      return "duplicate";
    case "ambiguous":
      return "ambiguous";
  }
}

/** One exclusion: the container's own reason, else why this intake cannot use the path. */
function exclusionOf(
  path: string,
  bytes: number,
  container: ExclusionReason | null,
): PreviewExclusion | null {
  const reason = container ?? pathRefusal(path);
  return reason === null ? null : exclusion(path, bytes, reason);
}

/** One excluded item with the sentence a user reads. */
function exclusion(path: string, bytes: number, reason: ExclusionReason): PreviewExclusion {
  return { path, bytes, reason, sentence: REASONS[reason] };
}

/** Decodes one read file, or keeps it out: no UTF-8, or no content at all. */
function admit(
  admitted: Candidate[],
  excluded: PreviewExclusion[],
  path: string,
  bytes: Uint8Array,
): void {
  if (bytes.length === 0) {
    excluded.push(exclusion(path, 0, "empty"));
    return;
  }
  const text = decodeSource(bytes);
  if (text === null) {
    excluded.push(exclusion(path, bytes.length, "not_utf8"));
    return;
  }
  admitted.push({ path, text, bytes: bytes.length });
}

/** The one settlement both containers reach: order, bounds, identity and aliases. */
async function settle(
  admitted: Candidate[],
  excluded: PreviewExclusion[],
  truncated: boolean,
  identify: Identify,
): Promise<Preview> {
  // The order is fixed before the identity query, so the same batch always asks
  // the same question and answers the same first path for equal content.
  admitted.sort((left, right) => comparePaths(left.path, right.path));
  const kept: Candidate[] = [];
  const seen = new Set<string>();
  for (const candidate of admitted) {
    if (seen.has(candidate.path)) {
      excluded.push(exclusion(candidate.path, candidate.bytes, "duplicate"));
      continue;
    }
    seen.add(candidate.path);
    if (kept.length >= MAX_DOCUMENTS) {
      truncated = true;
      excluded.push(exclusion(candidate.path, candidate.bytes, "entries"));
      continue;
    }
    kept.push(candidate);
  }

  const documents: PreviewDocument[] = [];
  if (kept.length > 0) {
    const identities = await identify({
      documents: kept.map((candidate) => ({ bytes: candidate.text, path: candidate.path })),
    });
    if (identities.length !== kept.length) {
      throw new Error(
        `the identity query answered ${identities.length} identities for ${kept.length} documents`,
      );
    }
    const byDigest = new Map<string, PreviewDocument>();
    kept.forEach((candidate, index) => {
      const identity = identities[index];
      const first = byDigest.get(identity.digest);
      if (first !== undefined) {
        first.aliases.push(candidate.path);
        excluded.push(exclusion(candidate.path, candidate.bytes, "alias"));
        return;
      }
      const document: PreviewDocument = {
        path: candidate.path,
        text: candidate.text,
        bytes: candidate.bytes,
        digest: identity.digest,
        present: identity.present,
        analyzed: identity.analyzed,
        // A present source whose run never finished every chunk is still work to do.
        eligible: !(identity.present && identity.analyzed),
        aliases: [],
      };
      byDigest.set(identity.digest, document);
      documents.push(document);
    });
  }
  excluded.sort((left, right) => comparePaths(left.path, right.path));
  return { documents, excluded, truncated };
}

