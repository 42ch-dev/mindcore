// The standard ZIP picker and the bounded byte reader the preview builds on.
//
// One archive is picked through Native Shell's own `Picker.pickFiles` and read
// here as bytes: the central directory is checked before anything is
// decompressed, every member is bounded, and `zlib.inflateRawSync` is given an
// output ceiling of its own, so a dishonest header cannot expand past the
// batch's budget. The result is the container listing the preview needs:
// display-only relative paths, the exact original bytes of every admitted
// member and a typed reason for every one kept out. Nothing is written,
// extracted or sent anywhere.

import { Picker } from "nsh";
import { inflateRawSync } from "zlib";

import { comparePaths } from "./normalize";

/** The defaults: a caller may lower any bound, or raise it up to the per-option ceilings below. */
export const ZIP_LIMITS = {
  /** The largest archive read, in bytes. */
  archiveBytes: 64 * 1024 * 1024,
  /** The most entries one listing answers, admitted and excluded together. */
  entries: 2_000,
  /** The first directory level excluded, matching the folder walk. */
  depth: 16,
  /** The largest member the listing inflates. */
  memberBytes: 8 * 1024 * 1024,
  /** The most output bytes attempted, including corrupt members. */
  totalBytes: 64 * 1024 * 1024,
} as const;

/** The ceiling past which a caller's bound is refused, by its option's name. */
const CAP = {
  maxArchiveBytes: 128 * 1024 * 1024,
  maxEntries: 20_000,
  maxDepth: 32,
  maxMemberBytes: 64 * 1024 * 1024,
  maxTotalBytes: 256 * 1024 * 1024,
} as const;

/** What a caller may ask the reader for; an absent field takes its default. */
export interface ZipIntakeOptions {
  /** The largest archive read, up to 128 MiB; absent: 64 MiB. */
  maxArchiveBytes?: number;
  /** The most entries a listing answers, up to 20,000; absent: 2,000. */
  maxEntries?: number;
  /** The first directory level excluded, up to 32; absent: 16. */
  maxDepth?: number;
  /** The largest member inflated, up to 64 MiB; absent: 8 MiB. */
  maxMemberBytes?: number;
  /** The most output bytes attempted, up to 256 MiB; absent: 64 MiB. */
  maxTotalBytes?: number;
  /**
   * The caller's own path policy: a member it answers `false` for is listed as
   * kept out and never inflated, so a body the preview would refuse is never read.
   */
  select?: (path: string) => boolean;
}

/** Whether a listing entry is a member within every bound or one kept out. */
export type ZipEntryKind = "file" | "excluded";

/**
 * Why a member is kept out.
 *
 * `size`, `total`, `entries` and `link` use the folder source's own words for
 * the same meaning, so the preview can render one sentence per reason for both
 * containers.
 */
export type ZipExclusionReason =
  /** Its declared size is past the per-member bound; it was not inflated. */
  | "size"
  /** The batch's byte budget ran out before it, in the listing's own order. */
  | "total"
  /** The entry bound stopped the listing; this entry is the first past it. */
  | "entries"
  /** A file or directory at the depth bound, standing for its whole subtree; its size is zero. */
  | "depth"
  /** A symlink, which the intake never follows. */
  | "link"
  /** An encrypted member, whose bytes this reader cannot open. */
  | "encrypted"
  /** A compression method other than stored or deflated. */
  | "unsupported_compression"
  /** Its offsets, sizes, bytes or CRC are not what the archive declares. */
  | "corrupt"
  /** An absolute name (`/x`, `C:x`, `\\x`). */
  | "absolute_path"
  /** A `.` or `..` segment, or a name that leaves the archive root. */
  | "path_escape"
  /** An empty segment, a backslash, or a NUL. */
  | "invalid_name"
  /** A name that is not UTF-8. */
  | "name_not_utf8"
  /** The same path an earlier member already answered. */
  | "duplicate"
  /** The same path as an earlier member once case and composition are folded. */
  | "ambiguous"
  /** The caller's own `select` kept it out; its body was never inflated. */
  | "not_selected";

