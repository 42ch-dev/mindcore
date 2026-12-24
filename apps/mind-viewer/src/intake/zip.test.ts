// The ZIP intake against archives built byte by byte here: the reader's
// bounds, its refusals and its exact bytes, with no file, no dialog and no
// network. Every archive is deterministic and a few hundred bytes.
import { expect, test } from "nsh/test";
import { deflateRawSync } from "zlib";

import { previewZip } from "./preview";
import {
  ZIP_LIMITS,
  ZipError,
  pickedArchive,
  pickZipArchive,
  readZip,
  type ZipErrorCode,
  type ZipExclusionReason,
  type ZipListing,
} from "./zip";

/** CRC-32 by the textbook bit algorithm, the archive builder's own oracle. */
function oracleCrc(bytes: Uint8Array): number {
  let crc = 0xffffffff;
  for (const byte of bytes) {
    crc ^= byte;
    for (let bit = 0; bit < 8; bit += 1) {
      crc = (crc >>> 1) ^ (0xedb88320 & -(crc & 1));
    }
  }
  return (crc ^ 0xffffffff) >>> 0;
}

function bytes(text: string): Uint8Array {
  return new TextEncoder().encode(text);
}

function sameBytes(left: Uint8Array | null, right: Uint8Array): boolean {
  if (left === null || left.length !== right.length) {
    return false;
  }
  return left.every((byte, index) => byte === right[index]);
}

function le16(value: number): number[] {
  return [value & 0xff, (value >>> 8) & 0xff];
}

function le32(value: number): number[] {
  return [value & 0xff, (value >>> 8) & 0xff, (value >>> 16) & 0xff, (value >>> 24) & 0xff];
}

function le64(value: number): number[] {
  const out: number[] = [];
  let rest = value;
  for (let index = 0; index < 8; index += 1) {
    out.push(rest % 256);
    rest = Math.floor(rest / 256);
  }
  return out;
}

function put(target: number[], part: Iterable<number>): void {
  for (const byte of part) {
    target.push(byte);
  }
}

interface MemberSpec {
  name: string | Uint8Array;
  /** Its uncompressed content; absent: empty. */
  data?: Uint8Array;
  /** 0 stored (default) or 8 deflated. */
  method?: 0 | 8;
  flags?: number;
  /** The CRC written; absent: the content's. */
  crc?: number;
  /** The uncompressed size written; absent: the content's length. */
  declaredSize?: number;
  /** The compressed bytes written; absent: the content, deflated when method 8. */
  payload?: Uint8Array;
  /** The compressed size written; absent: the payload's length. */
  declaredCompressed?: number;
  /** The unix mode in the external attributes; default a regular file. */
  mode?: number;
  /** Write the sizes and the local offset into a ZIP64 extra field. */
  zip64?: boolean;
  /** Write this instead of the member's own local header offset. */
  localOffset?: number;
}

interface ArchiveOptions {
  /** Route the directory through a ZIP64 end record and locator. */
  zip64Record?: boolean;
  /** The disk the end record names; 0 (default) is one disk. */
  disk?: number;
  /** The locator's disk count; 1 (default) is one disk. */
  zip64Disks?: number;
  /** Write this instead of the directory's offset. */
  cdOffset?: number;
}

