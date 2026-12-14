// The consumer oracle `fixtures/native-shell-consumer/viewer-baseline.json` is committed, so
// nothing runs the generator on a normal check. This proves it still equals a fresh derivation
// from `fixtures/viewer-baseline`: a canonical baseline edit that is not regenerated fails here
// instead of leaving the consumer asserting stale bytes.
import assert from 'node:assert/strict';
import { cpSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import test from 'node:test';

import {
  defaultViewerBaselineSource,
  deriveViewerBaseline,
  serializeViewerBaseline,
} from '../../fixtures/native-shell-consumer/generate-viewer-baseline.mjs';

const HERE = dirname(fileURLToPath(import.meta.url));
const ROOT = join(HERE, '..', '..');
const SOURCE = defaultViewerBaselineSource();
const ARTIFACT = join(ROOT, 'fixtures', 'native-shell-consumer', 'viewer-baseline.json');

test('the committed consumer oracle equals a fresh derivation', () => {
  const derived = serializeViewerBaseline(deriveViewerBaseline(SOURCE));
  assert.equal(readFileSync(ARTIFACT, 'utf8'), derived);
});

test('an equal-length edit to a pinned document is refused', () => {
  const sandbox = mkdtempSync(join(tmpdir(), 'viewer-oracle-'));
  try {
    cpSync(SOURCE, sandbox, { recursive: true });
    const annotation = JSON.parse(readFileSync(join(sandbox, 'annotation.json'), 'utf8'));
    const document = annotation.documents[0];
    const path = join(sandbox, document.file);
    const bytes = readFileSync(path);
    // Same length, different content: only the annotation's digest can catch this.
    bytes[bytes.length - 2] ^= 0x01;
    writeFileSync(path, bytes);
    assert.throws(
      () => deriveViewerBaseline(sandbox),
      new RegExp(`${document.file.replaceAll('.', '\\.')} has SHA-256`),
    );
  } finally {
    rmSync(sandbox, { recursive: true, force: true });
  }
});

test('an unknown case kind or outcome is refused', () => {
  for (const [field, value, message] of [
    ['kind', 'guess', /holds the unknown kind guess/],
    ['expect', 'maybe', /holds the unknown outcome maybe/],
  ]) {
    const sandbox = mkdtempSync(join(tmpdir(), 'viewer-oracle-'));
    try {
      cpSync(SOURCE, sandbox, { recursive: true });
      const annotation = JSON.parse(readFileSync(join(sandbox, 'annotation.json'), 'utf8'));
      annotation.cases[0][field] = value;
      writeFileSync(join(sandbox, 'annotation.json'), JSON.stringify(annotation));
      assert.throws(() => deriveViewerBaseline(sandbox), message);
    } finally {
      rmSync(sandbox, { recursive: true, force: true });
    }
  }
});
