// Exercise the fixture scripts themselves against temporary inputs: the archive
// is byte-identical with or without stray dotfiles, and the preview check sends
// libtest its filters as positional arguments after the harness separator.
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';

const PYTHON = String.raw`
import contextlib
import io
import os
import runpy
import tempfile
import unittest
import zipfile
from pathlib import Path
from unittest import mock

FIXTURE = Path(os.environ["VIEWER_INTAKE_FIXTURE"])

class FixtureTests(unittest.TestCase):
    def test_dotfiles_do_not_change_the_archive(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            builder = runpy.run_path(str(FIXTURE / "build.py"))
            folder = root / "folder"
            builder["main"].__globals__.update(FOLDER=str(folder), ARCHIVE=str(root / "plain.zip"))
            folder.mkdir()
            (folder / "keep.md").write_bytes("观测\r\n".encode())
            (folder / "note.txt").write_bytes(b"note")
            with contextlib.redirect_stdout(io.StringIO()):
                builder["main"]()
            plain = (root / "plain.zip").read_bytes()
            (folder / ".DS_Store").write_bytes(b"stray")
            (folder / "._keep.md").write_bytes(b"appledouble")
            (folder / ".hidden").mkdir()
            (folder / ".hidden" / "secret.md").write_bytes(b"hidden")
            builder["main"].__globals__["ARCHIVE"] = str(root / "dotted.zip")
            with contextlib.redirect_stdout(io.StringIO()):
                builder["main"]()
            self.assertEqual((root / "dotted.zip").read_bytes(), plain)
            with zipfile.ZipFile(root / "dotted.zip") as archive:
                self.assertEqual(archive.namelist(), ["keep.md", "note.txt"])
                self.assertEqual(archive.read("keep.md"), "观测\r\n".encode())

    def test_preview_passes_positional_libtest_filters(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            calls = []

            def run(command, **kwargs):
                calls.append(command)
                if command[0] == "nsh":
                    stdout = "".join(
                        f"✓ src/intake/preview.test.ts › folder and deflated ZIP preview without importing: {batch}\n"
                        for batch in ("folder", "october", "november", "mixed")
                    ) + "4 tests: 4 passed, 0 failed\n"
                    return mock.Mock(stdout=stdout)
                if command[0] == "cargo":
                    return mock.Mock(stdout="test result: ok. 3 passed; 0 failed; 0 ignored; 0 measured; 7 filtered out\n")
                return mock.Mock()

            checker = runpy.run_path(str(FIXTURE / "check-preview.py"))
            with mock.patch("subprocess.run", side_effect=run), contextlib.redirect_stdout(io.StringIO()):
                checker["check"](root.resolve())
            cargo = next(command for command in calls if command[0] == "cargo")
            separator = cargo.index("--")
            harness = cargo[separator + 1:]
            self.assertEqual(harness[0], "--test-threads=1")
            self.assertEqual(harness[1:], ["the_batch_bound", "the_per_file_bound", "a_file_nobody_reads"])

unittest.main()
`;

const here = fs.realpathSync(path.dirname(fileURLToPath(import.meta.url)));

test('the intake fixture scripts exclude dotfiles and pass valid libtest filters', () => {
  const result = spawnSync('python3', ['-c', PYTHON], {
    env: { ...process.env, VIEWER_INTAKE_FIXTURE: here },
    encoding: 'utf8',
  });
  assert.equal(result.status, 0, `${result.stdout}\n${result.stderr}`);
});

// The copied file would spawn another copy forever; the marker lets it prove
// one real run from the copied path and stop there.
test(
  'fixture scripts run from a percent-encoded checkout path',
  { skip: process.env.VIEWER_FIXTURE_COPY === here },
  () => {
    const root = fs.mkdtempSync(path.join(os.tmpdir(), 'viewer fixture % # 观测 '));
    try {
      const repo = path.resolve(here, '..', '..');
      const copied = path.join(root, 'fixtures', 'viewer-intake');
      fs.cpSync(here, copied, { recursive: true });
      fs.symlinkSync(
        path.join(repo, 'fixtures', 'viewer-baseline'),
        path.join(root, 'fixtures', 'viewer-baseline'),
      );
      fs.symlinkSync(path.join(repo, 'apps'), path.join(root, 'apps'));
      fs.symlinkSync(path.join(repo, 'Cargo.toml'), path.join(root, 'Cargo.toml'));
      const env = { ...process.env, VIEWER_FIXTURE_COPY: fs.realpathSync(copied) };
      delete env.NODE_TEST_CONTEXT;
      const result = spawnSync(process.execPath, ['--test', path.join(copied, 'fixture.test.mjs')], {
        encoding: 'utf8',
        env,
      });
      assert.equal(result.status, 0, `${result.stdout}\n${result.stderr}`);
    } finally {
      fs.rmSync(root, { recursive: true, force: true });
    }
  },
);
