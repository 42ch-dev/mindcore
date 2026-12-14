// The one normalization a folder listing and a ZIP listing pass through before
// the preview: the exact UTF-8 text of an admitted file, its display-relative
// path, the path order both containers share, and the one exclusion vocabulary
// a user reads. Nothing here touches a file, a dialog or a Mind.

/**
 * The most documents the generated identity query identifies in one batch.
 *
 * The picker's own entry bound is a separate safety cap; this is the public
 * query's limit and the preview never sends more than it.
 */
export const MAX_DOCUMENTS = 2_000;

/** The longest display path the generated identity query accepts, in UTF-8 bytes. */
export const MAX_PATH_BYTES = 1_024;

/** Why one listed item is not part of the preview. */
export type ExclusionReason =
  /** An extension this intake never reads, such as PDF, an image or audio. */
  | "not_text"
  /** A system file, such as `.DS_Store` or `__MACOSX/`. */
  | "system"
  /** A temporary file, such as an editor swap file or an Office lock file. */
  | "temp"
  /** A file with no content at all. */
  | "empty"
  /** A link, which neither container follows. */
  | "link"
  /** A directory past the depth bound; it stands for everything below it. */
  | "depth"
  /** A file larger than the per-file bound. */
  | "size"
  /** A file the batch's byte budget could not fit, in the shared path order. */
  | "total"
  /** The entry bound stopped the container, or this batch reached the document bound. */
  | "entries"
  /** A directory entry that is no regular file: a socket, a device, a fifo. */
  | "not_file"
  /** An entry that changed, vanished or could not be read. */
  | "unreadable"
  /** A name or a content that is not UTF-8. */
  | "not_utf8"
  /** An absolute name, or one with a `.` or `..` segment. */
  | "unsafe_path"
  /** An empty segment, a backslash, or a control character in the name. */
  | "invalid_name"
  /** A path past the identity query's 1,024-byte bound. */
  | "path_too_long"
  /** The same path an earlier entry already answered. */
  | "duplicate"
  /** The same path as an earlier entry once case and composition are folded. */
  | "ambiguous"
  /** The caller's selection kept this path out before its body was read. */
  | "not_selected"
  /** The same content as an earlier document, whose first path is kept. */
  | "alias"
  /** An encrypted member, whose bytes the ZIP reader cannot open. */
  | "encrypted"
  /** A compression method the ZIP reader does not support. */
  | "unsupported"
  /** Bytes that are not what their container declares. */
  | "corrupt";

/** The one everyday sentence a user reads for each reason. */
export const REASONS: Record<ExclusionReason, string> = {
  not_text: "不是 TXT 或 Markdown 文本",
  system: "是系统文件，不是资料",
  temp: "是临时文件，不是资料",
  empty: "文件是空的",
  link: "是链接，没有跟随",
  depth: "文件夹层级太深，没有展开",
  size: "文件太大，超过了本次上限",
  total: "本批资料已经到总量上限",
  entries: "文件数量超过了本次上限",
  not_file: "不是普通文件",
  unreadable: "读取时发生了变化，或者已经读不到",
  not_utf8: "不是 UTF-8 文本",
  unsafe_path: "路径指向了所选位置之外",
  invalid_name: "文件名无法安全使用",
  path_too_long: "路径太长，超过了 1024 字节",
  duplicate: "和前面的文件路径相同",
  ambiguous: "和前面的文件路径只差大小写或写法",
  not_selected: "没有选择这份材料",
  alias: "内容和另一份文档相同，只保留第一份",
  encrypted: "文件已加密，读不出内容",
  unsupported: "压缩方式不受支持",
  corrupt: "文件已损坏",
};

/** The extensions the preview reads as text, lower case and without the dot. */
const TEXT_EXTENSIONS: Record<string, true> = { md: true, markdown: true, txt: true };

/** The file names an operating system or an archive tool writes, lower case. */
const SYSTEM_NAMES: Record<string, true> = {
  ".ds_store": true,
  "thumbs.db": true,
  "desktop.ini": true,
};

/** The extensions a temporary file carries, lower case and without the dot. */
const TEMP_EXTENSIONS: Record<string, true> = {
  tmp: true,
  temp: true,
  swp: true,
  swo: true,
  bak: true,
};