/** One small archive, its local headers, its directory and its end record. */
function buildZip(specs: readonly MemberSpec[], options: ArchiveOptions = {}): Uint8Array {
  const local: number[] = [];
  const central: number[] = [];
  const offsets: number[] = [];
  for (const spec of specs) {
    const name = typeof spec.name === "string" ? bytes(spec.name) : spec.name;
    const data = spec.data ?? new Uint8Array(0);
    const payload = spec.payload ?? (spec.method === 8 ? new Uint8Array(deflateRawSync(data)) : data);
    const size = spec.declaredSize ?? data.length;
    const compressed = spec.declaredCompressed ?? payload.length;
    const crc = spec.crc ?? oracleCrc(data);
    const flags = spec.flags ?? 0;
    const method = spec.method ?? 0;
    const descriptor = (flags & 0x0008) !== 0;
    offsets.push(local.length);
    put(local, [
      ...le32(0x04034b50),
      ...le16(20),
      ...le16(flags),
      ...le16(method),
      ...le16(0),
      ...le16(0x21),
      ...le32(descriptor ? 0 : crc),
      ...le32(descriptor ? 0 : compressed),
      ...le32(descriptor ? 0 : size),
      ...le16(name.length),
      ...le16(0),
      ...name,
      ...payload,
    ]);
    if (descriptor) {
      put(local, [...le32(0x08074b50), ...le32(crc), ...le32(compressed), ...le32(size)]);
    }
  }
  for (let index = 0; index < specs.length; index += 1) {
    const spec = specs[index];
    const name = typeof spec.name === "string" ? bytes(spec.name) : spec.name;
    const data = spec.data ?? new Uint8Array(0);
    const payload = spec.payload ?? (spec.method === 8 ? new Uint8Array(deflateRawSync(data)) : data);
    const size = spec.declaredSize ?? data.length;
    const compressed = spec.declaredCompressed ?? payload.length;
    const crc = spec.crc ?? oracleCrc(data);
    const localAt = spec.localOffset ?? offsets[index];
    const extra = spec.zip64
      ? [...le16(0x0001), ...le16(24), ...le64(size), ...le64(compressed), ...le64(localAt)]
      : [];
    put(central, [
      ...le32(0x02014b50),
      ...le16((3 << 8) | 45),
      ...le16(spec.zip64 ? 45 : 20),
      ...le16(spec.flags ?? 0),
      ...le16(spec.method ?? 0),
      ...le16(0),
      ...le16(0x21),
      ...le32(crc),
      ...le32(spec.zip64 ? 0xffffffff : compressed),
      ...le32(spec.zip64 ? 0xffffffff : size),
      ...le16(name.length),
      ...le16(extra.length),
      ...le16(0),
      ...le16(0),
      ...le16(0),
      ...le32((spec.mode ?? 0o100644) << 16 >>> 0),
      ...le32(spec.zip64 ? 0xffffffff : localAt),
      ...name,
      ...extra,
    ]);
  }
  const cdOffset = local.length;
  const out = [...local, ...central];
  const count = options.zip64Record ? 0xffff : specs.length;
  const cdSize = options.zip64Record ? 0xffffffff : central.length;
  const cdAt = options.zip64Record ? 0xffffffff : (options.cdOffset ?? cdOffset);
  if (options.zip64Record) {
    const recordAt = out.length;
    put(out, [
      ...le32(0x06064b50),
      ...le64(44),
      ...le16(45),
      ...le16(45),
      ...le32(options.disk ?? 0),
      ...le32(options.disk ?? 0),
      ...le64(specs.length),
      ...le64(specs.length),
      ...le64(central.length),
      ...le64(cdOffset),
    ]);
    put(out, [
      ...le32(0x07064b50),
      ...le32(0),
      ...le64(recordAt),
      ...le32(options.zip64Disks ?? 1),
    ]);
  }
  put(out, [
    ...le32(0x06054b50),
    ...le16(options.disk ?? 0),
    ...le16(options.disk ?? 0),
    ...le16(count),
    ...le16(count),
    ...le32(cdSize),
    ...le32(cdAt),
    ...le16(0),
  ]);
  return new Uint8Array(out);
}

function expectZipError(run: () => unknown, code: ZipErrorCode): void {
  try {
    run();
  } catch (error) {
    expect(error instanceof ZipError).toBe(true);
    expect((error as ZipError).code).toBe(code);
    return;
  }
  throw new Error(`expected a ZipError with code ${code}`);
}

function paths(listing: ZipListing): string[] {
  return listing.entries.map((entry) => entry.path);
}

