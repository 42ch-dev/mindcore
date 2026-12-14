// The one normalization both containers share: exact UTF-8 text with its byte
// order mark and line endings untouched, the code-point path order, and the
// name and path rules a preview applies before it reads anything.
import { expect, test } from "nsh/test";

import {
  MAX_PATH_BYTES,
  REASONS,
  comparePaths,
  decodeSource,
  nameExclusion,
  pathExclusion,
  pathRefusal,
} from "./normalize";

function bytes(text: string): Uint8Array {
  return new TextEncoder().encode(text);
}

test("the decoded text re-encodes to the admitted bytes, byte order mark and all", () => {
  const source = new Uint8Array([0xef, 0xbb, 0xbf, ...bytes("标题\r\n第二行 😀\r\n")]);
  const text = decodeSource(source);
  expect(text?.charCodeAt(0)).toBe(0xfeff);
  expect(text?.includes("\r\n")).toBe(true);
  expect(Array.from(bytes(text ?? ""))).toEqual(Array.from(source));
  expect(decodeSource(new Uint8Array([0xef, 0xbb, 0x41]))).toBe(null);
  expect(decodeSource(new Uint8Array([0xc0, 0xaf]))).toBe(null);
  expect(decodeSource(new Uint8Array(0))).toBe("");
});

test("the path order is the code points', which is the bytes' and not JavaScript's", () => {
  const astral = "😀.md";
  const bmp = "\u{fffd}.md";
  // JavaScript's `<` would compare UTF-16 units; the path order compares code points.
  expect(comparePaths(astral, bmp)).toBe(1);
  expect(comparePaths(bmp, astral)).toBe(-1);
  expect(comparePaths("a.md", "a.md")).toBe(0);
  expect(comparePaths("a.md", "a/b.md")).toBe(-1);
  expect(comparePaths("b/a.md", "a.md")).toBe(1);
  // A prefix sorts before the longer path that starts with it.
  expect(comparePaths("10-21 观测.md", "10-21 观测副本.md")).toBe(-1);
  expect(["b.md", "a.md", bmp, astral].sort(comparePaths)).toEqual([
    "a.md",
    "b.md",
    bmp,
    astral,
  ]);
});

test("a name is refused before anything is read, by extension and by kind", () => {
  for (const path of ["报告.pdf", "照片.JPG", "录音.m4a", "归档.zip", "没有后缀"]) {
    expect(nameExclusion(path)).toBe("not_text");
  }
  for (const path of [
    ".DS_Store",
    "资料/Thumbs.db",
    "desktop.ini",
    "._a.md",
    "资料/._note.txt",
    "._10-21 观测记录.md",
    "__MACOSX/._a.md",
  ]) {
    expect(nameExclusion(path)).toBe("system");
  }
  for (const path of ["~$会议.md", "草稿.md~", "写入.tmp", "交换.swp", "旧版.bak"]) {
    expect(nameExclusion(path)).toBe("temp");
  }
  for (const path of ["记录.md", "记录.MARKDOWN", "记录.txt", "资料/说明.TXT", ".notes.md"]) {
    expect(nameExclusion(path)).toBe(null);
  }
});

test("a path the identity query would refuse never reaches it", () => {
  for (const path of ["/etc/passwd", "\\host\\x.md", "C:notes.md"]) {
    expect(pathExclusion(path)).toBe("unsafe_path");
  }
  for (const path of ["../above.md", "a/../b.md", "./a.md", "a/./b.md"]) {
    expect(pathExclusion(path)).toBe("unsafe_path");
  }
  for (const path of ["", "a//b.md", "a\\b.md", "line\nbreak.md", "del\u007f.md", "nel\u0085.md"]) {
    expect(pathExclusion(path)).toBe("invalid_name");
  }
  const longest = `${"长".repeat(341)}a`;
  expect(bytes(longest).length).toBe(MAX_PATH_BYTES);
  expect(pathExclusion(longest)).toBe(null);
  expect(pathExclusion(`${longest}.md`)).toBe("path_too_long");
  for (const path of ["记录.md", "资料/白湖 观测.md", "10-21 观测.md"]) {
    expect(pathExclusion(path)).toBe(null);
    expect(pathRefusal(path)).toBe(null);
  }
  // The drive rule reads the second byte, not the second UTF-16 unit: a multi-byte
  // first character puts a continuation byte there, so its colon stays a plain name.
  for (const path of ["北:说明.md", "é:说明.md", "😀:说明.md", "北:/说明.md"]) {
    expect(pathExclusion(path)).toBe(null);
  }
  expect(pathExclusion("C:notes.md")).toBe("unsafe_path");
  expect(pathExclusion("c:/notes.md")).toBe("unsafe_path");
  expect(pathRefusal("照片.pdf")).toBe("not_text");
  expect(pathRefusal("../照片.pdf")).toBe("unsafe_path");
});

test("every reason carries one everyday sentence", () => {
  for (const sentence of Object.values(REASONS)) {
    expect(sentence.length > 0).toBe(true);
  }
});
