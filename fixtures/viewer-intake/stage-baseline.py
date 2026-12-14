#!/usr/bin/env python3
"""Stage the approved baseline corpus as local picker folders and ZIPs.

Test-only. One fresh temporary root holds a folder and a ZIP per batch for the
real native chooser: October, November, and a mixed overlap. Documents are the
exact bytes of fixtures/viewer-baseline/annotation.json at their annotated
paths. Excluded items are small synthetic placeholders at their annotated
paths, so no third-party asset is copied and nothing expands past a few bytes.

Every ZIP is written by hand in annotation order, with no directory entry and no
extra field: the UTF-8 name flag (0x800) in both headers, deflate for every
member and a fixed DOS timestamp, so two runs write the same bytes.

Nothing is written outside the printed root. The run stages twice, verifies both
results against the annotation and compares them before printing the first root
with its removal command.
"""

from __future__ import annotations

import hashlib
import json
import os
import shlex
import shutil
import struct
import tempfile
import unicodedata
import zipfile
import zlib
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
ANNOTATION = REPO / "fixtures" / "viewer-baseline" / "annotation.json"
BASELINE = ANNOTATION.parent

BATCHES = ("october", "november", "mixed")
# The mixed batch repeats two October sources byte for byte and adds two sources
# October never had, so one preview answers for both dispositions.
MIXED_REPEAT = ("D1", "D3")
MIXED_NEW = ("D8", "D10")

UTF8_FLAG = 0x0800
DOS_TIME = 0
DOS_DATE = 0x0021  # 1980-01-01 00:00:00
DEFLATE = 8