function entryOf(listing: ZipListing, path: string) {
  const entry = listing.entries.find((candidate) => candidate.path === path);
  if (entry === undefined) {
    throw new Error(`no entry ${path} in ${JSON.stringify(paths(listing))}`);
  }
  return entry;
}

function reasonOf(listing: ZipListing, path: string): ZipExclusionReason | null {
  return entryOf(listing, path).reason;
}

const TEXT = "白湖科考站 · 十月观测\n第二行\n";

test("stored and deflated members answer the same exact bytes", () => {
  const source = bytes(TEXT);
  const stored = readZip(buildZip([{ name: "资料/白湖 观测.md", data: source, flags: 0x0800 }]));
  const deflated = readZip(
    buildZip([{ name: "资料/白湖 观测.md", data: source, method: 8, flags: 0x0800 }]),
  );
  const empty = readZip(buildZip([{ name: "empty.md", data: new Uint8Array(0), method: 8 }]));
  expect(entryOf(empty, "empty.md").kind).toBe("file");
  expect(entryOf(empty, "empty.md").bytes?.length).toBe(0);
  for (const listing of [stored, deflated]) {
    const entry = entryOf(listing, "资料/白湖 观测.md");
    expect(entry.kind).toBe("file");
    expect(entry.reason).toBe(null);
    expect(sameBytes(entry.bytes, source)).toBe(true);
    // The preview decodes strictly: admitted bytes are exact UTF-8.
    expect(new TextDecoder("utf-8", { fatal: true }).decode(entry.bytes ?? new Uint8Array(0))).toBe(TEXT);
  }
  expect(sameBytes(entryOf(stored, "资料/白湖 观测.md").bytes, entryOf(deflated, "资料/白湖 观测.md").bytes ?? new Uint8Array(0))).toBe(true);
});

test("the published CRC check value and a wrong one are told apart", () => {
  const check = bytes("123456789");
  // The CRC-32 check value of "123456789" is 0xCBF43926.
  const good = readZip(buildZip([{ name: "check.md", data: check, crc: 0xcbf43926 }]));
  expect(entryOf(good, "check.md").kind).toBe("file");
  const bad = readZip(buildZip([{ name: "check.md", data: check, crc: 0x12345678 }]));
  expect(reasonOf(bad, "check.md")).toBe("corrupt");
});

test("a declared size past the member bound is excluded without inflating", () => {
  const listing = readZip(
    buildZip([{ name: "big.md", data: bytes("x"), declaredSize: 9 * 1024 * 1024 }]),
    { maxMemberBytes: 1024 },
  );
  expect(reasonOf(listing, "big.md")).toBe("size");
  expect(entryOf(listing, "big.md").bytes).toBe(null);
});

test("the total bound follows the listing order, not the archive's", () => {
  const listing = readZip(
    buildZip([
      { name: "c.md", data: new Uint8Array(10).fill(0x63) },
      { name: "b.md", data: new Uint8Array(10).fill(0x62) },
      { name: "a.md", data: new Uint8Array(10).fill(0x61) },
    ]),
    { maxTotalBytes: 25 },
  );
  expect(entryOf(listing, "a.md").kind).toBe("file");
  expect(entryOf(listing, "b.md").kind).toBe("file");
  expect(reasonOf(listing, "c.md")).toBe("total");
  expect(listing.truncated).toBe(false);
});

test("failed checksums and output bounds spend the attempted bytes in path order", () => {
  for (const bad of [
    { data: bytes("four"), crc: 0 },
    { data: bytes("longer"), declaredSize: 4 },
    { data: bytes("few"), declaredSize: 4 },
  ]) {
    const listing = readZip(
      buildZip([
        { name: "b.md", method: 8, data: bytes("good") },
        { name: "a.md", method: 8, ...bad },
      ]),
      { maxTotalBytes: 4 },
    );
    expect(reasonOf(listing, "a.md")).toBe("corrupt");
    expect(reasonOf(listing, "b.md")).toBe("total");
  }
});

