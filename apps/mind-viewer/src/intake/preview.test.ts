// Headless previews use a folder selection adapter and archive bytes. The
// offline fixture runner supplies the real synthetic folders and deflated ZIPs.
import { expect, test } from "nsh/test";
import process from "process";
import { MindcoreClient } from "mindcore";
import type { FolderListing, FolderReason } from "folder-source";

import { MAX_DOCUMENTS, REASONS } from "./normalize";
import {
  pickedFolder,
  previewFolder,
  previewZip,
  type FolderIntake,
  type Identify,
} from "./preview";
import { ZipError, pickedArchive } from "./zip";

function bytes(text: string): Uint8Array {
  return new TextEncoder().encode(text);
}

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

function crc32(data: Uint8Array): number {
  let crc = 0xffffffff;
  for (const byte of data) {
    crc = CRC_TABLE[(crc ^ byte) & 0xff] ^ (crc >>> 8);
  }
  return (crc ^ 0xffffffff) >>> 0;
}

function le16(value: number): number[] {
  return [value & 0xff, (value >>> 8) & 0xff];
}

function le32(value: number): number[] {
  return [
    value & 0xff,
    (value >>> 8) & 0xff,
    (value >>> 16) & 0xff,
    (value >>> 24) & 0xff,
  ];
}

interface ArchiveMember {
  name: string | Uint8Array;
  /** Its stored content; absent: nothing. */
  data?: Uint8Array;
  /** The general-purpose flags written; absent: 0. */
  flags?: number;
  /** The CRC written; absent: the content's. */
  crc?: number;
  /** The unix mode in the external attributes; default a regular file. */
  mode?: number;
}

/** A stored-only archive for small, individually constructed cases. */
function buildZip(members: readonly ArchiveMember[]): Uint8Array {
  const local: number[] = [];
  const central: number[] = [];
  const offsets: number[] = [];
  for (const member of members) {
    const name = typeof member.name === "string" ? bytes(member.name) : member.name;
    const data = member.data ?? new Uint8Array(0);
    const crc = member.crc ?? crc32(data);
    const flags = member.flags ?? 0;
    offsets.push(local.length);
    local.push(
      0x50, 0x4b, 0x03, 0x04,
      ...le16(20), ...le16(flags), ...le16(0), ...le16(0), ...le16(0),
      ...le32(crc), ...le32(data.length), ...le32(data.length),
      ...le16(name.length), ...le16(0),
      ...name, ...data,
    );
  }
  for (const [index, member] of members.entries()) {
    const name = typeof member.name === "string" ? bytes(member.name) : member.name;
    const data = member.data ?? new Uint8Array(0);
    const crc = member.crc ?? crc32(data);
    const flags = member.flags ?? 0;
    central.push(
      0x50, 0x4b, 0x01, 0x02,
      ...le16(0x0314), ...le16(20), ...le16(flags), ...le16(0), ...le16(0), ...le16(0),
      ...le32(crc), ...le32(data.length), ...le32(data.length),
      ...le16(name.length), ...le16(0), ...le16(0), ...le16(0), ...le16(0),
      ...le32((member.mode ?? 0o100644) << 16), ...le32(offsets[index]),
      ...name,
    );
  }
  const end = [
    0x50, 0x4b, 0x05, 0x06,
    ...le16(0), ...le16(0), ...le16(members.length), ...le16(members.length),
    ...le32(central.length), ...le32(local.length), ...le16(0),
  ];
  return new Uint8Array([...local, ...central, ...end]);
}

interface Listed {
  path: string;
  /** Its body; absent: the listing answers no bytes for it. */
  data?: Uint8Array;
  /** The reason the folder module kept it out; absent: it is a file. */
  reason?: FolderReason;
  /** The size the listing declares; absent: its body's. */
  size?: number;
  /** The refusal its read answers before any bytes; absent: it reads. */
  refuse?: "TOO_LARGE" | "BUDGET_EXHAUSTED";
}

/** The pick's byte bounds, as the real module keeps them. */
interface FolderLimits {
  maxFileBytes?: number;
  maxTotalBytes?: number;
}