/** One member as the preview reads it. */
export interface ZipEntry {
  /** Whether this is a member within every bound or one kept out. */
  kind: ZipEntryKind;
  /** The member's path below the archive root, `/`-separated and sorted by it. */
  path: string;
  /** The declared uncompressed size in bytes, or zero for a depth-cutoff subtree. */
  size: number;
  /** The member's exact original bytes, for a `"file"`; `null` otherwise. */
  bytes: Uint8Array | null;
  /** Why it is kept out, for an `"excluded"` entry; `null` otherwise. */
  reason: ZipExclusionReason | null;
}

/** What one read of an archive answered. */
export interface ZipListing {
  /** The entries, sorted by `path` so the folder and ZIP previews agree. */
  entries: ZipEntry[];
  /** Whether the entry bound stopped the listing before the archive ended. */
  truncated: boolean;
}

/** The archive a pick answered. */
export interface PickedZipArchive {
  /** The file's name as the picker reported it, for display only. */
  name: string;
  /** Its bytes, exactly as picked. */
  bytes: Uint8Array;
}

/** The codes a caller branches on; the messages are for people. */
export type ZipErrorCode =
  /** A bound is not a positive integer within the module's ceiling. */
  | "invalid_input"
  /** The archive is larger than the bound, so it was not read. */
  | "archive_too_large"
  /** No central directory this reader can follow: truncated, or malformed. */
  | "bad_archive"
  /** A split archive, whose other parts this reader does not have. */
  | "multi_disk";

/** A refusal of the archive as a whole. */
export class ZipError extends Error {
  /** What went wrong, for a caller to branch on. */
  readonly code: ZipErrorCode;

  constructor(code: ZipErrorCode, message: string) {
    super(message);
    this.name = "ZipError";
    this.code = code;
  }
}

/** The part of a picked file this module reads; `PickedFile` satisfies it. */
export interface PickedZipFile {
  /** The picked file, or `null` when its bytes were not read. */
  readonly file: Blob | null;
  /** Its name, for display only. */
  readonly name: string;
  /** Its size in bytes, read or not. */
  readonly size: number;
  /** `"tooLarge"` when the picker read no bytes. */
  readonly status: "read" | "tooLarge";
}

/** The bounds one read keeps, resolved from the caller's options. */
interface Limits {
  maxArchiveBytes: number;
  maxEntries: number;
  maxDepth: number;
  maxMemberBytes: number;
  maxTotalBytes: number;
}

/** Resolves and caps the caller's options; a refusal names the field and cap. */
function limitsOf(options: ZipIntakeOptions | undefined): Limits {
  const given = options ?? {};
  const limits = {
    maxArchiveBytes: given.maxArchiveBytes ?? ZIP_LIMITS.archiveBytes,
    maxEntries: given.maxEntries ?? ZIP_LIMITS.entries,
    maxDepth: given.maxDepth ?? ZIP_LIMITS.depth,
    maxMemberBytes: given.maxMemberBytes ?? ZIP_LIMITS.memberBytes,
    maxTotalBytes: given.maxTotalBytes ?? ZIP_LIMITS.totalBytes,
  };
  for (const field of Object.keys(limits) as (keyof Limits)[]) {
    const value = limits[field];
    if (!Number.isSafeInteger(value) || value < 1 || value > CAP[field]) {
      throw new ZipError("invalid_input", `\`${field}\` must be an integer from 1 to ${CAP[field]}`);
    }
  }
  return limits;
}

/** The standard picker: one archive, or `null` when the user cancelled. */
export async function pickZipArchive(options?: ZipIntakeOptions): Promise<PickedZipArchive | null> {
  const limits = limitsOf(options);
  const picked = await Picker.pickFiles({
    multiple: false,
    filters: [{ name: "ZIP", extensions: ["zip"] }],
    maxSize: limits.maxArchiveBytes,
  });
  return pickedArchive(picked);
}

/**
 * The picked files as one archive: `null` for a cancelled picker.
 *
 * The system picker answers `[]` when the user cancels, which is not an error;
 * a file it did not read (over `maxSize`) is refused as `archive_too_large`.
 */