test("a depth cutoff represents the whole subtree before reads, limits and identity", async () => {
  const parent = "d/".repeat(15);
  const cutoff = `${parent}a`;
  const allowed = `${parent}b.md`;
  const archive = buildZip([
    { name: `${cutoff}/bad.md`, data: bytes("ok"), method: 8, crc: 0 },
    { name: `${cutoff}/` },
    { name: `${cutoff}/sub/hidden.md`, data: bytes("no"), localOffset: 999_999 },
    { name: allowed, data: bytes("ok"), method: 8 },
    { name: "z.md", data: bytes("ok") },
  ]);
  const preview = await previewZip(
    { name: "depth.zip", bytes: archive },
    async ({ documents }) => {
      expect(documents).toEqual([{ path: allowed, bytes: "ok" }, { path: "z.md", bytes: "ok" }]);
      return documents.map(({ bytes }) => ({ digest: bytes, present: false, analyzed: false }));
    },
    { maxEntries: 3, maxTotalBytes: 4 },
  );
  expect(preview.truncated).toBe(false);
  expect(preview.documents.map(({ path, aliases }) => [path, aliases])).toEqual([[allowed, ["z.md"]]]);
  expect(preview.excluded.map(({ path, reason, bytes }) => [path, reason, bytes])).toEqual([
    [cutoff, "depth", 0],
    ["z.md", "alias", 2],
  ]);
});

test("a file past the depth bound answers zero size", () => {
  const listing = readZip(buildZip([
    { name: "a/b/deep.md", data: bytes("x"), declaredSize: 9 * 1024 * 1024, localOffset: 999_999 },
  ]), { maxDepth: 2 });
  expect(entryOf(listing, "a/b").reason).toBe("depth");
  expect(entryOf(listing, "a/b").size).toBe(0);
  expect(entryOf(listing, "a/b").bytes).toBe(null);
});

test("a custom depth applies to implicit and empty directories, not root files", () => {
  const archive = buildZip([
    { name: "one/note.md", data: bytes("x") },
    { name: "two/" },
    { name: "root.md", data: bytes("ok") },
  ]);
  const listing = readZip(archive, { maxDepth: 1 });
  expect(listing.entries.map(({ path, reason }) => [path, reason])).toEqual([
    ["one", "depth"], ["root.md", null], ["two", "depth"],
  ]);
  expectZipError(() => readZip(archive, { maxDepth: 33 }), "invalid_input");
});

test("a corrupt member spends its attempted bytes exactly once", () => {
  const listing = readZip(
    buildZip([
      { name: "b.md", data: bytes("good") },
      { name: "a.md", data: bytes("bad!"), crc: 0 },
    ]),
    { maxTotalBytes: 4 },
  );
  expect(reasonOf(listing, "a.md")).toBe("corrupt");
  expect(reasonOf(listing, "b.md")).toBe("total");
});

test("the entry bound answers one marker and says it is truncated", () => {
  const listing = readZip(
    buildZip([
      { name: "a.md", data: bytes("a") },
      { name: "b.md", data: bytes("b") },
      { name: "c.md", data: bytes("c") },
    ]),
    { maxEntries: 2 },
  );
  expect(listing.truncated).toBe(true);
  expect(listing.entries.length).toBe(3);
  expect(listing.entries.filter((entry) => entry.reason === "entries").length).toBe(1);
  expect(paths(listing)).toEqual(["a.md", "b.md", "c.md"]);
});

test("a header that lies about its size cannot expand past the bound", () => {
  const liar = new Uint8Array(5000).fill(0x78);
  const listing = readZip(
    buildZip([{ name: "liar.md", data: liar, method: 8, declaredSize: 5 }]),
    { maxMemberBytes: 1024 },
  );
  expect(reasonOf(listing, "liar.md")).toBe("corrupt");
});