/** One folder listing and its reads, as the module would answer them. */
function folderOf(
  listed: readonly Listed[],
  truncated = false,
  limits: FolderLimits = {},
) {
  const bodies = new Map(listed.map((entry) => [entry.path, entry.data]));
  const sizes = new Map(
    listed.map((entry) => [entry.path, entry.size ?? entry.data?.length ?? 0]),
  );
  const refusals = new Map(
    listed
      .filter((entry) => entry.refuse !== undefined)
      .map((entry) => [entry.path, entry.refuse]),
  );
  const reads: string[] = [];
  const charged = new Set<string>();
  let total = 0;
  let closes = 0;
  const intake: FolderIntake = {
    async list(): Promise<FolderListing> {
      charged.clear();
      total = 0;
      return {
        entries: listed.map((entry) => ({
          name: entry.path,
          path: entry.path,
          kind: entry.reason === undefined ? "file" : "excluded",
          bytes: entry.size ?? entry.data?.length ?? 0,
          reason: entry.reason ?? null,
        })),
        truncated,
      };
    },
    async read(name: string) {
      reads.push(name);
      const refused = refusals.get(name);
      if (refused !== undefined) {
        throw Object.assign(new Error(`\`${name}\` is refused`), { code: refused });
      }
      const body = bodies.get(name);
      if (body === undefined) {
        throw Object.assign(new Error(`\`${name}\` changed since the listing`), {
          code: "ENTRY_CHANGED",
        });
      }
      // The module's own accounting: the per-file bound, then the batch's, and
      // a second read of an already charged file is free.
      const size = sizes.get(name) ?? 0;
      if (!charged.has(name)) {
        if (limits.maxFileBytes !== undefined && size > limits.maxFileBytes) {
          throw Object.assign(new Error(`\`${name}\` is too large`), { code: "TOO_LARGE" });
        }
        if (limits.maxTotalBytes !== undefined && total + size > limits.maxTotalBytes) {
          throw Object.assign(new Error(`\`${name}\` passes the batch bound`), {
            code: "BUDGET_EXHAUSTED",
          });
        }
      }
      charged.add(name);
      total += size;
      return { name, bytes: body };
    },
    close(): void {
      closes += 1;
    },
  };
  return { intake, reads, closes: () => closes };
}

/** Equal content is an equal digest, and nothing is in the Mind yet. */
const contentIdentity: Identify = async ({ documents }) =>
  documents.map((document) => ({
    digest: `content:${document.bytes}`,
    present: false,
    analyzed: false,
  }));

/** The October batch: seven documents and the five items a preview keeps out. */
const CORPUS = [
  { path: "10-21 观测记录.md", text: "# 观测记录\n\n- 10 月 21 日，晴，湖面结薄冰。\n" },
  { path: "10-21 值班记录.md", text: "# 值班记录\r\n\r\n守夜：程野。\r\n" },
  { path: "10-22 站务会议.md", text: "# 站务会议\n\n10 月 22 日，讨论围网。\n" },
  { path: "10-22 天气通报.md", text: "# 天气通报\n\n北风 5 级，能见度 2 公里。\n" },
  { path: "10-23 图书清单.md", text: "# 图书清单\n\n1. 湖岸植物志\n" },
  { path: "10-23 食堂菜单.md", text: "# 食堂菜单\n\n- 炖鱼\n- 米饭\n" },
  { path: "10-24 设备手册.txt", text: "设备手册\n\n每周校准一次。\n" },
] as const;

const KEPT_OUT = [
  { path: "10-25 巡检报告.pdf", reason: "not_text" },
  { path: "10-26 站区照片.jpg", reason: "not_text" },
  { path: "10-27 口述录音.m4a", reason: "not_text" },
  { path: "10-28 未记录.md", reason: "empty" },
  { path: ".DS_Store", reason: "system" },
] as const;

function excludedBody(path: string): Uint8Array {
  return path.endsWith(".md") ? new Uint8Array(0) : bytes(`不是文本：${path}`);
}

