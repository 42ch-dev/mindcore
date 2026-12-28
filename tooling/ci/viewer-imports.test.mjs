// The boundary checker is driven through the real script against throwaway app
// trees, and once against the shipping application: an allowed module set
// passes, a private Mindcore path, a second dependency, a MindCore Cargo edge
// and a renamed lock module each fail, and a specifier inside a comment is not
// an import.
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join, relative } from 'node:path';
import { fileURLToPath } from 'node:url';
import { test } from 'bun:test';

const HERE = dirname(fileURLToPath(import.meta.url));
const SCRIPT = join(HERE, 'viewer-imports.mjs');
const APPLICATION = join(HERE, '..', '..', 'apps', 'mind-viewer');

const ALLOWED_MODULES = [
  'import { mount, signal, View } from "nsh";',
  'import type { ViewRef } from "nsh";',
  'import { registry } from "nsh/base";',
  'import { expect, open, test } from "nsh/test";',
  'import zlib from "zlib";',
  'import process from "process";',
  'import { MindcoreClient } from "mindcore";',
  'import { AgentsHub } from "agents-hub";',
  'import type { FolderListing } from "folder-source";',
  'import { later } from "./src/later";',
];

const EMBEDDER_IMPORT = 'import { attach, embed, probe } from "viewer-embedder";';

const MANIFEST = {
  name: 'Mind Viewer',
  id: 'sh.mindcore.mind-viewer',
  version: '0.0.1',
  build: 1,
  entry: 'App.tsx',
  dependencies: {
    'mindcore-nshm': { path: '../../crates/mindcore-nshm', version: '^0.2.0-alpha.1' },
    'mind-viewer-folder-source': { path: 'ext/folder-source', version: '^0.2.0-alpha.1' },
    'mind-viewer-embedder': { path: 'ext/viewer-embedder', version: '^0.2.0-alpha.1' },
    'agents-hub-nshm': { version: '0.2.1', features: ['all-drivers'] },
  },
  capabilities: { picker: true, clipboard: true },
};

const LOCK = {
  version: 2,
  packages: [
    {
      name: 'agents-hub-nshm',
      version: '0.2.1',
      source: 'crates.io',
      checksum: 'sha256-0000000000000000000000000000000000000000000000000000000000000000',
      dir: 'agents-hub-nshm/0.2.1',
      module: 'agents-hub',
    },
    {
      name: 'mind-viewer-folder-source',
      version: '0.2.0-alpha.1',
      path: 'ext/folder-source',
      module: 'folder-source',
    },
    {
      name: 'mind-viewer-embedder',
      version: '0.2.0-alpha.1',
      path: 'ext/viewer-embedder',
      module: 'viewer-embedder',
    },
    {
      name: 'mindcore-nshm',
      version: '0.2.0-alpha.1',
      path: '../../crates/mindcore-nshm',
      module: 'mindcore',
    },
  ],
};

function write(path, body) {
  mkdirSync(dirname(path), { recursive: true });
  writeFileSync(path, body);
}

function packageHeader(name, publish = '') {
  return `[package]\nname = "${name}"\nversion = "0.2.0-alpha.1"\nedition = "2021"\n${publish}`;
}

const EMBEDDER_CARGO = `${packageHeader('mind-viewer-embedder', 'publish = false\n')}[dependencies]
nsh-core = "0.11.0"
mindcore-spi = { path = "../../../../crates/mindcore-spi" }
mindcore-nshm = { path = "../../../../crates/mindcore-nshm" }
`;

// One throwaway repository with the shipping application's shape: the declared
// modules, their Cargo packages, the lock, an entry naming every allowed module
// and one relative import.
function app() {
  const root = mkdtempSync(join(tmpdir(), 'viewer-imports-'));
  const appDir = join(root, 'apps', 'mind-viewer');
  for (const name of ['mindcore-nshm', 'mindcore-runtime', 'mindcore-spi', 'agents-hub-nshm']) {
    write(join(root, 'crates', name, 'Cargo.toml'), packageHeader(name));
    write(join(root, 'crates', name, 'src', 'lib.rs'), '');
  }
  write(join(appDir, 'ext', 'folder-source', 'src', 'lib.rs'), '');
  write(join(appDir, 'ext', 'viewer-embedder', 'src', 'lib.rs'), '');
  write(join(appDir, 'ext', 'viewer-embedder', 'Cargo.toml'), EMBEDDER_CARGO);
  write(join(appDir, 'nsh.json'), `${JSON.stringify(MANIFEST, null, 2)}\n`);
  write(join(appDir, 'nsh.lock'), `${JSON.stringify(LOCK, null, 2)}\n`);
  write(
    join(appDir, 'ext', 'folder-source', 'Cargo.toml'),
    packageHeader('mind-viewer-folder-source') + '[dependencies]\nnsh-core = "0.9"\nrustix = "1"\n',
  );
  write(join(appDir, 'App.tsx'), `${ALLOWED_MODULES.join('\n')}\n`);
  write(join(appDir, 'src', 'later.ts'), 'export const later = 1;\n');
  write(join(appDir, 'src', 'state', 'embedder.ts'), `${EMBEDDER_IMPORT}\n`);
  return { root, appDir, run: () => run(appDir) };
}