export async function pickedArchive(
  picked: readonly PickedZipFile[],
): Promise<PickedZipArchive | null> {
  if (picked.length === 0) {
    return null;
  }
  const first = picked[0];
  if (first.status === "tooLarge" || first.file === null) {
    throw new ZipError(
      "archive_too_large",
      `\`${first.name}\` was not read: it is larger than the archive bound, or the picker gave no bytes`,
    );
  }
  return { name: first.name, bytes: new Uint8Array(await first.file.arrayBuffer()) };
}

/** One member the central directory answered, before its bytes are read. */
interface Member {
  path: string;
  method: number;
  crc: number;
  compressedSize: number;
  size: number;
  /** Where its data starts, from the archive's first byte. */
  dataOffset: number;
}

/** The archive's central directory, once its rings are verified. */
interface Directory {
  count: number;
  offset: number;
}

const EOCD = 0x06054b50;
const ZIP64_EOCD = 0x06064b50;
const ZIP64_LOCATOR = 0x07064b50;
const CENTRAL = 0x02014b50;
const LOCAL = 0x04034b50;
const ENCRYPTION_FLAGS = 0x0001 | 0x0040 | 0x2000;
const MAX_U16 = 0xffff;
const MAX_U32 = 0xffffffff;
const UTF8 = new TextDecoder("utf-8", { fatal: true });
const CRC_TABLE = (() => {
  const table = new Uint32Array(256);
  for (let index = 0; index < 256; index += 1) {
    let value = index;
    for (let bit = 0; bit < 8; bit += 1) {
      value = (value & 1) !== 0 ? 0xedb88320 ^ (value >>> 1) : value >>> 1;
    }
    table[index] = value >>> 0;
  }
  return table;
})();

