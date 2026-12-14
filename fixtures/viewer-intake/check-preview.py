#!/usr/bin/env python3
"""Run the native folder budget and both preview paths with synthetic input only."""

import json
import os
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
        dependency["path"] = str((APP / dependency["path"]).resolve())
    config["capabilities"]["process"]["env"].append(INPUT)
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
    subprocess.run(
        [
            "cargo", "test", "--manifest-path", str(REPO / "Cargo.toml"), "--locked", "--offline",
            "-p", "mind-viewer-folder-source", "--lib",
            "--", "--test-threads=1",
            "the_batch_bound", "the_per_file_bound", "a_file_nobody_reads",
        ],
        cwd=root, env=env, check=True,
    )
    env[INPUT] = json.dumps(
        {"root": str(root / "authority"), "batches": batches}, separators=(",", ":")
    )
    result = subprocess.run(
        ["nsh", "test", TEST, "--verbose"], cwd=app, env=env, text=True,
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
    )
    print(result.stdout, end="")
    result.check_returncode()
    for item in batches:
        label = f"folder and deflated ZIP preview without importing: {item['name']}"
        if f"✓ {TEST} › {label}" not in result.stdout:
            raise SystemExit(f"no passing staged case: {label}")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="mind-viewer-intake-") as directory:
        check(Path(directory).resolve())