function run(appDir) {
  return spawnSync(process.execPath, [SCRIPT, appDir], { encoding: 'utf8' });
}

function assertRefused(result, ...expected) {
  assert.equal(result.status, 1, `expected a refusal; stdout: ${result.stdout} stderr: ${result.stderr}`);
  for (const text of expected) {
    assert.match(result.stderr, new RegExp(text.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')));
  }
}

test('accepts the shipping application', () => {
  const result = run(APPLICATION);
  assert.equal(result.status, 0, `stdout: ${result.stdout} stderr: ${result.stderr}`);
  assert.match(result.stdout, /boundary ok/);
});

test('accepts every allowed module and a relative import', () => {
  const fixture = app();
  try {
    const result = fixture.run();
    assert.equal(result.status, 0, `stdout: ${result.stdout} stderr: ${result.stderr}`);
    assert.match(result.stdout, /boundary ok/);
  } finally {
    rmSync(fixture.root, { recursive: true, force: true });
  }
});

test('restricts viewer-embedder to src/state/embedder.ts', () => {
  const fixture = app();
  try {
    assert.equal(fixture.run().status, 0);
    write(join(fixture.appDir, 'App.tsx'), `${ALLOWED_MODULES.join('\n')}\n${EMBEDDER_IMPORT}\n`);
    const location = relative(process.cwd(), join(fixture.appDir, 'App.tsx'));
    assertRefused(fixture.run(), `${location}:${ALLOWED_MODULES.length + 1}: "viewer-embedder" is restricted to`);

    const state = join(fixture.appDir, 'src', 'state');
    write(join(state, 'embedder.ts'), 'export const bridge = 1;\n');
    write(join(state, 'workbench.ts'), `${EMBEDDER_IMPORT}\n`);
    const workbench = relative(process.cwd(), join(state, 'workbench.ts'));
    assertRefused(fixture.run(), `${workbench}:1: "viewer-embedder" is restricted to`);
  } finally {
    rmSync(fixture.root, { recursive: true, force: true });
  }
});

test('limits host built-ins to consent and the files that read app data or test env', () => {
  const fixture = app();
  try {
    const src = join(fixture.appDir, 'src');
    write(join(src, 'analysis', 'consent.ts'), 'import { createHash } from "crypto";\n');
    write(join(src, 'state', 'minds.ts'), 'import process from "process";\n');
    write(join(src, 'boundary.test.ts'), 'import process from "process";\n');
    write(join(src, 'intake', 'preview.test.ts'), 'import process from "process";\n');
    const allowed = fixture.run();
    assert.equal(allowed.status, 0, allowed.stderr);

    const denied = {
      'intake/preview.ts': [['fs/promises', 'is not an allowed module']],
      'analysis/destination.ts': [
        ['fs/promises', 'is not an allowed module'],
        ['crypto', 'is restricted to'],
      ],
      'reasoning/hub.ts': [
        ['path', 'is not an allowed module'],
        ['process', 'is restricted to'],
        ['crypto', 'is restricted to'],
      ],
      'ui/reader.tsx': [['process', 'is restricted to']],
      'analysis/consent.ts': [
        ['process', 'is restricted to'],
        ['path', 'is not an allowed module'],
      ],
      'copy/src/analysis/consent.ts': [['crypto', 'is restricted to']],
      'copy/src/App.tsx': [['process', 'is restricted to']],
    };
    const expected = [];
    for (const [file, entries] of Object.entries(denied)) {
      write(join(src, file), `${entries.map(([specifier]) => `import "${specifier}";`).join('\n')}\n`);
      entries.forEach(([specifier, kind], index) => {
        expected.push(
          `::error::${relative(process.cwd(), join(src, file))}:${index + 1}: "${specifier}" ${kind}`,
        );
      });
    }
    assertRefused(fixture.run(), ...expected);
  } finally {
    rmSync(fixture.root, { recursive: true, force: true });
  }
});

test('checks compact imports and literal calls against the same importer policy', () => {
  const fixture = app();
  try {
    const src = join(fixture.appDir, 'src');
    write(join(fixture.appDir, 'App.tsx'), `${ALLOWED_MODULES.join('\n')}\nimport"process";\n`);
    const file = join(src, 'intake', 'preview.ts');
    write(file, 'import"mindcore";\nconst picker = import(`folder-source`);\nconst harness = import("agents-hub");\n');
    const allowed = fixture.run();
    assert.equal(allowed.status, 0, allowed.stderr);

    write(file, [
      'import"fs/promises";',
      "import'crypto';",
      'const paths = import(`path`);',
      'const fs = require(/* comment */ `fs/promises`);',
      'const hidden = import((`mindcore/private`));',
      'const local = import(("node:path"));',
      'export * from"other-package";',
      'const message = `result: ${import("mindcore/internal")}`;',
      'const proc = import("process");',
    ].join('\n'));
    const location = relative(process.cwd(), file);
    assertRefused(fixture.run(),
      `${location}:1: "fs/promises" is not an allowed module`,
      `${location}:2: "crypto" is restricted to`,
      `${location}:3: "path" is not an allowed module`,
      `${location}:4: "fs/promises" is not an allowed module`,
      `${location}:5: "mindcore/private" is not an allowed module`,
      `${location}:6: "node:path" is not an allowed module`,
      `${location}:7: "other-package" is not an allowed module`,
      `${location}:8: "mindcore/internal" is not an allowed module`,
      `${location}:9: "process" is restricted to`);
  } finally {
    rmSync(fixture.root, { recursive: true, force: true });
  }
});

test('quote characters in regexps do not hide later imports or turn division into a regexp', () => {
  const fixture = app();
  try {
    const file = join(fixture.appDir, 'src', 'intake', 'preview.ts');
    const apostrophe = "const apostrophe = /'/g;";
    write(file, [
      apostrophe,
      'const example = /import"crypto"/;',
      'const slash = () => /[/\\]"\']/g;',
      'const ratio = total / count / 2;',
      'const escaped = /a\\/"b/g;',
      'import"mindcore";',
      'const picker = import(`folder-source`);',
    ].join('\n'));
    const allowed = fixture.run();
    assert.equal(allowed.status, 0, allowed.stderr);

    write(file, [
      apostrophe,
      'const paths = import(`path`);',
      'import"fs/promises";',
      'const plain = import("path");',
      'const quote = /* matcher */ /"/; import("crypto");',
      'const slash = () => /[/\\]"\']/g; import(`mindcore/private`);',
      'const ratio = total / (await import("fs/promises")).size / 2;',
      'const value = stats.return / (await import("path")).size / 2;',
    ].join('\n'));
    const location = relative(process.cwd(), file);
    assertRefused(fixture.run(),
      `${location}:2: "path" is not an allowed module`,
      `${location}:3: "fs/promises" is not an allowed module`,
      `${location}:4: "path" is not an allowed module`,
      `${location}:5: "crypto" is restricted to`,
      `${location}:6: "mindcore/private" is not an allowed module`,
      `${location}:7: "fs/promises" is not an allowed module`,
      `${location}:8: "path" is not an allowed module`);
  } finally {
    rmSync(fixture.root, { recursive: true, force: true });
  }
});

test('JSX text quotes and slashes do not hide later imports', () => {
  const fixture = app();
  try {
    const file = join(fixture.appDir, 'src', 'intake', 'jsx-view.tsx');
    write(file, [
      'export function View() {',
      '  return (',
      '    <View>',
      "      <p>Don't</p>",
      '      <p>https://example.com</p>',
      '      <p>import "crypto"</p>',
      '      {import("mindcore")}',
      '    </View>',
      '  );',
      '}',
    ].join('\n'));
    const allowed = fixture.run();
    assert.equal(allowed.status, 0, allowed.stderr);

    write(file, [
      'export function View() {',
      '  return (',
      '    <View>',
      "      <p>Don't</p>",
      '      <p>https://example.com</p>',
      '      {import("fs/promises")}',
      '      {import(`mindcore/private`)}',
      "      <p>Don't // https://example.com</p>{import('crypto')}",
      '    </View>',
      '  );',
      '}',
    ].join('\n'));
    const location = relative(process.cwd(), file);
    assertRefused(fixture.run(),
      `${location}:6: "fs/promises" is not an allowed module`,
      `${location}:7: "mindcore/private" is not an allowed module`,
      `${location}:8: "crypto" is restricted to`);
  } finally {
    rmSync(fixture.root, { recursive: true, force: true });
  }
});

test('TSX type-parameter lists do not mask later imports', () => {
  const fixture = app();
  try {
    const file = join(fixture.appDir, 'src', 'intake', 'generic-view.tsx');
    write(file, [
      'type Identity = <T>(value: T) => T;',
      'import type { View } from "nsh";',
      'const nested = <T extends Record<string, unknown>>(x: T) => x;',
      'const arrowType = <T extends (a: string) => void>(x: T) => x;',
      'const identity = <T extends unknown>(x: T) => x;',
      'const explicit = <T extends unknown>(x: T): T => x;',
      'const explicitObject = <T extends unknown>(x: T): { value: T } => ({ value: x });',
      "export const View = () => <T>Don't https://example.com</T>;",
    ].join('\n'));
    const allowed = fixture.run();
    assert.equal(allowed.status, 0, allowed.stderr);

    write(file, [
      'type Identity = <T>(value: T) => T;',
      'const nested = <T extends Record<string, unknown>>(x: T) => x;',
      'const explicit = <T extends unknown>(x: T): T => x;',
      'import fs from "fs/promises";',
      'const arrowType = <T extends (a: string) => void>(x: T) => x;',
      'const explicitNested = <T extends Record<string, unknown>>(x: T): { value: T } => ({ value: x });',
      'const privateLazy = import("mindcore/private");',
      'const identity = <T extends unknown>(x: T) => x;',
      "export const View = () => <T>Don't https://example.com</T>;",
      'function accepts(callback: <T>(value: T) => T) {}',
      'const explicitTuple = <T,>(x: T): [T, T] => [x, x];',
      'const crypto = require("crypto");',
    ].join('\n'));
    const location = relative(process.cwd(), file);
    assertRefused(fixture.run(),
      `${location}:4: "fs/promises" is not an allowed module`,
      `${location}:7: "mindcore/private" is not an allowed module`,
      `${location}:12: "crypto" is restricted to`);
  } finally {
    rmSync(fixture.root, { recursive: true, force: true });
  }
});

test('explicit-return generic arrows survive closing tags in strings and comments', () => {
  const fixture = app();
  try {
    const file = join(fixture.appDir, 'src', 'intake', 'closing-tag-view.tsx');
    write(file, [
      'const identity = <T extends unknown>(x: T): T => x;',
      'const closing = "</T>";',
      '// </T>',
      'const again = <T extends unknown>(x: T): T => x;',
      'import type { View } from "nsh";',
      "export const View = () => <T>Don't https://example.com</T>;",
    ].join('\n'));
    const allowed = fixture.run();
    assert.equal(allowed.status, 0, allowed.stderr);

    write(file, [
      'const identity = <T extends unknown>(x: T): T => x;',
      'const closing = "</T>";',
      'const note = `</T>`;',
      '// </T>',
      'import fs from "fs/promises";',
      'const again = <T extends unknown>(x: T): T => x;',
      'const crypto = import("crypto");',
      "export const View = () => <T>Don't https://example.com</T>;",
    ].join('\n'));
    const location = relative(process.cwd(), file);
    assertRefused(fixture.run(),
      `${location}:5: "fs/promises" is not an allowed module`,
      `${location}:7: "crypto" is restricted to`);
  } finally {
    rmSync(fixture.root, { recursive: true, force: true });
  }
});

test('nested tag attributes containing the root name do not hide later imports', () => {
  const fixture = app();
  try {
    const file = join(fixture.appDir, 'src', 'intake', 'nested-attrs-view.tsx');
    write(file, [
      'export const View = () => (',
      '  <View icon={<View><T /></View>} label={"</View>"}>',
      "    <p>Don't https://example.com</p>",
      '  </View>',
      ');',
      'import "mindcore";',
    ].join('\n'));
    const allowed = fixture.run();
    assert.equal(allowed.status, 0, allowed.stderr);

    write(file, [
      'export const View = () => (',
      '  <View icon={<View><T /></View>} label={"</View>"}>',
      "    <p>Don't https://example.com</p>",
      '  </View>',
      ');',
      'import "fs/promises";',
    ].join('\n'));
    assertRefused(fixture.run(), `${relative(process.cwd(), file)}:6: "fs/promises" is not an allowed module`);
  } finally {
    rmSync(fixture.root, { recursive: true, force: true });
  }
});

test('fails closed on TSX the parser cannot read and on computed specifiers', () => {
  const fixture = app();
  try {
    const file = join(fixture.appDir, 'src', 'intake', 'broken-view.tsx');
    write(file, 'const ambiguous = <T>(x: T) => x;\n');
    assertRefused(fixture.run(), 'unparsable source');

    write(file, [
      'const base = "private";',
      'export const View = () => <div>{import(`mindcore/${base}`)}</div>;',
    ].join('\n'));
    assertRefused(fixture.run(), 'computed import specifier cannot be verified');
  } finally {
    rmSync(fixture.root, { recursive: true, force: true });
  }
});

test('host files cannot import Node aliases, other packages or private Mind modules', () => {
  const fixture = app();
  try {
    const denied = ['node:crypto', 'node:fs/promises', 'node:path', 'fs', 'fs-extra', 'mindcore/private'];
    write(join(fixture.appDir, 'src', 'reasoning', 'process.ts'),
      denied.map((name) => `import "${name}";`).join('\n'));
    assertRefused(fixture.run(), ...denied.map((name) => `"${name}" is not an allowed module`));
  } finally {
    rmSync(fixture.root, { recursive: true, force: true });
  }
});

test('refuses a private Mindcore path hidden in a source file', () => {
  const fixture = app();
  try {
    write(
      join(fixture.appDir, 'src', 'state', 'store.ts'),
      'import { openStore } from "mindcore/dist/store";\nexport const store = openStore;\n',
    );
    assertRefused(fixture.run(), 'mindcore/dist/store', `${join('src', 'state', 'store.ts')}:1`);
  } finally {
    rmSync(fixture.root, { recursive: true, force: true });
  }
});

test('refuses a relative import that reaches the MindCore crates', () => {
  const fixture = app();
  try {
    write(
      join(fixture.appDir, 'src', 'escape.ts'),
      'import { open } from "../../../crates/mindcore-nshm/src/lib";\nexport const reach = open;\n',
    );
    assertRefused(fixture.run(), '../../../crates/mindcore-nshm/src/lib', 'leaves the application');
  } finally {
    rmSync(fixture.root, { recursive: true, force: true });
  }
});

test('refuses capabilities beyond the exact clipboard and picker allowlist', () => {
  const cases = [
    [{ picker: true, clipboard: true, fs: true }, 'fs'],
    [{ picker: true, clipboard: true, process: true }, 'process'],
    [{ picker: true, clipboard: true, net: true }, 'net'],
    [{ picker: true, clipboard: true, network: true }, 'network'],
    [{ picker: true, clipboard: true, unknown: true }, 'unknown'],
    [{ picker: true, clipboard: true, extra: false }, 'extra'],
    [{ picker: true }, 'only clipboard and picker are allowed'],
    [{ clipboard: true }, 'only clipboard and picker are allowed'],
    [{}, 'only clipboard and picker are allowed'],
    [null, 'capabilities must be an object'],
    [[], 'capabilities must be an object'],
    ['picker', 'capabilities must be an object'],
    [{ picker: false, clipboard: true }, 'capabilities.picker must be true'],
    [{ picker: 'true', clipboard: true }, 'capabilities.picker must be true'],
    [{ picker: true, clipboard: false }, 'capabilities.clipboard must be true'],
    [{ picker: true, clipboard: 'true' }, 'capabilities.clipboard must be true'],
    [{ picker: true, clipboard: 1 }, 'capabilities.clipboard must be true'],
  ];
  for (const [capabilities, expected] of cases) {
    const fixture = app();
    try {
      const manifest = structuredClone(MANIFEST);
      manifest.capabilities = capabilities;
      write(join(fixture.appDir, 'nsh.json'), `${JSON.stringify(manifest, null, 2)}\n`);
      assertRefused(fixture.run(), 'nsh.json', 'capabilities', expected);
    } finally {
      rmSync(fixture.root, { recursive: true, force: true });
    }
  }
  const missing = app();
  try {
    const manifest = structuredClone(MANIFEST);
    delete manifest.capabilities;
    write(join(missing.appDir, 'nsh.json'), `${JSON.stringify(manifest, null, 2)}\n`);
    assertRefused(missing.run(), 'nsh.json', 'capabilities must be an object');
  } finally {
    rmSync(missing.root, { recursive: true, force: true });
  }
});

test('refuses malformed registry lock entries for the harness boundary', () => {
  const cases = [
    [(entry) => { entry.source = 'git'; }, 'must come from crates.io, not git'],
    [(entry) => { delete entry.source; }, 'must come from crates.io, not nothing'],
    [(entry) => { delete entry.checksum; }, 'must carry a non-empty checksum'],
    [(entry) => { entry.checksum = ''; }, 'must carry a non-empty checksum'],
    [(entry) => { entry.checksum = 42; }, 'must carry a non-empty checksum'],
    [(entry) => { entry.path = '../../crates/agents-hub-nshm'; }, 'must be a registry entry without a path'],
    [(entry) => { entry.path = ''; }, 'must be a registry entry without a path'],
  ];
  for (const [mutate, expected] of cases) {
    const fixture = app();
    try {
      const lock = structuredClone(LOCK);
      mutate(lock.packages.find((entry) => entry.name === 'agents-hub-nshm'));
      write(join(fixture.appDir, 'nsh.lock'), `${JSON.stringify(lock, null, 2)}\n`);
      assertRefused(fixture.run(), 'nsh.lock', 'agents-hub-nshm', expected);
    } finally {
      rmSync(fixture.root, { recursive: true, force: true });
    }
  }
});

test('refuses a second dependency in the manifest', () => {
  const fixture = app();
  try {
    const manifest = structuredClone(MANIFEST);
    manifest.dependencies['mindcore-runtime'] = {
      path: '../../crates/mindcore-runtime',
      version: '^0.2.0-alpha.1',
    };
    write(join(fixture.appDir, 'nsh.json'), `${JSON.stringify(manifest, null, 2)}\n`);
    assertRefused(fixture.run(), 'nsh.json', 'mindcore-runtime');
  } finally {
    rmSync(fixture.root, { recursive: true, force: true });
  }
});

test('refuses any path dependency for the harness boundary, including one leaving the repository', () => {
  for (const dependency of [
    { path: '../../crates/agents-hub-nshm', version: '0.2.1', features: ['all-drivers'] },
    { path: '../../../agents-hub' },
    { path: '', version: '0.2.1' },
    { path: 'ext/agents-hub', version: '0.2.1' },
  ]) {
    const fixture = app();
    try {
      const manifest = structuredClone(MANIFEST);
      manifest.dependencies['agents-hub-nshm'] = dependency;
      write(join(fixture.appDir, 'nsh.json'), `${JSON.stringify(manifest, null, 2)}\n`);
      assertRefused(fixture.run(), 'nsh.json', 'agents-hub-nshm', 'crates.io registry dependency without a path');
    } finally {
      rmSync(fixture.root, { recursive: true, force: true });
    }
  }
});

test('refuses a malformed registry dependency for the harness boundary', () => {
  for (const dependency of [
    {},
    { version: '' },
    { version: '0.2.1', features: [''] },
    { version: '0.2.1', features: 'all-drivers' },
    { version: '0.2.1', git: 'https://example.invalid/agents-hub' },
  ]) {
    const fixture = app();
    try {
      const manifest = structuredClone(MANIFEST);
      manifest.dependencies['agents-hub-nshm'] = dependency;
      write(join(fixture.appDir, 'nsh.json'), `${JSON.stringify(manifest, null, 2)}\n`);
      assertRefused(fixture.run(), 'nsh.json', 'agents-hub-nshm');
    } finally {
      rmSync(fixture.root, { recursive: true, force: true });
    }
  }
});

test('refuses a lock entry that renames the harness module', () => {
  const fixture = app();
  try {
    const lock = structuredClone(LOCK);
    lock.packages.find((entry) => entry.name === 'agents-hub-nshm').module = 'agents-hub-private';
    write(join(fixture.appDir, 'nsh.lock'), `${JSON.stringify(lock, null, 2)}\n`);
    assertRefused(fixture.run(), 'nsh.lock', 'agents-hub-private');
  } finally {
    rmSync(fixture.root, { recursive: true, force: true });
  }
});

test('accepts the private embedder crate with exact MindCore path edges only', () => {
  const fixture = app();
  try {
    write(
      join(fixture.appDir, 'ext', 'viewer-embedder', 'Cargo.toml'),
      `${packageHeader('mind-viewer-embedder', 'publish = false\n')}[dependencies]
nsh-core = "0.11.0"
mindcore-spi = { path = "../../../../crates/mindcore-spi" }
mindcore-nshm = { path = "../../../../crates/mindcore-nshm" }
ureq = { version = "3.5", default-features = false }
`,
    );
    const result = fixture.run();
    assert.equal(result.status, 0, `stdout: ${result.stdout} stderr: ${result.stderr}`);
  } finally {
    rmSync(fixture.root, { recursive: true, force: true });
  }
});

test('refuses non-embedder MindCore edges, forbidden embedder crates, misplaced embedder and publish = true', () => {
  const forbiddenEmbedder = [
    ['mindcore-runtime', 'only mindcore-spi and mindcore-nshm are allowed'],
    ['mindcore-base', 'only mindcore-spi and mindcore-nshm are allowed'],
    ['mindcore-sqlite', 'only mindcore-spi and mindcore-nshm are allowed'],
    ['mindcore-cli', 'only mindcore-spi and mindcore-nshm are allowed'],
    ['mindcore-daemon', 'only mindcore-spi and mindcore-nshm are allowed'],
    ['mindcore-other', 'only mindcore-spi and mindcore-nshm are allowed'],
  ];
  for (const [name, expected] of forbiddenEmbedder) {
    const fixture = app();
    try {
      write(
        join(fixture.appDir, 'ext', 'viewer-embedder', 'Cargo.toml'),
        `${packageHeader('mind-viewer-embedder', 'publish = false\n')}[dependencies]
mindcore-spi = { path = "../../../../crates/mindcore-spi" }
mindcore-nshm = { path = "../../../../crates/mindcore-nshm" }
${name} = { path = "../../../../crates/${name}" }
`,
      );
      write(join(fixture.root, 'crates', name, 'Cargo.toml'), packageHeader(name));
      write(join(fixture.root, 'crates', name, 'src', 'lib.rs'), '');
      assertRefused(fixture.run(), 'Cargo.toml', name, expected);
    } finally {
      rmSync(fixture.root, { recursive: true, force: true });
    }
  }

  for (const declaration of [
    'mindcore-spi = "0.3"',
    'mindcore-spi = { path = "../../../../crates/mindcore-runtime" }',
    'mindcore-spi = { path = "../../../../crates/mindcore-other" }',
  ]) {
    const fixture = app();
    try {
      write(
        join(fixture.appDir, 'ext', 'viewer-embedder', 'Cargo.toml'),
        `${packageHeader('mind-viewer-embedder', 'publish = false\n')}[dependencies]
mindcore-nshm = { path = "../../../../crates/mindcore-nshm" }
${declaration}
`,
      );
      assertRefused(fixture.run(), 'Cargo.toml', 'mindcore-spi', 'exact path dependency');
    } finally {
      rmSync(fixture.root, { recursive: true, force: true });
    }
  }

  {
    const fixture = app();
    try {
      write(
        join(fixture.appDir, 'ext', 'folder-source', 'Cargo.toml'),
        `${packageHeader('mind-viewer-folder-source')}[dependencies]
nsh-core = "0.11.0"
mindcore-spi = { path = "../../../../crates/mindcore-spi" }
`,
      );
      assertRefused(fixture.run(), 'Cargo.toml', 'mindcore-spi is a MindCore dependency');
    } finally {
      rmSync(fixture.root, { recursive: true, force: true });
    }
  }

  {
    const fixture = app();
    try {
      const outside = join(fixture.root, 'outside-embedder');
      write(join(outside, 'src', 'lib.rs'), '');
      write(
        join(outside, 'Cargo.toml'),
        `${packageHeader('mind-viewer-embedder', 'publish = false\n')}`,
      );
      const manifest = structuredClone(MANIFEST);
      manifest.dependencies['mind-viewer-embedder'] = { path: '../../outside-embedder', version: '^0.2.0-alpha.1' };
      write(join(fixture.appDir, 'nsh.json'), `${JSON.stringify(manifest, null, 2)}\n`);
      const lock = structuredClone(LOCK);
      lock.packages.find((entry) => entry.name === 'mind-viewer-embedder').path = '../../outside-embedder';
      write(join(fixture.appDir, 'nsh.lock'), `${JSON.stringify(lock, null, 2)}\n`);
      assertRefused(fixture.run(), 'nsh.json', 'mind-viewer-embedder must live inside the application');
    } finally {
      rmSync(fixture.root, { recursive: true, force: true });
    }
  }

  {
    const fixture = app();
    try {
      write(
        join(fixture.appDir, 'ext', 'viewer-embedder', 'Cargo.toml'),
        `${packageHeader('mind-viewer-embedder', 'publish = true\n')}[dependencies]
mindcore-spi = { path = "../../../../crates/mindcore-spi" }
mindcore-nshm = { path = "../../../../crates/mindcore-nshm" }
`,
      );
      assertRefused(fixture.run(), 'nsh.json', 'mind-viewer-embedder must declare publish = false');
    } finally {
      rmSync(fixture.root, { recursive: true, force: true });
    }
  }
});

test('refuses any capabilities beyond clipboard and picker including network for the embedder boundary', () => {
  for (const capabilities of [
    { picker: true, clipboard: true, network: true },
    { picker: true, clipboard: true, http: true },
  ]) {
    const fixture = app();
    try {
      const manifest = structuredClone(MANIFEST);
      manifest.capabilities = capabilities;
      write(join(fixture.appDir, 'nsh.json'), `${JSON.stringify(manifest, null, 2)}\n`);
      assertRefused(fixture.run(), 'nsh.json', 'capabilities', 'only clipboard and picker are allowed');
    } finally {
      rmSync(fixture.root, { recursive: true, force: true });
    }
  }
});

test('refuses a MindCore edge in the application crate', () => {
  const fixture = app();
  try {
    write(
      join(fixture.appDir, 'ext', 'folder-source', 'Cargo.toml'),
      packageHeader('mind-viewer-folder-source') + '[dependencies]\nnsh-core = "0.9"\nmindcore-runtime = "0.2"\n',
    );
    assertRefused(fixture.run(), 'Cargo.toml', 'mindcore-runtime is a MindCore dependency');
  } finally {
    rmSync(fixture.root, { recursive: true, force: true });
  }
});

test('checks the package behind Cargo aliases, including target and build dependencies', () => {
  const fixture = app();
  try {
    const path = join(fixture.appDir, 'ext', 'folder-source', 'Cargo.toml');
    const header = packageHeader('mind-viewer-folder-source');
    write(path, `${header}[dependencies]
nsh-core = "0.9"
files = { package = "serde", version = "1" }
[dev-dependencies.tmp]
package = "tempfile"
version = "3"
[target.'cfg(unix)']
dependencies.worker = { package = "tokio", version = "1" }
[target.'cfg(unix)'.dependencies.mindcore-files]
package = "rustix"
version = "1"
`);
    const result = fixture.run();
    assert.equal(result.status, 0, result.stderr);

    for (const declaration of [
      '[dependencies.alias]\npackage = "mindcore-runtime"\nversion = "*"',
      '[dependencies]\nstorage = { package = "mindcore-runtime", version = "*" }',
      '[build-dependencies]\nstorage = { version = "*", package = "mindcore-runtime" }',
      `[target.'cfg(unix)'.build-dependencies.binding]\npackage = 'mindcore-runtime'\nversion = "*"`,
      `[target.'cfg(unix)'.dependencies]\nmindcore-runtime = "*"`,
      `[target.'cfg(unix)']\ndependencies.mindcore-runtime = { path = "../../../../crates/mindcore-runtime" }`,
      `[target.'cfg(unix)']\ndependencies.storage = { package = "mindcore-runtime", path = "../../../../crates/mindcore-runtime" }`,
      `[target.'cfg(unix)'.dev-dependencies.mindcore-runtime]\nversion = "*"`,
    ]) {
      write(path, `${header}${declaration}\n`);
      assertRefused(fixture.run(), 'Cargo.toml', 'mindcore-runtime is a MindCore dependency');
    }
  } finally {
    rmSync(fixture.root, { recursive: true, force: true });
  }
});

test('fails closed when Cargo is unavailable', () => {
  const fixture = app();
  try {
    const result = spawnSync(process.execPath, [SCRIPT, fixture.appDir], {
      encoding: 'utf8',
      env: { ...process.env, PATH: fixture.root },
    });
    assertRefused(result, 'cargo metadata failed');
  } finally {
    rmSync(fixture.root, { recursive: true, force: true });
  }
});

test('refuses compact side-effect imports and literal template dynamic imports in every spelling', () => {
  const fixture = app();
  try {
    const file = join(fixture.appDir, 'src', 'intake', 'preview.ts');
    write(file, [
      'import"fs/promises";',
      "import 'path';",
      'import"mindcore/private";',
      'const fs = import(`fs/promises`);',
      'const privateStore = import(`mindcore/store`);',
      'const crypto = import("crypto");',
    ].join('\n'));
    const location = relative(process.cwd(), file);
    assertRefused(fixture.run(),
      `${location}:1: "fs/promises" is not an allowed module`,
      `${location}:2: "path" is not an allowed module`,
      `${location}:3: "mindcore/private" is not an allowed module`,
      `${location}:4: "fs/promises" is not an allowed module`,
      `${location}:5: "mindcore/store" is not an allowed module`,
      `${location}:6: "crypto" is restricted to`);
  } finally {
    rmSync(fixture.root, { recursive: true, force: true });
  }
});

test('refuses private side-effect imports, literal dynamic imports and re-exports', () => {
  const fixture = app();
  try {
    write(join(fixture.appDir, 'src', 'private.ts'), `import "mindcore/init";
const store = import("mindcore/store");
export * from "mindcore/internal";
`);
    assertRefused(fixture.run(), 'mindcore/init', 'mindcore/store', 'mindcore/internal');
  } finally {
    rmSync(fixture.root, { recursive: true, force: true });
  }
});

test('applies import policy to literal first arguments with trailing content', () => {
  const fixture = app();
  try {
    const file = join(fixture.appDir, 'src', 'computed.ts');
    write(file, [
      'const privateStore = import("mindcore/private", {});',
      'const fs = import("fs/promises", {});',
      'const relative = import("../../../crates/mindcore-runtime/src/lib.rs", {});',
    ].join('\n'));
    assertRefused(fixture.run(),
      `${relative(process.cwd(), file)}:1: "mindcore/private" is not an allowed module`,
      `${relative(process.cwd(), file)}:2: "fs/promises" is not an allowed module`,
      `${relative(process.cwd(), file)}:3: "../../../crates/mindcore-runtime/src/lib.rs" leaves the application`);
  } finally {
    rmSync(fixture.root, { recursive: true, force: true });
  }
});

test('refuses non-literal dynamic import specifiers', () => {
  const fixture = app();
  try {
    const file = join(fixture.appDir, 'src', 'computed.ts');
    const denied = [
      'const privateStore = import(`mindcore/${"private"}`);',
      'const privateStore = import(`mindcore/${"private"}`, {});',
      'const unknownBase = import(`nsh/${base}`);',
      'const privateStore = import("mindcore/" + "private");',
      'const privateStore = import(/* comment */ name);',
    ];
    for (const source of denied) {
      write(file, source);
      assertRefused(fixture.run(),
        `${relative(process.cwd(), file)}:1: computed import specifier cannot be verified`);
    }
  } finally {
    rmSync(fixture.root, { recursive: true, force: true });
  }
});

test('refuses a lock entry that renames the single Mind module', () => {
  const fixture = app();
  try {
    const lock = structuredClone(LOCK);
    lock.packages.find((entry) => entry.name === 'mindcore-nshm').module = 'mindcore-private';
    write(join(fixture.appDir, 'nsh.lock'), `${JSON.stringify(lock, null, 2)}\n`);
    assertRefused(fixture.run(), 'nsh.lock', 'mindcore-private');
  } finally {
    rmSync(fixture.root, { recursive: true, force: true });
  }
});

test('does not read a specifier written in a comment as an import', () => {
  const fixture = app();
  try {
    write(
      join(fixture.appDir, 'src', 'notes.ts'),
      '// import { open } from "mindcore/private/store";\n' +
        '/* require("mindcore/dist/store") */\n' +
        '// import"fs/promises"; import(`mindcore/private`);\n' +
        'const label = "id:open-import";\n' +
        'const example = \'import"fs/promises"; import(`other-package`)\';\n' +
        'export const note = "from \\"mindcore/private\\"";\n',
    );
    const result = fixture.run();
    assert.equal(result.status, 0, `stdout: ${result.stdout} stderr: ${result.stderr}`);
  } finally {
    rmSync(fixture.root, { recursive: true, force: true });
  }
});