test("a size or CRC mismatch is corrupt, and a CRC passes only when exact", () => {
  const listing = readZip(
    buildZip([
      { name: "short.md", data: bytes("five!"), declaredSize: 10 },
      { name: "crc.md", data: bytes("kept"), crc: 0 },
    ]),
  );
  expect(reasonOf(listing, "short.md")).toBe("corrupt");
  expect(reasonOf(listing, "crc.md")).toBe("corrupt");
});

test("an exclusion before inflate does not spend the total budget", () => {
  const listing = readZip(
    buildZip([
      { name: "a.md", data: bytes("bad!"), crc: 0 },
      { name: "b.md", data: bytes("good") },
      { name: "c.md", data: bytes("packed"), method: 12 as 0 },
    ]),
    { maxTotalBytes: 8 },
  );
  expect(reasonOf(listing, "a.md")).toBe("corrupt");
  expect(entryOf(listing, "b.md").kind).toBe("file");
  expect(sameBytes(entryOf(listing, "b.md").bytes, bytes("good"))).toBe(true);
  expect(reasonOf(listing, "c.md")).toBe("unsupported_compression");
});

test("a member whose local header is not where it says is corrupt", () => {
  const listing = readZip(
    buildZip([{ name: "lost.md", data: bytes("lost"), localOffset: 999_999 }]),
  );
  expect(reasonOf(listing, "lost.md")).toBe("corrupt");
  expect(readZip(buildZip([])).entries).toEqual([]);
});

test("an accepted name cannot expose a refused local file to identity lookup", async () => {
  const secret = bytes("private");
  const archive = buildZip([
    { name: "note.tmp", data: secret },
    { name: "notes.md", data: secret, localOffset: 0 },
    { name: "safe.md", data: bytes("ok"), method: 8, flags: 0x0008 },
  ]);
  const preview = await previewZip({ name: "notes.zip", bytes: archive }, async ({ documents }) => {
    expect(documents).toEqual([{ path: "safe.md", bytes: "ok" }]);
    return documents.map(({ bytes }) => ({ digest: bytes, present: false, analyzed: false }));
  });
  expect(preview.documents.map(({ path, text }) => [path, text])).toEqual([["safe.md", "ok"]]);
  expect(preview.excluded.map(({ path, reason }) => [path, reason])).toEqual([
    ["note.tmp", "temp"], ["notes.md", "corrupt"],
  ]);
});

test("conflicting local encryption flags, method or name length are corrupt", () => {
  for (const [offset, value] of [[6, 1], [6, 0x40], [8, 8], [26, 3]]) {
    const archive = buildZip([{ name: "a.md", data: bytes("note") }]);
    archive.set(le16(value), offset);
    expect(reasonOf(readZip(archive), "a.md")).toBe("corrupt");
  }
});

test("a truncated archive and a bad directory offset are bad archives", () => {
  const archive = buildZip([{ name: "a.md", data: bytes("a") }]);
  expectZipError(() => readZip(archive.subarray(0, archive.length - 10)), "bad_archive");
  expectZipError(() => readZip(buildZip([{ name: "a.md", data: bytes("a") }], { cdOffset: 7 })), "bad_archive");
  expectZipError(() => readZip(new Uint8Array(3)), "bad_archive");
});

test("an encrypted member and an unsupported method are named, not guessed", () => {
  const listing = readZip(
    buildZip([
      { name: "secret.md", data: bytes("secret"), flags: 0x0001 },
      { name: "packed.md", data: bytes("packed"), method: 12 as 0 },
    ]),
  );
  expect(reasonOf(listing, "secret.md")).toBe("encrypted");
  expect(reasonOf(listing, "packed.md")).toBe("unsupported_compression");
});