test("one folder and one archive answer the same documents, order and exclusions", async () => {
  const folder = folderOf([
    ...CORPUS.map((document) => ({ path: document.path, data: bytes(document.text) })),
    ...KEPT_OUT.map((item) => ({ path: item.path, data: excludedBody(item.path) })),
  ]);
  const archive = buildZip([
    ...CORPUS.map((document) => ({ name: document.path, data: bytes(document.text) })),
    ...KEPT_OUT.map((item) => ({ name: item.path, data: excludedBody(item.path) })),
  ]);

  const fromFolder = await pickedFolder(folder.intake, contentIdentity);
  const fromZip = await previewZip({ name: "十月.zip", bytes: archive }, contentIdentity);
  if (fromFolder === null) {
    throw new Error("a listed folder was no preview");
  }
  expect(fromFolder.documents.map((document) => document.path)).toEqual([
    "10-21 值班记录.md",
    "10-21 观测记录.md",
    "10-22 天气通报.md",
    "10-22 站务会议.md",
    "10-23 图书清单.md",
    "10-23 食堂菜单.md",
    "10-24 设备手册.txt",
  ]);
  expect(fromZip.documents.map((document) => document.path)).toEqual(
    fromFolder.documents.map((document) => document.path),
  );
  expect(fromZip.documents.map((document) => document.text)).toEqual(
    fromFolder.documents.map((document) => document.text),
  );
  expect(fromZip.excluded.map((item) => [item.path, item.reason, item.sentence])).toEqual(
    fromFolder.excluded.map((item) => [item.path, item.reason, item.sentence]),
  );
  expect(fromFolder.excluded.map((item) => [item.path, item.reason])).toEqual([
    [".DS_Store", "system"],
    ["10-25 巡检报告.pdf", "not_text"],
    ["10-26 站区照片.jpg", "not_text"],
    ["10-27 口述录音.m4a", "not_text"],
    ["10-28 未记录.md", "empty"],
  ]);
  // A name the preview refuses is never read: the seven documents and the empty
  // file, whose emptiness only a read can tell, were.
  expect(folder.reads).toEqual([
    ...CORPUS.map((document) => document.path),
    "10-28 未记录.md",
  ]);
  expect(folder.closes()).toBe(1);
});

test("every reason a folder reports reaches the user in the words for it", async () => {
  const long = `${"长".repeat(342)}a.md`;
  const folder = folderOf([
    { path: "链接.md", reason: "link" },
    { path: "深层", reason: "depth" },
    { path: "停止.md", reason: "entries" },
    { path: "太大.md", data: bytes("1234567890"), refuse: "TOO_LARGE" },
    { path: "超量.md", data: bytes("x"), refuse: "BUDGET_EXHAUSTED" },
    { path: "通道.sock", reason: "not_file" },
    { path: "\u{fffd}.md", reason: "not_utf8" },
    { path: "关闭.md", reason: "unreadable" },
    { path: "反斜杠\\名称.md" },
    { path: "../越过.md" },
    { path: "/绝对.md" },
    { path: long },
    { path: "消失.md" },
  ]);
  const preview = await previewFolder(folder.intake, contentIdentity);
  const answered = new Map(preview.excluded.map((item) => [item.path, item.reason]));
  expect(Object.fromEntries(answered)).toEqual({
    "链接.md": "link",
    深层: "depth",
    "停止.md": "entries",
    "太大.md": "size",
    "超量.md": "total",
    "通道.sock": "not_file",
    "\u{fffd}.md": "not_utf8",
    "关闭.md": "unreadable",
    "反斜杠\\名称.md": "invalid_name",
    "../越过.md": "unsafe_path",
    "/绝对.md": "unsafe_path",
    [long]: "path_too_long",
    "消失.md": "unreadable",
  });
  for (const item of preview.excluded) {
    expect(item.sentence).toBe(REASONS[item.reason]);
  }
  expect(preview.documents).toEqual([]);
});

test("every reason an archive reports reaches the user in the words for it", async () => {
  const archive = buildZip([
    { name: "../越过.md", data: bytes("x") },
    { name: "太大.md", data: bytes("1234567890") },
    { name: "加密.md", data: bytes("x"), flags: 0x0001 },
    { name: "损坏.md", data: bytes("x"), crc: 0x12345678 },
    { name: "同名.md", data: bytes("a") },
    { name: "同名.md", data: bytes("b") },
    { name: "大小写.md", data: bytes("c") },
    { name: "大小写.MD", data: bytes("d") },
    { name: new Uint8Array([0xff, 0x2e, 0x6d, 0x64]), data: bytes("e") },
    { name: "链接.md", data: new Uint8Array(0), mode: 0o120777 },
  ]);
  const preview = await previewZip({ name: "列举.zip", bytes: archive }, contentIdentity, {
    maxMemberBytes: 4,
  });
  expect(
    Object.fromEntries(preview.excluded.map((item) => [item.path, item.reason])),
  ).toEqual({
    "../越过.md": "unsafe_path",
    "太大.md": "size",
    "加密.md": "encrypted",
    "损坏.md": "corrupt",
    "同名.md": "duplicate",
    "大小写.MD": "ambiguous",
    "\u{fffd}.md": "not_utf8",
    "链接.md": "link",
  });
  expect(preview.documents.map((document) => document.path)).toEqual(["同名.md", "大小写.md"]);
  for (const item of preview.excluded) {
    expect(item.sentence).toBe(REASONS[item.reason]);
  }
});