/** Reads one archive's central directory and answers its bounded listing. */
export function readZip(bytes: Uint8Array, options?: ZipIntakeOptions): ZipListing {
  const limits = limitsOf(options);
  const select = options?.select ?? null;
  if (bytes.length > limits.maxArchiveBytes) {
    throw new ZipError(
      "archive_too_large",
      `the archive is ${bytes.length} bytes, past the ${limits.maxArchiveBytes} bound`,
    );
  }
  if (bytes.length < 22) {
    throw new ZipError("bad_archive", "the archive is too short to hold a central directory");
  }
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const directory = centralDirectory(bytes, view);

  const answered: ZipEntry[] = [];
  const members: Member[] = [];
  const seen = new Set<string>();
  const folded = new Set<string>();
  const cutoffs = new Set<string>();
  let truncated = false;

  let at = directory.offset;
  for (let index = 0; index < directory.count; index += 1) {
    if (at < 0 || at + 46 > bytes.length) {
      throw new ZipError("bad_archive", "the central directory runs past the archive");
    }
    if (view.getUint32(at, true) !== CENTRAL) {
      throw new ZipError("bad_archive", "a central directory entry has no signature");
    }
    const flags = view.getUint16(at + 8, true);
    const method = view.getUint16(at + 10, true);
    const declaredCrc = view.getUint32(at + 16, true);
    const declaredCompressed = view.getUint32(at + 20, true);
    const declaredSize = view.getUint32(at + 24, true);
    const nameLength = view.getUint16(at + 28, true);
    const extraLength = view.getUint16(at + 30, true);
    const commentLength = view.getUint16(at + 32, true);
    const madeBy = view.getUint16(at + 4, true);
    const external = view.getUint32(at + 38, true);
    const declaredOffset = view.getUint32(at + 42, true);
    const next = at + 46 + nameLength + extraLength + commentLength;
    if (next > bytes.length) {
      throw new ZipError("bad_archive", "a central directory entry runs past the archive");
    }
    const nameBytes = bytes.subarray(at + 46, at + 46 + nameLength);
    const extra = bytes.subarray(at + 46 + nameLength, at + 46 + nameLength + extraLength);
    // ZIP64 fills the fields the classic entry could not hold, in this order.
    let compressedSize = declaredCompressed;
    let size = declaredSize;
    let localOffset = declaredOffset;
    if (
      size === MAX_U32 ||
      compressedSize === MAX_U32 ||
      localOffset === MAX_U32
    ) {
      const zip64 = zip64Values(extra, size === MAX_U32, compressedSize === MAX_U32, localOffset === MAX_U32);
      if (size === MAX_U32) size = zip64.size;
      if (compressedSize === MAX_U32) compressedSize = zip64.compressedSize;
      if (localOffset === MAX_U32) localOffset = zip64.localOffset;
    }
    at = next;

    let path: string | null = null;
    try {
      path = UTF8.decode(nameBytes);
    } catch {
      // A name that is no UTF-8 has no dependable display path.
    }
    const mode = madeBy >> 8 === 3 ? external >>> 16 : 0;
    const kind = mode & 0o170000;
    const isDirectory = path !== null && (path.endsWith("/") || kind === 0o040000);
    let clean = path === null ? lossy(nameBytes) : path.replace(/\/$/, "");
    let refusal: ZipExclusionReason | null = null;
    if (
      path !== null &&
      (path.startsWith("/") ||
        path.startsWith("\\") ||
        (path.charCodeAt(0) < 0x80 && path.charCodeAt(1) === 0x3a))
    ) {
      refusal = "absolute_path";
    } else if (path !== null) {
      const segments = clean.split("/");
      const badSegment = segments.find(
        (segment) => segment === "" || segment === "." || segment === ".." || segment.includes("\\") || segment.includes("\0"),
      );
      if (badSegment !== undefined) {
        refusal = badSegment === ".." || badSegment === "." ? "path_escape" : "invalid_name";
      } else if (segments.length > limits.maxDepth || (isDirectory && segments.length === limits.maxDepth)) {
        // Explicit directories and implicit parents share one listing slot, and
        // every cutoff entry stands for a subtree whose size is not its own.
        clean = segments.slice(0, limits.maxDepth).join("/");
        if (cutoffs.has(clean)) continue;
        cutoffs.add(clean);
        size = 0;
        refusal = "depth";
      }
    }
    if (isDirectory && refusal !== "depth") continue;
    if (answered.length + members.length >= limits.maxEntries) {
      answered.push({ kind: "excluded", path: clean, size, bytes: null, reason: "entries" });
      truncated = true;
      break;
    }
    if (refusal !== null) {
      answered.push({ kind: "excluded", path: clean, size, bytes: null, reason: refusal });
      continue;
    }
    if (path === null) {
      answered.push({ kind: "excluded", path: clean, size, bytes: null, reason: "name_not_utf8" });
      continue;
    }
    const foldedPath = clean.normalize("NFC").toLowerCase();
    if (seen.has(clean)) {
      answered.push({ kind: "excluded", path: clean, size, bytes: null, reason: "duplicate" });
      continue;
    }
    if (folded.has(foldedPath)) {
      answered.push({ kind: "excluded", path: clean, size, bytes: null, reason: "ambiguous" });
      continue;
    }
    // An exact duplicate is answered before the policy, so each distinct path reaches select once.
    seen.add(clean);
    // The caller's policy runs before anything is inflated, so a body it refuses is never read.
    if (select !== null && !select(clean)) {
      answered.push({ kind: "excluded", path: clean, size, bytes: null, reason: "not_selected" });
      continue;
    }
    if (kind === 0o120000) {
      answered.push({ kind: "excluded", path: clean, size, bytes: null, reason: "link" });
      continue;
    }
    if ((flags & ENCRYPTION_FLAGS) !== 0) {
      answered.push({ kind: "excluded", path: clean, size, bytes: null, reason: "encrypted" });
      continue;
    }
    if (method !== 0 && method !== 8) {
      answered.push({ kind: "excluded", path: clean, size, bytes: null, reason: "unsupported_compression" });
      continue;
    }
    if (size > limits.maxMemberBytes) {
      answered.push({ kind: "excluded", path: clean, size, bytes: null, reason: "size" });
      continue;
    }
    const localName = localOffset + 30;
    if (
      localName > directory.offset ||
      view.getUint32(localOffset, true) !== LOCAL ||
      (view.getUint16(localOffset + 6, true) & ENCRYPTION_FLAGS) !== 0 ||
      view.getUint16(localOffset + 8, true) !== method ||
      view.getUint16(localOffset + 26, true) !== nameLength
    ) {
      answered.push({ kind: "excluded", path: clean, size, bytes: null, reason: "corrupt" });
      continue;
    }
    // With a data descriptor the local CRC and sizes may be zero.
    const dataOffset = localName + nameLength + view.getUint16(localOffset + 28, true);
    if (
      dataOffset + compressedSize > directory.offset ||
      !nameBytes.every((byte, index) => byte === bytes[localName + index])
    ) {
      answered.push({ kind: "excluded", path: clean, size, bytes: null, reason: "corrupt" });
      continue;
    }
    // Folded identity is reserved only for admitted members, so a variant an
    // earlier refusal kept out cannot block a later accepted member.
    folded.add(foldedPath);
    members.push({ path: clean, method, crc: declaredCrc, compressedSize, size, dataOffset });
  }

  // The order is fixed before the byte budget is applied, exactly as the
  // folder source does, so the same archive always admits the same members.
  members.sort((left, right) => comparePaths(left.path, right.path));
  let total = 0;
  for (const member of members) {
    if (total + member.size > limits.maxTotalBytes) {
      answered.push({ kind: "excluded", path: member.path, size: member.size, bytes: null, reason: "total" });
      continue;
    }
    // A failed inflate or checksum still spent its output allowance.
    total += member.size;
    const memberBytes = inflateMember(bytes, member, limits);
    if (memberBytes === null) {
      answered.push({ kind: "excluded", path: member.path, size: member.size, bytes: null, reason: "corrupt" });
      continue;
    }
    answered.push({ kind: "file", path: member.path, size: member.size, bytes: memberBytes, reason: null });
  }
  answered.sort((left, right) => comparePaths(left.path, right.path));
  return { entries: answered, truncated };
}