/** Strict, and keeping a leading byte order mark so the text re-encodes exactly. */
const UTF8 = new TextDecoder("utf-8", { fatal: true, ignoreBOM: true });

const ENCODER = new TextEncoder();

/**
 * One file's exact text, or `null` when its bytes are no UTF-8.
 *
 * The decoder is fatal and keeps the byte order mark, and nothing normalizes
 * line endings, so encoding the answer again yields the admitted bytes.
 */
export function decodeSource(bytes: Uint8Array): string | null {
  try {
    return UTF8.decode(bytes);
  } catch {
    return null;
  }
}

/**
 * The path order both containers share: by code point.
 *
 * A code point's UTF-8 bytes sort in the same order, so this is the folder
 * module's byte order, and it is not JavaScript's `<`, which compares UTF-16
 * code units and differs for a name with an astral character.
 */
export function comparePaths(left: string, right: string): number {
  let leftAt = 0;
  let rightAt = 0;
  while (leftAt < left.length && rightAt < right.length) {
    const leftPoint = left.codePointAt(leftAt) ?? 0;
    const rightPoint = right.codePointAt(rightAt) ?? 0;
    if (leftPoint !== rightPoint) {
      return leftPoint < rightPoint ? -1 : 1;
    }
    leftAt += leftPoint > 0xffff ? 2 : 1;
    rightAt += rightPoint > 0xffff ? 2 : 1;
  }
  if (leftAt < left.length) return 1;
  if (rightAt < right.length) return -1;
  return 0;
}

/**
 * Why the preview never opens an item of this name, or `null` when it might.
 *
 * Reading only the name is what keeps an excluded item's body unread, so the
 * container can skip it before it inflates anything.
 */
export function nameExclusion(path: string): ExclusionReason | null {
  const base = path.slice(path.lastIndexOf("/") + 1).toLowerCase();
  if (SYSTEM_NAMES[base] === true || base.startsWith("._") ||
    path.split("/").some((segment) => segment.toLowerCase() === "__macosx")) {
    return "system";
  }
  if (base.endsWith("~") || base.startsWith("~$")) {
    return "temp";
  }
  const dot = base.lastIndexOf(".");
  if (dot === -1) {
    return "not_text";
  }
  const extension = base.slice(dot + 1);
  if (TEMP_EXTENSIONS[extension] === true) {
    return "temp";
  }
  return TEXT_EXTENSIONS[extension] === true ? null : "not_text";
}

/**
 * Why the identity query would refuse this path, or `null` when it accepts it.
 *
 * The query refuses the whole batch for one bad path, so the preview applies
 * its own rule first and keeps that item out instead: a relative path of at
 * most 1,024 bytes, no control character, no `.` or `..` segment.
 */
export function pathExclusion(path: string): ExclusionReason | null {
  if (path.length === 0) {
    return "invalid_name";
  }
  if (ENCODER.encode(path).length > MAX_PATH_BYTES) {
    return "path_too_long";
  }
  for (let at = 0; at < path.length; at += 1) {
    const code = path.charCodeAt(at);
    if (code <= 0x1f || (code >= 0x7f && code <= 0x9f)) {
      return "invalid_name";
    }
  }
  // The query's own idea of absolute: no root, no UNC share, no drive letter. The colon is the
  // second byte, so only an ASCII first character can carry one: a multi-byte first character
  // puts a continuation byte there instead.
  if (
    path.startsWith("/") ||
    path.startsWith("\\") ||
    (path.charCodeAt(0) < 0x80 && path.charCodeAt(1) === 0x3a)
  ) {
    return "unsafe_path";
  }
  if (path.includes("\\")) {
    return "invalid_name";
  }
  for (const segment of path.split("/")) {
    if (segment === "") {
      return "invalid_name";
    }
    if (segment === "." || segment === "..") {
      return "unsafe_path";
    }
  }
  return null;
}

/** The first reason this path cannot be admitted as it is, name and path together. */
export function pathRefusal(path: string): ExclusionReason | null {
  return pathExclusion(path) ?? nameExclusion(path);
}