test("absolute, escaping and malformed names are refused", () => {
  const listing = readZip(
    buildZip([
      { name: "/etc/passwd", data: bytes("x") },
      { name: "C:/Windows/x.md", data: bytes("x") },
      { name: "../escape.md", data: bytes("x") },
      { name: "a/../../b.md", data: bytes("x") },
      { name: "a//b.md", data: bytes("x") },
      { name: "a\\b.md", data: bytes("x") },
      { name: "a\0b.md", data: bytes("x") },
      { name: new Uint8Array([0x62, 0xff, 0x2e, 0x6d, 0x64]), data: bytes("x") },
    ]),
  );
  expect(reasonOf(listing, "/etc/passwd")).toBe("absolute_path");
  expect(reasonOf(listing, "C:/Windows/x.md")).toBe("absolute_path");
  expect(reasonOf(listing, "../escape.md")).toBe("path_escape");
  expect(reasonOf(listing, "a/../../b.md")).toBe("path_escape");
  expect(reasonOf(listing, "a//b.md")).toBe("invalid_name");
  expect(reasonOf(listing, "a\\b.md")).toBe("invalid_name");
  expect(reasonOf(listing, "a\0b.md")).toBe("invalid_name");
  expect(listing.entries.filter((entry) => entry.reason === "name_not_utf8").length).toBe(1);
  expect(listing.entries.some((entry) => entry.path === "b\u{fffd}.md")).toBe(true);
});

test("a non-UTF-8 name cannot claim a valid path", () => {
  for (const validFirst of [false, true]) {
    const invalid = { name: new Uint8Array([0xff, 0x2e, 0x6d, 0x64]), data: bytes("invalid") };
    const valid = { name: "\u{fffd}.md", data: bytes("valid") };
    const listing = readZip(buildZip(validFirst ? [valid, invalid] : [invalid, valid]));
    const collisions = listing.entries.filter((entry) => entry.path === "\u{fffd}.md");
    expect(collisions.length).toBe(2);
    expect(collisions.filter((entry) => entry.kind === "file").length).toBe(1);
    expect(collisions.filter((entry) => entry.kind === "excluded").length).toBe(1);
    const kept = collisions.find((entry) => entry.kind === "file");
    expect(sameBytes(kept?.bytes ?? null, bytes("valid"))).toBe(true);
    // A lossy name is named not UTF-8 either way; it never claims the valid path.
    expect(collisions.filter((entry) => entry.reason === "duplicate").length).toBe(0);
    expect(collisions.filter((entry) => entry.reason === "name_not_utf8").length).toBe(1);
  }
});

test("two distinct non-UTF-8 names are both named not UTF-8, not duplicates", () => {
  const listing = readZip(
    buildZip([
      { name: new Uint8Array([0xff, 0x2e, 0x6d, 0x64]), data: bytes("one") },
      { name: new Uint8Array([0xfe, 0x2e, 0x6d, 0x64]), data: bytes("two") },
    ]),
  );
  expect(listing.entries.map((entry) => entry.reason)).toEqual(["name_not_utf8", "name_not_utf8"]);
});

test("a caller's path policy narrows admission after duplicate identity", () => {
  const selected: string[] = [];
  const listing = readZip(
    buildZip([
      { name: "kept.md", data: bytes("kept") },
      { name: "skip.md", data: bytes("first"), crc: 0 },
      { name: "skip.md", data: bytes("second"), crc: 0 },
    ]),
    {
      select: (path) => {
        selected.push(path);
        return path === "kept.md";
      },
    },
  );
  expect(selected).toEqual(["kept.md", "skip.md"]);
  expect(entryOf(listing, "kept.md").kind).toBe("file");
  expect(sameBytes(entryOf(listing, "kept.md").bytes, bytes("kept"))).toBe(true);
  expect(listing.entries.filter((entry) => entry.path === "skip.md").map((entry) => entry.reason)).toEqual([
    "not_selected",
    "duplicate",
  ]);
});