test("what the preview would refuse is skipped before its body is read or inflated", async () => {
  const folder = folderOf([
    { path: "报告.pdf", data: bytes("%PDF-1.7 这是不会读的正文") },
    { path: "照片.jpg", data: bytes("\u{fffd}\u{fffd}") },
    { path: "笔记.md", data: bytes("# 笔记\n") },
  ]);
  const fromFolder = await previewFolder(folder.intake, contentIdentity);
  expect(folder.reads).toEqual(["笔记.md"]);
  expect(fromFolder.excluded.map((item) => item.reason)).toEqual(["not_text", "not_text"]);

  // The archive's member would be `corrupt` (and `size`) were it inflated; the
  // preview's name rule answers first, so its body is never read.
  const archive = buildZip([
    { name: "报告.pdf", data: bytes("%PDF-1.7 这是不会读的正文"), crc: 0x12345678 },
    { name: "上限.pdf", data: bytes("1234567890123456789012345") },
    { name: "笔记.md", data: bytes("ok") },
  ]);
  const fromZip = await previewZip({ name: "混合.zip", bytes: archive }, contentIdentity, {
    maxMemberBytes: 10,
  });
  expect(fromZip.documents.map((document) => document.path)).toEqual(["笔记.md"]);
  expect(fromZip.excluded.map((item) => [item.path, item.reason])).toEqual([
    ["上限.pdf", "not_text"],
    ["报告.pdf", "not_text"],
  ]);
});

test("folder and ZIP agree on second-byte colons and bare AppleDouble names", async () => {
  const documents = ["a:记录.md", "1:会议.md", "C:notes.md", "北:说明.md"].map((path) => ({
    path,
    text: `# ${path}\n`,
  }));
  const refused = ["._note.md", "资料/._note.txt"].map((path) => ({
    path,
    data: new Uint8Array([0xff]),
  }));
  const folder = folderOf([...documents.map((item) => ({ path: item.path, data: bytes(item.text) })), ...refused]);
  const archive = buildZip([
    ...documents.map((item) => ({ name: item.path, data: bytes(item.text) })),
    ...refused.map((item) => ({ name: item.path, data: item.data })),
  ]);
  const fromFolder = await previewFolder(folder.intake, contentIdentity);
  const fromZip = await previewZip({ name: "colon.zip", bytes: archive }, contentIdentity);
  const admitted = fromZip.documents.map((document) => document.path).sort();
  expect(admitted).toEqual(["北:说明.md"]);
  expect(fromZip.documents.map((document) => document.path)).toEqual(
    fromFolder.documents.map((document) => document.path),
  );
  expect(fromZip.excluded.map((item) => [item.path, item.reason])).toEqual([
    ["._note.md", "system"],
    ["1:会议.md", "unsafe_path"],
    ["C:notes.md", "unsafe_path"],
    ["a:记录.md", "unsafe_path"],
    ["资料/._note.txt", "system"],
  ]);
  expect(fromZip.excluded.map((item) => [item.path, item.reason])).toEqual(
    fromFolder.excluded.map((item) => [item.path, item.reason]),
  );
  expect(folder.reads).not.toContain("._note.md");
});

test("a caller's ZIP policy narrows admission and keeps repeated refusals distinct", async () => {
  const archive = buildZip([
    { name: "保留.md", data: bytes("kept") },
    { name: "跳过.md", data: bytes("skipped"), crc: 0x12345678 },
    { name: "跳过.md", data: bytes("duplicate"), crc: 0x12345678 },
    { name: "报告.pdf", data: bytes("not text") },
  ]);
  const selected: string[] = [];
  const preview = await previewZip({ name: "select.zip", bytes: archive }, contentIdentity, {
    select: (path) => {
      selected.push(path);
      return path === "保留.md";
    },
  });
  expect(selected.sort()).toEqual(["保留.md", "跳过.md"]);
  expect(preview.documents.map((document) => document.path)).toEqual(["保留.md"]);
  expect(preview.excluded.map((item) => [item.path, item.reason])).toEqual([
    ["报告.pdf", "not_text"],
    ["跳过.md", "not_selected"],
    ["跳过.md", "duplicate"],
  ]);
  expect(preview.excluded[1].sentence).toBe(REASONS.not_selected);
});