def digest(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def deflate(data: bytes) -> bytes:
    compressor = zlib.compressobj(9, zlib.DEFLATED, -15)
    return compressor.compress(data) + compressor.flush()


def build_zip(entries: list[dict]) -> bytes:
    """One ZIP in entry order: local headers, then the central directory."""
    local = bytearray()
    central = bytearray()
    for entry in entries:
        name = entry["path"].encode("utf-8")
        data = entry["data"]
        body = deflate(data)
        crc = zlib.crc32(data) & 0xFFFFFFFF
        offset = len(local)
        local += struct.pack(
            "<IHHHHHIIIHH",
            0x04034B50, 20, UTF8_FLAG, DEFLATE, DOS_TIME, DOS_DATE,
            crc, len(body), len(data), len(name), 0,
        )
        local += name
        local += body
        central += struct.pack(
            "<IHHHHHHIIIHHHHHII",
            0x02014B50, 0x0314, 20, UTF8_FLAG, DEFLATE, DOS_TIME, DOS_DATE,
            crc, len(body), len(data), len(name), 0, 0, 0, 0,
            0o100644 << 16, offset,
        )
        central += name
    eocd = struct.pack(
        "<IHHHHIIH",
        0x06054B50, 0, 0, len(entries), len(entries), len(central), len(local), 0,
    )
    return bytes(local) + bytes(central) + eocd


def verify_zip(path: Path, entries: list[dict]) -> None:
    """Reads the archive back: both headers, deflate and the annotated bytes."""
    raw = path.read_bytes()
    end = len(raw) - 22
    signature, _, _, _, count, size, offset, comment = struct.unpack(
        "<IHHHHIIH", raw[end:]
    )
    assert signature == 0x06054B50 and comment == 0, f"{path}: no end record"
    assert offset + size == end, f"{path}: the central directory is not flush"
    assert count == len(entries), f"{path}: {count} entries for {len(entries)}"
    with zipfile.ZipFile(path) as archive:
        infos = archive.infolist()
        assert [info.filename for info in infos] == [
            entry["path"] for entry in entries
        ], f"{path}: entry order differs from the annotation"
        for info, entry in zip(infos, entries):
            assert info.compress_type == DEFLATE, f"{path}: {info.filename} is stored"
            assert info.flag_bits & UTF8_FLAG, f"{path}: no UTF-8 flag for {info.filename}"
            assert info.create_system == 3, f"{path}: {info.filename} is not a unix entry"
            assert info.date_time == (1980, 1, 1, 0, 0, 0), f"{path}: {info.filename} is not pinned"
            assert archive.read(info) == entry["data"], f"{path}: {info.filename} differs"
            header = raw[info.header_offset : info.header_offset + 30]
            (signature, _, flags, method, _, _, crc, compressed, size, name, extra) = (
                struct.unpack("<IHHHHHIIIHH", header)
            )
            assert signature == 0x04034B50, f"{path}: no local header for {info.filename}"
            assert flags & UTF8_FLAG, f"{path}: no local UTF-8 flag for {info.filename}"
            assert method == DEFLATE, f"{path}: {info.filename} is not deflated"
            assert extra == 0, f"{path}: {info.filename} carries an extra field"
            assert raw[info.header_offset + 30 : info.header_offset + 30 + name] == (
                entry["path"].encode("utf-8")
            ), f"{path}: {info.filename} names differ"
            assert crc == zlib.crc32(entry["data"]) & 0xFFFFFFFF
            assert size == len(entry["data"])
            assert compressed == info.compress_size


def verify_folder(root: Path, entries: list[dict]) -> None:
    """Every staged file, and nothing else, is the annotated path and bytes."""
    expected = {entry["path"]: entry["data"] for entry in entries}
    for path in root.rglob("*"):
        assert not path.is_symlink(), f"{path}: a link was staged"
        if path.is_dir():
            continue
        relative = path.relative_to(root).as_posix()
        assert relative in expected, f"{path}: staged outside the annotation"
        assert path.read_bytes() == expected.pop(relative), (
            f"{path}: bytes differ from the annotation"
        )
    assert not expected, f"{root}: missing {sorted(expected)}"


def staged_path(root: Path, relative: str) -> Path:
    """One path below the root, refusing anything that could leave it."""
    assert relative and not relative.startswith("/"), relative
    assert "\\" not in relative and "\x00" not in relative, relative
    parts = relative.split("/")
    assert all(part not in ("", ".", "..") for part in parts), relative
    path = root.joinpath(*parts)
    assert path.resolve().is_relative_to(root), f"{relative} would leave the root"
    return path


def corpus() -> dict[str, list[dict]]:
    """The three batches as entries, documents first, in annotation order."""
    annotation = json.loads(ANNOTATION.read_text(encoding="utf-8"))
    documents = annotation["documents"]
    by_id = {document["id"]: document for document in documents}
    october = {document["id"] for document in documents if document["batch"] == "october"}
    assert set(MIXED_REPEAT) <= october, "a mixed repeat is no October document"
    assert not set(MIXED_NEW) & october, "a mixed new document repeats October"

    staged_documents = {}
    for document in documents:
        data = (BASELINE / document["file"]).read_bytes()
        assert len(data) == document["bytes"], f"{document['id']}: length differs"
        assert digest(data) == document["sha256"], f"{document['id']}: digest differs"
        staged_documents[document["id"]] = data

    batches: dict[str, list[dict]] = {}
    for batch in BATCHES:
        if batch == "mixed":
            members = [by_id[item] for item in MIXED_REPEAT + MIXED_NEW]
        else:
            members = [document for document in documents if document["batch"] == batch]
        entries = [
            {
                "kind": "document",
                "id": document["id"],
                "path": document["path"],
                "data": staged_documents[document["id"]],
            }
            for document in members
        ]
        excluded = (
            []
            if batch == "mixed"
            else [entry for entry in annotation["excluded"] if entry["batch"] == batch]
        )
        for entry in excluded:
            data = (
                b""
                if entry["reason"] == "empty_file"
                else f"synthetic excluded entry: {entry['path']} ({entry['type']})\n".encode(
                    "utf-8"
                )
            )
            entries.append(
                {
                    "kind": "excluded",
                    "path": entry["path"],
                    "data": data,
                    "annotation_reason": entry["reason"],
                }
            )
        batches[batch] = entries
    return batches


def stage(root: Path, batches: dict[str, list[dict]]) -> dict:
    """Writes and verifies one root, answering its root-free manifest."""
    manifest = {
        "annotation": {
            "path": ANNOTATION.relative_to(REPO).as_posix(),
            "sha256": digest(ANNOTATION.read_bytes()),
        },
        "batches": {},
    }
    for batch, entries in batches.items():
        folded = set()
        for entry in entries:
            key = unicodedata.normalize("NFC", entry["path"]).casefold()
            assert key not in folded, f"{batch}: {entry['path']} collides with an earlier path"
            folded.add(key)
            target = staged_path(root, f"{batch}/{entry['path']}")
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_bytes(entry["data"])
        verify_folder(root / batch, entries)

        archive = root / f"{batch}.zip"
        archive.write_bytes(build_zip(entries))
        verify_zip(archive, entries)

        manifest["batches"][batch] = {
            "folder": batch,
            "zip": archive.name,
            "zip_sha256": digest(archive.read_bytes()),
            "documents": [
                {
                    "id": entry["id"],
                    "path": entry["path"],
                    "bytes": len(entry["data"]),
                    "sha256": digest(entry["data"]),
                }
                for entry in entries
                if entry["kind"] == "document"
            ],
            "excluded": [
                {
                    "path": entry["path"],
                    "annotation_reason": entry["annotation_reason"],
                    "staged_bytes": len(entry["data"]),
                }
                for entry in entries
                if entry["kind"] == "excluded"
            ],
        }
        if batch == "mixed":
            manifest["batches"][batch]["repeat"] = list(MIXED_REPEAT)
            manifest["batches"][batch]["new"] = list(MIXED_NEW)

    (root / "manifest.json").write_text(
        json.dumps(manifest, ensure_ascii=False, indent=2, sort_keys=True) + "\n",
        encoding="utf-8",
    )
    return manifest


def fresh_root() -> Path:
    root = Path(os.path.realpath(tempfile.mkdtemp(prefix="mind-viewer-baseline-")))
    assert not root.is_relative_to(REPO), f"{root}: staged inside the repository"
    return root


def describe(manifest: dict) -> list[str]:
    lines = []
    for batch in BATCHES:
        entry = manifest["batches"][batch]
        documents = len(entry["documents"])
        excluded = len(entry["excluded"])
        reasons = sorted({item["annotation_reason"] for item in entry["excluded"]})
        detail = f"{documents} documents"
        if reasons:
            detail += f", {excluded} excluded ({', '.join(reasons)})"
        else:
            detail += f", {excluded} excluded"
        if batch == "mixed":
            detail += (
                f" (repeat {', '.join(MIXED_REPEAT)}; new {', '.join(MIXED_NEW)})"
            )
        lines.append(f"  {batch:<8} folder {detail}")
    return lines


def main() -> None:
    batches = corpus()
    counts = {batch: len(entries) for batch, entries in batches.items()}
    assert counts["october"] == 7 + 5, f"October: {counts['october']} entries"
    assert counts["november"] == 4 + 2, f"November: {counts['november']} entries"
    assert counts["mixed"] == 4, f"Mixed: {counts['mixed']} entries"

    first = fresh_root()
    manifest = stage(first, batches)

    second = fresh_root()
    try:
        repeat = stage(second, batches)
        assert repeat == manifest, "a second staging wrote another manifest"
    finally:
        shutil.rmtree(second)

    print(f"staged under {first}")
    for line in describe(manifest):
        print(line)
    for batch in BATCHES:
        print(f"  {batch:<8} folder {first / batch}")
        print(f"  {batch:<8} zip    {first / (batch + '.zip')}")
    print(f"  manifest {first / 'manifest.json'}")
    print(
        "verified every document length and sha256 against the annotation; the UTF-8 "
        "name flag in both headers, deflate and the exact bytes for every ZIP member; "
        "a second fresh staging that wrote the same manifest and ZIP digests"
    )
    print(f"cleanup  rm -rf {shlex.quote(str(first))}")


if __name__ == "__main__":
    main()