test("an excluded variant does not reserve the folded identity an admitted member needs", () => {
  const listing = readZip(buildZip([
    { name: "Case.md", data: bytes("upper"), mode: 0o120777 },
    { name: "case.md", data: bytes("lower") },
  ]));
  expect(reasonOf(listing, "Case.md")).toBe("link");
  expect(entryOf(listing, "case.md").kind).toBe("file");
  expect(sameBytes(entryOf(listing, "case.md").bytes, bytes("lower"))).toBe(true);
});

test("a refused variant does not reserve the folded identity a later accepted variant needs", () => {
  for (const refusedFirst of [true, false]) {
    const refused = { name: "Case.md", data: bytes("upper") };
    const accepted = { name: "case.md", data: bytes("lower") };
    const listing = readZip(
      buildZip(refusedFirst ? [refused, accepted] : [accepted, refused]),
      { select: (path) => path === "case.md" },
    );
    expect(entryOf(listing, "case.md").kind).toBe("file");
    expect(sameBytes(entryOf(listing, "case.md").bytes, bytes("lower"))).toBe(true);
    // Refused first: the variant is merely not selected and the accepted one keeps its body.
    // Accepted first: the reservation stands and the later variant is ambiguous.
    expect(reasonOf(listing, "Case.md")).toBe(refusedFirst ? "not_selected" : "ambiguous");
  }
});

test("duplicate and ambiguous paths keep the first and name the second", () => {
  const listing = readZip(
    buildZip([
      { name: "same.md", data: bytes("first") },
      { name: "same.md", data: bytes("second") },
      { name: "Case.md", data: bytes("upper") },
      { name: "case.md", data: bytes("lower") },
      { name: "e\u0301.md", data: bytes("nfd") },
      { name: "\u00e9.md", data: bytes("nfc") },
    ]),
  );
  const same = listing.entries.filter((entry) => entry.path === "same.md");
  expect(same.length).toBe(2);
  expect(same.filter((entry) => entry.kind === "file").length).toBe(1);
  expect(same.filter((entry) => entry.reason === "duplicate").length).toBe(1);
  const kept = same.find((entry) => entry.kind === "file");
  expect(sameBytes(kept?.bytes ?? null, bytes("first"))).toBe(true);
  expect(reasonOf(listing, "case.md")).toBe("ambiguous");
  expect(reasonOf(listing, "\u00e9.md")).toBe("ambiguous");
});

test("a symlink is refused and a directory is not material", () => {
  const listing = readZip(
    buildZip([
      { name: "link.md", data: bytes("/target"), mode: 0o120777 },
      { name: "docs/", data: new Uint8Array(0), mode: 0o040755 },
      { name: "docs/inside.md", data: bytes("inside") },
    ]),
  );
  expect(reasonOf(listing, "link.md")).toBe("link");
  expect(paths(listing)).toEqual(["docs/inside.md", "link.md"]);
  expect(entryOf(listing, "docs/inside.md").kind).toBe("file");
});

test("a ZIP64 member and a ZIP64 directory are read, not refused", () => {
  const member = readZip(buildZip([{ name: "big.md", data: bytes("zip64 member"), zip64: true }]));
  expect(entryOf(member, "big.md").kind).toBe("file");
  expect(sameBytes(entryOf(member, "big.md").bytes, bytes("zip64 member"))).toBe(true);

  const record = readZip(
    buildZip(
      [
        { name: "a.md", data: bytes("a") },
        { name: "b.md", data: bytes("b"), method: 8 },
      ],
      { zip64Record: true },
    ),
  );
  expect(paths(record)).toEqual(["a.md", "b.md"]);
  expect(entryOf(record, "b.md").kind).toBe("file");
});

test("a split archive is refused as such", () => {
  const tests = buildZip([{ name: "a.md", data: bytes("a") }], { disk: 1 });
  expectZipError(() => readZip(tests), "multi_disk");
  const zip64 = buildZip([{ name: "a.md", data: bytes("a") }], { zip64Record: true, zip64Disks: 2 });
  expectZipError(() => readZip(zip64), "multi_disk");
});

