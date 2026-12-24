#!/usr/bin/env python3
"""Run the native folder budget and both preview paths with synthetic input only."""

import json
import os
import re
import runpy
import shutil
import subprocess
import tempfile
import zipfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[1]
APP = REPO / "apps/mind-viewer"
TEST = "src/intake/preview.test.ts"
INPUT = "MIND_VIEWER_INTAKE"
COMPACT_EXCLUSIONS = {
    "10-25 巡检报告.pdf": "not_text",
    "10-26 站区照片.jpg": "not_text",
    "10-27 口述录音.m4a": "not_text",
    "10-28 未记录.md": "empty",
    "Thumbs.db": "system",
}
ANNOTATION_REASONS = {
    "unsupported_pdf": "not_text",
    "unsupported_image": "not_text",
    "unsupported_audio": "not_text",
    "empty_file": "empty",
    "hidden_or_system": "system",
    "temp_file": "temp",
}


def batch(folder, exclusions):
    archive = folder.with_suffix(".zip")
    entries = []
    with zipfile.ZipFile(archive) as source:
        for path in sorted(folder.rglob("*")):
            if path.is_symlink():
                raise ValueError(f"unexpected fixture link: {path}")
            if path.is_dir():
                continue
            name = path.relative_to(folder).as_posix()
            entry = {"path": name, "size": path.stat().st_size}
            reason = exclusions.get(name)
            if reason:
                entry["reason"] = reason
            if not reason or reason == "empty":
                # read_text would silently turn CRLF into LF.
                entry["text"] = path.read_bytes().decode("utf-8")
            if not reason and source.getinfo(name).compress_type != zipfile.ZIP_DEFLATED:
                raise ValueError(f"{archive}: {name} must be deflated")
            entries.append(entry)
    return {"name": folder.name, "entries": entries, "zip": list(archive.read_bytes())}


def passed_tests(output, tests):
    plain = re.sub(r"\x1b\[[0-9;]*m", "", output)
    totals = re.findall(r"(?m)^.*?\b\d+ tests: (\d+) passed, \d+ failed", plain)
    count = sum(map(int, totals))
    if count < tests:
        raise SystemExit(f"expected at least {tests} passing preview tests, got {count}")


def cargo_passed(output, tests):
    plain = re.sub(r"\x1b\[[0-9;]*m", "", output)
    totals = re.findall(r"(?m)^test result: .*?\b(\d+) passed; \d+ failed", plain)
    count = sum(map(int, totals))
    if count < tests:
        raise SystemExit(f"expected at least {tests} passing cargo tests, got {count}")


def check(root):
    baseline = runpy.run_path(str(HERE / "stage-baseline.py"))
    manifest = baseline["stage"](root, baseline["corpus"]())
    batches = [batch(HERE / "folder", COMPACT_EXCLUSIONS)]
    for name, staged in manifest["batches"].items():
        excluded = {e["path"]: ANNOTATION_REASONS[e["annotation_reason"]] for e in staged["excluded"]}
        batches.append(batch(root / name, excluded))

    # Only this ephemeral app can see the input; grant no filesystem reads.
    app = root / "apps/mind-viewer"
    shutil.copytree(APP / "src", app / "src", ignore=shutil.ignore_patterns(".nsh"))
    config = json.loads((APP / "nsh.json").read_text())
    config["entry"] = TEST
    for dependency in config["dependencies"].values():
        if "path" in dependency:
            dependency["path"] = str((APP / dependency["path"]).resolve())
    process = config["capabilities"].setdefault("process", {"env": []})
    process["env"].append(INPUT)
    (app / "nsh.json").write_text(json.dumps(config))
    # The generated workspace optimizes dependencies for interactive development.
    # A cold headless check only needs a single unoptimized build.
    (root / ".cargo").mkdir()
    (root / ".cargo/config.toml").write_text(
        '[profile.dev.package."*"]\n'
        "opt-level = 0\n"
        "debug = false\n"
        "[profile.dev]\n"
        "debug = false\n"
        "incremental = false\n"
    )
    (root / "home").mkdir()
    env = {
        "PATH": os.environ["PATH"],
        "HOME": str(root / "home"),
        "TMPDIR": str(root),
        "LANG": "en_US.UTF-8",
        "CARGO_HOME": os.environ.get("CARGO_HOME", str(Path.home() / ".cargo")),
        "RUSTUP_HOME": os.environ.get("RUSTUP_HOME", str(Path.home() / ".rustup")),
        "CARGO_NET_OFFLINE": "true",
        "CARGO_TARGET_DIR": str(root / "target"),
    }
    result = subprocess.run(
        [
            "cargo", "test", "--manifest-path", str(REPO / "Cargo.toml"), "--locked", "--offline",
            "-p", "mind-viewer-folder-source", "--lib",
            "--", "--test-threads=1",
            "the_batch_bound", "the_per_file_bound", "a_file_nobody_reads",
        ],
        cwd=root, env=env, text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
    )
    print(result.stdout, end="")
    result.check_returncode()
    cargo_passed(result.stdout, 3)
    env[INPUT] = json.dumps(
        {"root": str(root / "authority"), "batches": batches}, separators=(",", ":")
    )
    result = subprocess.run(
        ["nsh", "test", TEST, "--verbose"], cwd=app, env=env, text=True,
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
    )
    print(result.stdout, end="")
    result.check_returncode()
    passed_tests(result.stdout, len(batches))
    for item in batches:
        label = f"folder and deflated ZIP preview without importing: {item['name']}"
        if f"✓ {TEST} › {label}" not in result.stdout:
            raise SystemExit(f"no passing staged case: {label}")


def self_check():
    cargo_passed("test result: ok. 3 passed; 0 failed; 0 ignored; 0 measured; 7 filtered out", 3)
    cargo_passed("\x1b[32mtest result: ok. 1 passed; 0 failed\x1b[0m\ntest result: ok. 2 passed; 0 failed", 3)
    for output in ["test result: ok. 0 passed; 0 failed; 3 filtered out", "test result: ok. 2 passed; 0 failed"]:
        try:
            cargo_passed(output, 3)
        except SystemExit:
            pass
        else:
            raise AssertionError(f"insufficient passing cargo tests must be refused: {output}")
    passed_tests("2 tests: 2 passed, 0 failed", 2)
    passed_tests("1 tests: 1 passed, 0 failed\n1 tests: 1 passed, 0 failed\n", 2)
    passed_tests("\x1b[32m✓\x1b[0m 2 tests: 2 passed, 0 failed (1s)\n", 2)
    passed_tests("✓ 21 tests: 21 passed, 0 failed (1m 9s)\n", 4)
    for output in ["1 tests: 0 passed, 0 failed", "1 tests: 1 passed, 1 failed"]:
        try:
            passed_tests(output, 2)
        except SystemExit:
            pass
        else:
            raise AssertionError(f"insufficient passing tests must be refused: {output}")


if __name__ == "__main__":
    self_check()
    with tempfile.TemporaryDirectory(prefix="mind-viewer-intake-") as directory:
        check(Path(directory).resolve())