test("repeated preview-refused names keep the first reason and mark the duplicate", async () => {
  const archive = buildZip([
    { name: "报告.pdf", data: bytes("first") },
    { name: "报告.pdf", data: bytes("second") },
  ]);
  const preview = await previewZip({ name: "duplicates.zip", bytes: archive }, contentIdentity);
  expect(preview.excluded.map((item) => [item.path, item.reason])).toEqual([
    ["报告.pdf", "not_text"],
    ["报告.pdf", "duplicate"],
  ]);
});

test("a non-BMP name takes the same place in both containers, and the byte budget follows it", async () => {
  const astral = "😀.md";
  const bmp = "\u{fffd}.md";
  const documents = [
    { path: astral, text: "# 表情\n" },
    { path: bmp, text: "# 替换符\n" },
  ];
  const folder = await previewFolder(
    folderOf(documents.map((document) => ({ path: document.path, data: bytes(document.text) })))
      .intake,
    contentIdentity,
  );
  const archive = buildZip(
    documents.map((document) => ({ name: document.path, data: bytes(document.text) })),
  );
  // JavaScript's `<` would put the astral name first; both containers say otherwise.
  expect(folder.documents.map((document) => document.path)).toEqual([bmp, astral]);
  expect((await previewZip({ name: "x.zip", bytes: archive }, contentIdentity)).documents.map(
    (document) => document.path,
  )).toEqual([bmp, astral]);
  // The archive's byte budget runs in that order too, so the first path is admitted.
  const budgeted = await previewZip({ name: "x.zip", bytes: archive }, contentIdentity, {
    maxTotalBytes: bytes("# 替换符\n").length,
  });
  expect(budgeted.documents.map((document) => document.path)).toEqual([bmp]);
  expect(budgeted.excluded.map((item) => [item.path, item.reason])).toEqual([
    [astral, "total"],
  ]);
});

test("photos a folder lists never spend the notes' budget, and both containers agree", async () => {
  const skipped = [
    { path: "IMG_0001.jpg", data: new Uint8Array(200).fill(0x89) },
    { path: "IMG_0002.jpg", data: bytes("jpeg") },
    { path: "map.pdf", data: bytes("%PDF") },
  ];
  const notes = [
    { path: "笔记一.md", data: bytes("# 笔记一\n") },
    { path: "笔记二.txt", data: bytes("笔记二\n") },
  ];
  const budget = notes[0].data.length + notes[1].data.length;
  const listed = [...skipped, ...notes, { path: "追加.txt", data: bytes("x") }];
  const folder = folderOf(listed, false, { maxTotalBytes: budget });
  const fromFolder = await previewFolder(folder.intake, contentIdentity);
  expect(folder.reads).toEqual(["笔记一.md", "笔记二.txt", "追加.txt"]);
  expect(fromFolder.documents.map((document) => document.path)).toEqual([
    "笔记一.md",
    "笔记二.txt",
  ]);
  expect(fromFolder.excluded.map((item) => [item.path, item.reason])).toEqual([
    ...skipped.map(({ path }) => [path, "not_text"]),
    ["追加.txt", "total"],
  ]);

  const archive = buildZip(listed.map(({ path, data }) => ({ name: path, data })));
  const fromZip = await previewZip({ name: "照片.zip", bytes: archive }, contentIdentity, {
    maxTotalBytes: budget,
  });
  expect(fromZip.documents.map((document) => document.path)).toEqual(
    fromFolder.documents.map((document) => document.path),
  );
  expect(fromZip.documents.map((document) => document.text)).toEqual(
    fromFolder.documents.map((document) => document.text),
  );
  expect(fromZip.excluded.map((item) => [item.path, item.reason])).toEqual(
    fromFolder.excluded.map((item) => [item.path, item.reason]),
  );
});

test("an oversize photo is not_text either way, and an oversize note is size", async () => {
  const listed = [
    { path: "照片.jpg", data: new Uint8Array(200).fill(0x89) },
    { path: "笔记.md", data: bytes("# 笔记\n") },
    { path: "长篇.md", data: new Uint8Array(200).fill(0x23) },
  ];
  const folder = folderOf(listed, false, { maxFileBytes: 100, maxTotalBytes: 1_000 });
  const fromFolder = await previewFolder(folder.intake, contentIdentity);
  expect(folder.reads).toEqual(["笔记.md", "长篇.md"]);
  expect(fromFolder.documents.map((document) => document.path)).toEqual(["笔记.md"]);
  expect(fromFolder.excluded.map((item) => [item.path, item.reason])).toEqual([
    ["照片.jpg", "not_text"],
    ["长篇.md", "size"],
  ]);

  const archive = buildZip(
    listed.map((entry) => ({ name: entry.path, data: entry.data })),
  );
  const fromZip = await previewZip({ name: "混合.zip", bytes: archive }, contentIdentity, {
    maxMemberBytes: 100,
    maxTotalBytes: 1_000,
  });
  expect(fromZip.documents.map((document) => document.path)).toEqual(["笔记.md"]);
  expect(fromZip.excluded.map((item) => [item.path, item.reason])).toEqual([
    ["照片.jpg", "not_text"],
    ["长篇.md", "size"],
  ]);
});