/** The central directory's place and member count, ZIP64 included. */
function centralDirectory(bytes: Uint8Array, view: DataView): Directory {
  const eocd = findEnd(bytes, view);
  let disk = view.getUint16(eocd + 4, true);
  let directoryDisk = view.getUint16(eocd + 6, true);
  let count = view.getUint16(eocd + 10, true);
  let offset = view.getUint32(eocd + 16, true);
  if (
    count === MAX_U16 ||
    offset === MAX_U32 ||
    view.getUint32(eocd + 12, true) === MAX_U32 ||
    view.getUint16(eocd + 8, true) === MAX_U16
  ) {
    const locator = eocd - 20;
    if (locator < 0 || view.getUint32(locator, true) !== ZIP64_LOCATOR) {
      throw new ZipError("bad_archive", "the archive needs a ZIP64 record it does not carry");
    }
    const record = safeNumber(view.getBigUint64(locator + 8, true));
    const disks = view.getUint32(locator + 16, true);
    if (record === null || record + 56 > bytes.length) {
      throw new ZipError("bad_archive", "the ZIP64 record is outside the archive");
    }
    if (view.getUint32(record, true) !== ZIP64_EOCD) {
      throw new ZipError("bad_archive", "the ZIP64 record has no signature");
    }
    disk = view.getUint32(record + 16, true);
    directoryDisk = view.getUint32(record + 20, true);
    const onDisk = safeNumber(view.getBigUint64(record + 24, true));
    const total = safeNumber(view.getBigUint64(record + 32, true));
    const directorySize = safeNumber(view.getBigUint64(record + 40, true));
    const directoryOffset = safeNumber(view.getBigUint64(record + 48, true));
    if (onDisk === null || total === null || directorySize === null || directoryOffset === null) {
      throw new ZipError("bad_archive", "the ZIP64 record's values are past this reader's range");
    }
    if (disks > 1 || disk !== 0 || directoryDisk !== 0 || onDisk !== total) {
      throw new ZipError("multi_disk", "the archive is split across disks");
    }
    if (directoryOffset + directorySize > bytes.length) {
      throw new ZipError("bad_archive", "the central directory is outside the archive");
    }
    count = total;
    offset = directoryOffset;
  } else if (disk !== 0 || directoryDisk !== 0 || view.getUint16(eocd + 8, true) !== count) {
    throw new ZipError("multi_disk", "the archive is split across disks");
  }
  if (offset + 46 * count > bytes.length) {
    throw new ZipError("bad_archive", "the central directory is outside the archive");
  }
  return { count, offset };
}