test("the archive bound and the option bounds are enforced up front", () => {
  const archive = buildZip([{ name: "a.md", data: bytes("a") }]);
  expectZipError(() => readZip(archive, { maxArchiveBytes: archive.length - 1 }), "archive_too_large");
  for (const bad of [0, -1, 1.5, Number.NaN, ZIP_LIMITS.entries + 20_000]) {
    expectZipError(() => readZip(archive, { maxEntries: bad }), "invalid_input");
  }
});

test("a refused ZIP variant reserves no folded identity", () => {
  for (const names of [["Case.md", "case.md"], ["case.md", "Case.md"]]) {
    const listing = readZip(
      buildZip(names.map((name) => ({ name, data: bytes("ok") }))),
      { select: (path) => path === "case.md" },
    );
    expect(reasonOf(listing, "case.md")).toBe(null);
    expect(entryOf(listing, "case.md").kind).toBe("file");
    expect(reasonOf(listing, "Case.md")).toBe(names[0] === "Case.md" ? "not_selected" : "ambiguous");
  }
});

test("a cancelled picker is no error, and a too-large pick is refused", async () => {
  expect(await pickedArchive([])).toBe(null);
  const source = buildZip([{ name: "a.md", data: bytes("a") }]);
  const picked = await pickedArchive([
    { file: new File([source], "notes.zip", { type: "application/zip" }), name: "notes.zip", size: source.length, status: "read" },
  ]);
  expect(picked?.name).toBe("notes.zip");
  expect(sameBytes(picked?.bytes ?? null, source)).toBe(true);

  let thrown: unknown = null;
  try {
    await pickedArchive([{ file: null, name: "huge.zip", size: 1_000_000, status: "tooLarge" }]);
  } catch (error) {
    thrown = error;
  }
  expect(thrown instanceof ZipError).toBe(true);
  expect((thrown as ZipError).code).toBe("archive_too_large");
});

test("a member the caller's own policy refuses is listed, never inflated", () => {
  const archive = buildZip([
    // Its CRC is wrong, so an inflate would answer `corrupt` instead.
    { name: "报告.pdf", data: bytes("%PDF-1.7"), crc: 0x12345678 },
    { name: "记录.md", data: bytes("ok") },
  ]);
  const listing = readZip(archive, { select: (path) => path.endsWith(".md"), maxTotalBytes: 2 });
  expect(reasonOf(listing, "报告.pdf")).toBe("not_selected");
  expect(entryOf(listing, "报告.pdf").bytes).toBe(null);
  expect(entryOf(listing, "记录.md").kind).toBe("file");
  expect(entryOf(listing, "记录.md").reason).toBe(null);
});

test("a deflated member with the UTF-8 name flag reads through the preview path", async () => {
  // The acceptance fixture is deflated and carries bit 11 on both header copies;
  // this is the same shape, small enough to build here.
  const archive = buildZip([
    { name: "10-21 观测记录.md", data: bytes(TEXT), method: 8, flags: 0x0800 },
    { name: "10-25 巡检报告.pdf", data: bytes("%PDF-1.7"), method: 8, flags: 0x0800 },
  ]);
  const preview = await previewZip({ name: "folder.zip", bytes: archive }, async ({ documents }) =>
    documents.map((document) => ({
      digest: document.bytes,
      present: false,
      analyzed: false,
    })),
  );
  expect(preview.documents.map((document) => [document.path, document.text])).toEqual([
    ["10-21 观测记录.md", TEXT],
  ]);
  expect(preview.excluded.map((item) => [item.path, item.reason])).toEqual([
    ["10-25 巡检报告.pdf", "not_text"],
  ]);
});

test("a refused bound is answered before the picker opens", async () => {
  try {
    await pickZipArchive({ maxArchiveBytes: 0 });
  } catch (error) {
    expect(error instanceof ZipError).toBe(true);
    expect((error as ZipError).code).toBe("invalid_input");
    return;
  }
  throw new Error("a zero archive bound was not refused");
});