test("each container's own bounds keep their own reasons", async () => {
  const archive = buildZip([
    { name: "a.md", data: bytes("aa") },
    { name: "b.md", data: bytes("bb") },
    { name: "c.md", data: bytes("ccc") },
  ]);
  const byMember = await previewZip({ name: "x.zip", bytes: archive }, contentIdentity, {
    maxMemberBytes: 2,
  });
  expect(byMember.excluded.map((item) => [item.path, item.reason])).toEqual([["c.md", "size"]]);
  expect(byMember.truncated).toBe(false);
  const byTotal = await previewZip({ name: "x.zip", bytes: archive }, contentIdentity, {
    maxTotalBytes: 4,
  });
  expect(byTotal.documents.map((document) => document.path)).toEqual(["a.md", "b.md"]);
  expect(byTotal.excluded.map((item) => [item.path, item.reason])).toEqual([["c.md", "total"]]);
  expect(byTotal.truncated).toBe(false);
  const byEntries = await previewZip({ name: "x.zip", bytes: archive }, contentIdentity, {
    maxEntries: 1,
  });
  expect(byEntries.documents.map((document) => document.path)).toEqual(["a.md"]);
  expect(byEntries.excluded.map((item) => [item.path, item.reason])).toEqual([
    ["b.md", "entries"],
  ]);
  expect(byEntries.truncated).toBe(true);
  const cut = await previewFolder(
    folderOf([{ path: "a.md", data: bytes("a") }], true).intake,
    contentIdentity,
  );
  expect(cut.truncated).toBe(true);

  const tooLarge = await previewZip({ name: "x.zip", bytes: archive }, contentIdentity, {
    maxArchiveBytes: 8,
  }).catch((error: unknown) => error);
  expect(tooLarge instanceof ZipError).toBe(true);
  expect((tooLarge as ZipError).code).toBe("archive_too_large");
});

test("the document bound is the identity query's own, not the picker's", async () => {
  const listed = Array.from({ length: MAX_DOCUMENTS }, (_, index) => ({
    path: `d${String(index).padStart(4, "0")}.md`,
    data: bytes(`# ${index}\n`),
  }));
  const requests: number[] = [];
  const identify: Identify = (batch) => {
    requests.push(batch.documents.length);
    return contentIdentity(batch);
  };
  const exact = await previewFolder(
    folderOf([...listed, listed[0], { path: "photo.jpg" }]).intake,
    identify,
  );
  expect(exact.truncated).toBe(false);
  expect(exact.documents.length).toBe(MAX_DOCUMENTS);
  expect(exact.excluded.map(({ path, reason }) => [path, reason])).toEqual([
    ["d0000.md", "duplicate"],
    ["photo.jpg", "not_text"],
  ]);

  // The overflow path comes first in the listing but last in display order.
  listed.unshift({ path: `d${MAX_DOCUMENTS}.md`, data: bytes(`# ${MAX_DOCUMENTS}\n`) });
  const preview = await previewFolder(folderOf(listed).intake, identify);
  expect(preview.truncated).toBe(true);
  expect(preview.documents.length).toBe(MAX_DOCUMENTS);
  expect(preview.excluded).toEqual([
    {
      path: `d${String(MAX_DOCUMENTS).padStart(4, "0")}.md`,
      bytes: bytes(`# ${MAX_DOCUMENTS}\n`).length,
      reason: "entries",
      sentence: REASONS.entries,
    },
  ]);

  const members = listed.map(({ path, data }) => ({ name: path, data }));
  const options = { maxEntries: MAX_DOCUMENTS + 2 };
  const overflow = await previewZip({ name: "over.zip", bytes: buildZip(members) }, identify, options);
  expect(overflow.truncated).toBe(true);
  expect(overflow.excluded).toEqual(preview.excluded);
  members.shift();
  const full = await previewZip({ name: "full.zip", bytes: buildZip(members) }, identify, options);
  expect(full.truncated).toBe(false);
  expect(full.excluded).toEqual([]);
  expect(requests).toEqual([MAX_DOCUMENTS, MAX_DOCUMENTS, MAX_DOCUMENTS, MAX_DOCUMENTS]);
});