/** The end of central directory record's offset, or `bad_archive`. */
function findEnd(bytes: Uint8Array, view: DataView): number {
  const earliest = Math.max(0, bytes.length - 22 - MAX_U16);
  for (let at = bytes.length - 22; at >= earliest; at -= 1) {
    if (view.getUint32(at, true) === EOCD && at + 22 + view.getUint16(at + 20, true) === bytes.length) {
      return at;
    }
  }
  throw new ZipError("bad_archive", "the archive has no end of central directory record");
}

/** The ZIP64 extra field's numbers, in the order the classic fields ran out. */
function zip64Values(
  extra: Uint8Array,
  wantsSize: boolean,
  wantsCompressed: boolean,
  wantsOffset: boolean,
): { size: number; compressedSize: number; localOffset: number } {
  const view = new DataView(extra.buffer, extra.byteOffset, extra.byteLength);
  let at = 0;
  while (at + 4 <= extra.length) {
    const tag = view.getUint16(at, true);
    const length = view.getUint16(at + 2, true);
    if (at + 4 + length > extra.length) {
      break;
    }
    if (tag === 0x0001) {
      let cursor = at + 4;
      const end = cursor + length;
      const read = (): number | null => {
        if (cursor + 8 > end) return null;
        const value = safeNumber(view.getBigUint64(cursor, true));
        cursor += 8;
        return value;
      };
      const size = wantsSize ? read() : 0;
      const compressedSize = wantsCompressed ? read() : 0;
      const localOffset = wantsOffset ? read() : 0;
      if (size === null || compressedSize === null || localOffset === null) {
        throw new ZipError("bad_archive", "a ZIP64 extra field is too short");
      }
      return { size, compressedSize, localOffset };
    }
    at += 4 + length;
  }
  throw new ZipError("bad_archive", "a ZIP64 member has no ZIP64 extra field");
}

/** A `u64` as a JS number, or `null` past the exact range. */
function safeNumber(value: bigint): number | null {
  return value <= BigInt(Number.MAX_SAFE_INTEGER) ? Number(value) : null;
}

/** A name that is no UTF-8, shown with its undecodable bytes replaced. */
function lossy(nameBytes: Uint8Array): string {
  let out = "";
  for (const byte of nameBytes) {
    out += byte < 0x80 ? String.fromCharCode(byte) : "\u{fffd}";
  }
  return out;
}

/**
 * One member's exact bytes, or `null` when they are not what it declares.
 *
 * The inflater's own output ceiling is the member's declared size, so a header
 * that lies about its size cannot expand past it, and the total budget was
 * checked before this call.
 */
function inflateMember(bytes: Uint8Array, member: Member, limits: Limits): Uint8Array | null {
  const compressed = bytes.subarray(member.dataOffset, member.dataOffset + member.compressedSize);
  if (member.method === 0) {
    if (member.compressedSize !== member.size) {
      return null;
    }
    return crc32(compressed) === member.crc ? compressed : null;
  }
  let output: Uint8Array;
  try {
    output = new Uint8Array(
      inflateRawSync(compressed, { maxOutputLength: Math.min(limits.maxMemberBytes, member.size) }),
    );
  } catch {
    return null;
  }
  if (output.length !== member.size || crc32(output) !== member.crc) {
    return null;
  }
  return output;
}

/** CRC-32 (the ZIP one), table driven. */
function crc32(bytes: Uint8Array): number {
  let crc = 0xffffffff;
  for (let index = 0; index < bytes.length; index += 1) {
    crc = CRC_TABLE[(crc ^ bytes[index]) & 0xff] ^ (crc >>> 8);
  }
  return (crc ^ 0xffffffff) >>> 0;
}