test("equal content is one document at its first path, and the rest are aliases", async () => {
  const folder = folderOf([
    { path: "b.md", data: bytes("相同") },
    { path: "a.md", data: bytes("相同") },
    { path: "c.md", data: bytes("另一个") },
    { path: "d.md", data: bytes("第三个") },
  ]);
  const identify: Identify = async ({ documents }) =>
    documents.map((document) => ({
      digest: document.bytes,
      present: document.bytes !== "相同",
      analyzed: document.bytes === "另一个",
    }));
  const preview = await previewFolder(folder.intake, identify);
  expect(preview.documents.map((document) => document.path)).toEqual(["a.md", "c.md", "d.md"]);
  expect(preview.documents[0].aliases).toEqual(["b.md"]);
  // Already analyzed: nothing to run. Present but unfinished: still eligible.
  expect(preview.documents.map((d) => [d.present, d.analyzed, d.eligible])).toEqual([
    [false, false, true],
    [true, true, false],
    [true, false, true],
  ]);
  expect(preview.excluded.map((item) => [item.path, item.reason])).toEqual([["b.md", "alias"]]);
});

test("the text a preview keeps is the admitted bytes, and only UTF-8 is admitted", async () => {
  const source = new Uint8Array([0xef, 0xbb, 0xbf, ...bytes("标题\r\n第二行\r\n")]);
  const folder = folderOf([
    { path: "带标记.md", data: source },
    { path: "不是文本.md", data: new Uint8Array([0xff, 0xfe, 0x41]) },
    { path: "空的.md", data: new Uint8Array(0) },
  ]);
  const preview = await previewFolder(folder.intake, contentIdentity);
  expect(preview.documents.length).toBe(1);
  expect(Array.from(bytes(preview.documents[0].text))).toEqual(Array.from(source));
  expect(preview.documents[0].bytes).toBe(source.length);
  expect(preview.excluded.map((item) => [item.path, item.bytes, item.reason])).toEqual([
    ["不是文本.md", 3, "not_utf8"],
    ["空的.md", 0, "empty"],
  ]);
});

test("a cancelled pick is no result, an empty one is empty, and the folder always closes", async () => {
  expect(await pickedFolder(null, contentIdentity)).toBe(null);

  const empty = folderOf([]);
  expect(await pickedFolder(empty.intake, contentIdentity)).toEqual({
    documents: [],
    excluded: [],
    truncated: false,
  });
  expect(empty.reads).toEqual([]);
  expect(empty.closes()).toBe(1);

  const failing = folderOf([{ path: "a.md", data: bytes("a") }]);
  await expect(
    previewFolder(failing.intake, async () => {
      throw new Error("身份查询被拒绝");
    }),
  ).rejects.toThrow("身份查询被拒绝");
  expect(failing.closes()).toBe(1);

  const vanished = folderOf([{ path: "消失.md" }]);
  const vanishedPreview = await previewFolder(vanished.intake, contentIdentity);
  expect(vanishedPreview.excluded[0].reason).toBe("unreadable");
  expect(vanished.closes()).toBe(1);

  const gone = folderOf([{ path: "a.md", data: bytes("a") }]);
  gone.intake.read = async () => {
    throw Object.assign(new Error("选择已经关闭"), { code: "HANDLE_CLOSED" });
  };
  await expect(previewFolder(gone.intake, contentIdentity)).rejects.toThrow("选择已经关闭");
  expect(gone.closes()).toBe(1);
});

test("a picked archive over its bound is refused before any member is read", async () => {
  let thrown: unknown = null;
  try {
    await pickedArchive([
      { file: null, name: "十月.zip", size: 1_000_000, status: "tooLarge" },
    ]);
  } catch (error) {
    thrown = error;
  }
  expect(thrown instanceof ZipError).toBe(true);
  expect((thrown as ZipError).code).toBe("archive_too_large");
});

interface FixtureBatch {
  name: string;
  zip: number[];
  entries: {
    path: string;
    size: number;
    text?: string;
    reason?: "system" | "temp" | "empty" | "not_text";
  }[];
}

const input = process.env.MIND_VIEWER_INTAKE;
const staged: { root: string; batches: FixtureBatch[] } | undefined =
  input ? JSON.parse(input) : undefined;

if (staged) {
  for (const { name, zip, entries } of staged.batches) {
    test(`folder and deflated ZIP preview without importing: ${name}`, async () => {
      const client = await MindcoreClient.open({
        authorityRoot: `${staged.root}/${name}`,
        tenant: "viewer_intake",
        principalId: "caller_viewer",
      });
      try {
        const mind = await client.openMind((await client.createMind({ displayName: "白湖科考站" })).id);
        const identify: Identify = (batch) => mind.sourceIdentities(batch);
        const documents = entries.filter((entry) => !entry.reason);
        const maxTotalBytes = documents.reduce((total, entry) => total + entry.size, 0);
        const folder = folderOf(
          entries.map(({ path, size, text }) => ({
            path, size, data: text === undefined ? undefined : bytes(text),
          })),
          false,
          { maxTotalBytes },
        );
        const fromFolder = await pickedFolder(folder.intake, identify);
        const fromZip = await previewZip(
          { name: `${name}.zip`, bytes: new Uint8Array(zip) },
          identify,
          { maxTotalBytes },
        );
        expect(folder.closes()).toBe(1);
        expect(folder.reads).toEqual(entries.filter((e) => e.text !== undefined).map((e) => e.path));
        expect(fromZip).toEqual(fromFolder);
        expect(fromZip.truncated).toBe(false);
        expect(fromZip.documents.map((d) => [d.path, d.text, d.bytes])).toEqual(
          documents.map((d) => [d.path, d.text, d.size]),
        );
        expect(fromZip.excluded).toEqual(entries.flatMap(({ path, size, reason }) =>
          reason ? [{ path, bytes: size, reason, sentence: REASONS[reason] }] : [],
        ));
        const after = await mind.sourceIdentities({
          documents: fromZip.documents.map(({ path, text }) => ({ path, bytes: text })),
        });
        expect(after.map(({ present, analyzed }) => [present, analyzed])).toEqual(
          documents.map(() => [false, false]),
        );
        expect(fromZip.documents.map((d) => [d.digest, d.present, d.analyzed, d.eligible])).toEqual(
          after.map(({ digest }) => [digest, false, false, true]),
        );
      } finally {
        await client.close();
      }
    }, 120_000);
  }
}

test("the generated identity query answers equal content, and the preview follows it", async () => {
  // A test engine has no app data directory, so this run's authority lives in
  // the operating system's temporary storage; the preview itself writes nothing.
  const root = staged
    ? `${staged.root}/identity`
    : `/tmp/mind-viewer-intake-${Date.now()}-${Math.random().toString(36).slice(2)}`;
  const client = await MindcoreClient.open({
    authorityRoot: root,
    tenant: "viewer_intake",
    principalId: "caller_viewer",
  });
  try {
    const mind = await client.openMind((await client.createMind({ displayName: "白湖科考站" })).id);
    const identities = await mind.sourceIdentities({
      documents: [
        { bytes: "# 观测\n", path: "10-21 观测.md" },
        { bytes: "# 观测\n", path: "10-21 观测副本.md" },
        { bytes: "# 公告\n", path: "10-22 公告.md" },
      ],
    });
    expect(identities.length).toBe(3);
    expect(identities[0].digest).toBe(identities[1].digest);
    expect(identities[0].digest === identities[2].digest).toBe(false);
    expect(/^[0-9a-f]{64}$/.test(identities[0].digest)).toBe(true);
    expect(identities.map((identity) => identity.present)).toEqual([false, false, false]);
    expect(identities.map((identity) => identity.analyzed)).toEqual([false, false, false]);

    const archive = buildZip([
      { name: "10-21 观测.md", data: bytes("# 观测\n") },
      { name: "10-21 观测副本.md", data: bytes("# 观测\n") },
      { name: "10-22 公告.md", data: bytes("# 公告\n") },
    ]);
    const preview = await previewZip({ name: "十月.zip", bytes: archive }, (batch) =>
      mind.sourceIdentities(batch),
    );
    expect(preview.documents.map((document) => document.path)).toEqual([
      "10-21 观测.md",
      "10-22 公告.md",
    ]);
    expect(preview.documents[0].digest).toBe(identities[0].digest);
    expect(preview.documents[0].aliases).toEqual(["10-21 观测副本.md"]);
    expect(preview.excluded.map((item) => [item.path, item.reason])).toEqual([
      ["10-21 观测副本.md", "alias"],
    ]);
    expect(preview.documents.every((document) => document.eligible)).toBe(true);
  } finally {
    await client.close();
  }
}, 120_000);

