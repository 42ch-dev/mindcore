#!/usr/bin/env bun
// Fail-closed boundary check for the Mind Viewer application: every Mind
// operation goes through the one generated `mindcore` module, harness
// discovery and execution go through the one generated `agents-hub` module,
// optional embeddings go through the app's private `viewer-embedder` module
// from its one gateway file, and the app's only other module is its own
// `folder-source` picker, beside the Native Shell built-ins the runtime
// supplies. Only the named files may import the additional host built-ins for
// consent hashing, the app's data directory, staged test environment reads and
// the embeddings gateway. No second Mind or harness dependency, no private
// Mindcore path, no fs/path capability in the app, no MindCore edge in the
// app's own crate, no capability beyond clipboard and picker, and no lock entry
// that renames the registered modules or drops a registry source or checksum.
//
//   bun tooling/ci/viewer-imports.mjs [appDir]
//
// Cargo reads the manifests offline without building or running the app.
// The rest of the check reads the lock and TypeScript imports. Every
// violation prints one `::error::` line and the run exits 1; a clean app prints
// one line and exits 0. A missing or unreadable file is a violation, never a
// pass, so a broken tree can never read as a boundary it does not have.
import { spawnSync } from 'node:child_process';
import { readdirSync, readFileSync } from 'node:fs';
import { basename, extname, isAbsolute, join, relative, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

// These modules are available throughout the application.
const ALLOWED_MODULES = new Set([
  'agents-hub',
  'folder-source',
  'mindcore',
  'nsh',
  'nsh/base',
  'nsh/test',
  'zlib',
]);
// Match the native relative path exactly, not a basename or a path suffix.
const HOST_IMPORTERS = new Map([
  ['crypto', [join('src', 'analysis', 'consent.ts')]],
  ['viewer-embedder', [join('src', 'state', 'embedder.ts')]],
  ['process', [
    'App.tsx',
    join('src', 'state', 'minds.ts'),
    join('src', 'boundary.test.ts'),
    join('src', 'intake', 'preview.test.ts'),
  ]],
]);
// The one MindCore registration, the harness boundary and the one
// application-owned native module, each with the module name the lock must
// give it. Only the harness boundary admits a crates.io registry dependency.
const MODULES = new Map([
  ['mindcore-nshm', 'mindcore'],
  ['mind-viewer-folder-source', 'folder-source'],
  ['mind-viewer-embedder', 'viewer-embedder'],
  ['agents-hub-nshm', 'agents-hub'],
]);
const REGISTRY_MODULES = { 'agents-hub-nshm': true };
// The one app crate allowed exact MindCore path dependencies: its private
// embedder module, and only on the two crates the embedding seam needs.
const EMBEDDER_MANIFEST = join('ext', 'viewer-embedder', 'Cargo.toml');
const EMBEDDER_MINDCORE_DEPENDENCIES = new Map([
  ['mindcore-spi', join('crates', 'mindcore-spi')],
  ['mindcore-nshm', join('crates', 'mindcore-nshm')],
]);
const MINDCORE_DEPENDENCY = /^mindcore(?:$|-)/;
const SOURCE_EXTENSIONS = new Set(['.js', '.jsx', '.mjs', '.ts', '.tsx']);
// Generated declarations and installed packages are output, not app source.
const SKIPPED_DIRECTORIES = new Set(['.git', '.nsh', 'node_modules']);
const STATIC_IMPORT_SPECIFIER = /\b(?:from|import)\s*(?!\()(['"])(.*?)\1/g;
const COMPUTED_IMPORT_SPECIFIER = /\b(?:import|require)\s*(?:\(\s*)+/g;

// A slash after a value is division. Only skip a complete, single-line
// regexp where an expression can start; a slash in a character class is data.
const REGEXP_PREFIX =
  /(?:^|[([{:;,=!?&|^~*%>/]|(?<![+-])[+-]|(?<![.$])\b(?:return|throw|case|typeof|void|delete|yield|await|in|instanceof))\s*$/;
const REGEXP_LITERAL =
  /\/(?:\\[^\r\n]|[^\r\n/\\[]|\[(?:\\[^\r\n]|[^\r\n\]\\])*\])+\/[a-z]*/y;

// Keep offsets and delimiters, not words like "import" inside UI strings.
// Template substitutions are code and can themselves contain literal imports.
// This masks plain JavaScript and TypeScript; TSX/JSX sources are read by
// Bun.Transpiler instead of a hand-written JSX grammar.
function maskSource(source) {
  let out = '';
  let quote = null;
  const interpolations = [];
  let depth = 0;
  for (let index = 0; index < source.length; ) {
    const char = source[index];
    const next = source[index + 1];
    if (quote !== null) {
      if (char === '\\') {
        out += '__';
        index += 2;
      } else if (quote === '`' && char === '$' && next === '{') {
        interpolations.push({ depth });
        quote = null;
        out += '${';
        index += 2;
      } else {
        out += char === quote ? char : '_';
        if (char === quote) quote = null;
        index += 1;
      }
      continue;
    }
    if (char === '{') depth += 1;
    if (char === '}') {
      const top = interpolations.at(-1);
      if (top !== undefined && top.depth === depth) {
        interpolations.pop();
        quote = '`';
      } else {
        depth -= 1;
      }
    }
    if (char === '"' || char === "'" || char === '`') {
      quote = char;
      out += char;
      index += 1;
      continue;
    }
    if (char === '/' && next === '/') {
      while (index < source.length && source[index] !== '\n') {
        out += ' ';
        index += 1;
      }
      continue;
    }
    if (char === '/' && next === '*') {
      while (index < source.length && !(source[index] === '*' && source[index + 1] === '/')) {
        out += source[index] === '\n' ? '\n' : ' ';
        index += 1;
      }
      out += '  ';
      index += 2;
      continue;
    }
    if (char === '/' && source[index - 1] !== '<') {
      REGEXP_LITERAL.lastIndex = index;
      if (REGEXP_LITERAL.test(source) && REGEXP_PREFIX.test(out)) {
        out += '_'.repeat(REGEXP_LITERAL.lastIndex - index);
        index = REGEXP_LITERAL.lastIndex;
        continue;
      }
    }
    out += char;
    index += 1;
  }
  return out;
}

function skipTrivia(source, index) {
  while (index < source.length) {
    if (/\s/.test(source[index])) {
      index += 1;
    } else if (source[index] === '/' && source[index + 1] === '/') {
      const end = source.indexOf('\n', index);
      index = end === -1 ? source.length : end + 1;
    } else if (source[index] === '/' && source[index + 1] === '*') {
      const end = source.indexOf('*/', index + 2);
      index = end === -1 ? source.length : end + 2;
    } else {
      break;
    }
  }
  return index;
}

// Read the complete first argument from the original source so template
// substitutions cannot be hidden by masking. A closing delimiter or an
// interpolation makes the argument incomplete or computed.
function literalCall(source, masked, match) {
  const start = skipTrivia(source, match.index + match[0].length);
  const quote = source[start];
  if (!['"', "'", '`'].includes(quote)) return null;
  let value = '';
  for (let index = start + 1; index < source.length; index += 1) {
    const char = source[index];
    if (char === '\\') {
      value += char + (source[index + 1] ?? '');
      index += 1;
    } else if (char === '$' && source[index + 1] === '{') {
      return null;
    } else if (char === quote) {
      const next = skipTrivia(source, index + 1);
      if (source[next] !== ',' && source[next] !== ')') return null;
      return {
        index: match.index,
        0: source.slice(match.index, index + 1),
        1: quote,
        2: value,
      };
    } else {
      value += char;
    }
  }
  return null;
}

function literalIndex(source, from, specifier) {
  let found = -1;
  for (const quote of ['"', "'", '`']) {
    const at = source.indexOf(quote + specifier + quote, from);
    if (at !== -1 && (found === -1 || at < found)) found = at;
  }
  return found;
}

function lineAt(source, index) {
  let line = 1;
  for (let at = 0; at < index; at += 1) {
    if (source[at] === '\n') line += 1;
  }
  return line;
}

function walk(root, isWanted) {
  const files = [];
  const visit = (directory) => {
    for (const entry of readdirSync(directory, { withFileTypes: true })) {
      const path = join(directory, entry.name);
      if (entry.isDirectory()) {
        if (!SKIPPED_DIRECTORIES.has(entry.name)) visit(path);
      } else if (entry.isFile() && isWanted(path)) {
        files.push(path);
      }
    }
  };
  visit(root);
  return files;
}

// One metadata call covers all members of a workspace. Only inspect the
// requested manifests: MindCore's own crates may depend on one another.
function cargoPackage(file, packages, fail) {
  if (packages.has(file)) return packages.get(file);
  const result = spawnSync('cargo', [
    'metadata', '--locked', '--offline', '--no-deps', '--format-version', '1',
    '--manifest-path', file,
  ], { encoding: 'utf8' });
  if (result.status !== 0) {
    fail(file, `cargo metadata failed: ${result.error?.message ?? result.stderr.trim()}`);
    return;
  }
  for (const pkg of JSON.parse(result.stdout).packages) {
    packages.set(pkg.manifest_path, pkg);
  }
  if (!packages.has(file)) fail(file, 'cargo metadata returned no package for this manifest');
  return packages.get(file);
}

function readJson(root, name, fail) {
  try {
    return JSON.parse(readFileSync(join(root, name), 'utf8'));
  } catch (error) {
    fail(name, `unreadable or malformed (${error.message})`);
    return null;
  }
}

function plainObject(value) {
  return value !== null && typeof value === 'object' && !Array.isArray(value);
}

function isInside(root, target) {
  const inside = relative(root, target);
  return inside === '' || (!inside.startsWith('..') && !isAbsolute(inside));
}

function checkViewer(appDir) {
  const root = resolve(appDir);
  const violations = [];
  const cargoPackages = new Map();
  const fail = (where, message) => violations.push(`${where}: ${message}`);

  // 1. The manifest registers exactly the four modules (mindcore,
  // folder-source, viewer-embedder, agents-hub), grants exactly the clipboard
  // and picker capabilities, and nothing else.
  const manifest = readJson(root, 'nsh.json', fail);
  const declared = plainObject(manifest) && plainObject(manifest.dependencies)
    ? manifest.dependencies
    : null;
  if (manifest !== null && declared === null) {
    fail('nsh.json', 'no dependencies object');
  }
  if (plainObject(manifest)) {
    const capabilities = manifest.capabilities;
    if (!plainObject(capabilities)) {
      fail('nsh.json', 'capabilities must be an object granting exactly clipboard: true and picker: true');
    } else {
      const keys = Object.keys(capabilities).sort();
      if (keys.join(',') !== 'clipboard,picker') {
        fail('nsh.json', `capabilities are [${keys.join(', ')}]; only clipboard and picker are allowed`);
      }
      for (const name of ['clipboard', 'picker']) {
        if (name in capabilities && capabilities[name] !== true) {
          fail('nsh.json', `capabilities.${name} must be true`);
        }
      }
    }
  }
  if (declared !== null) {
    const names = Object.keys(declared).sort();
    const expected = [...MODULES.keys()].sort();
    if (names.join(',') !== expected.join(',')) {
      fail(
        'nsh.json',
        `dependencies are [${names.join(', ')}]; only [${expected.join(', ')}] are part of the boundary`,
      );
    }
    for (const [name, module] of MODULES) {
      if (!(name in declared)) continue;
      const dependency = declared[name];
      if (!plainObject(dependency)) {
        fail('nsh.json', `${name} must be a dependency object`);
        continue;
      }
      const hasPath = typeof dependency.path === 'string' && dependency.path.length > 0;
      if (REGISTRY_MODULES[name] === true) {
        if ('path' in dependency || hasPath) {
          fail('nsh.json', `${name} must be a crates.io registry dependency without a path`);
          continue;
        }
        const extra = Object.keys(dependency).filter((key) => key !== 'version' && key !== 'features');
        if (extra.length > 0) {
          fail('nsh.json', `${name} only accepts version and features, not ${extra.join(', ')}`);
          continue;
        }
        if (typeof dependency.version !== 'string' || dependency.version.length === 0) {
          fail('nsh.json', `${name} must pin a registry version`);
          continue;
        }
        if (dependency.features !== undefined && (
          !Array.isArray(dependency.features) ||
          dependency.features.some((feature) => typeof feature !== 'string' || feature.length === 0)
        )) {
          fail('nsh.json', `${name} features must be a list of non-empty names`);
        }
        continue;
      }
      if (!hasPath) {
        fail('nsh.json', `${name} must be a path dependency inside this repository`);
        continue;
      }
      const target = resolve(root, dependency.path);
      const pkg = cargoPackage(join(target, 'Cargo.toml'), cargoPackages, fail);
      if (!pkg) continue;
      if (pkg.name !== name) {
        fail('nsh.json', `${name} path ${dependency.path} carries package ${pkg.name}`);
      }
      if ((module === 'folder-source' || module === 'viewer-embedder') && !isInside(root, target)) {
        fail('nsh.json', `${name} must live inside the application`);
      }
      if (module === 'viewer-embedder' && !(Array.isArray(pkg.publish) && pkg.publish.length === 0)) {
        fail('nsh.json', `${name} must declare publish = false`);
      }
    }
  }

  // 2. The lock keeps every registered module by name, and registry entries
  // carry a crates.io source and a checksum with no path.
  const lock = readJson(root, 'nsh.lock', fail);
  const packages = plainObject(lock) && Array.isArray(lock.packages) ? lock.packages : null;
  if (lock !== null && packages === null) {
    fail('nsh.lock', 'no packages array');
  }
  if (packages !== null) {
    const locked = new Map();
    for (const entry of packages) {
      if (!plainObject(entry) || typeof entry.name !== 'string') {
        fail('nsh.lock', 'a package entry has no name');
        continue;
      }
      locked.set(entry.name, entry.module);
      if (REGISTRY_MODULES[entry.name] === true) {
        if (entry.source !== 'crates.io') {
          fail('nsh.lock', `${entry.name} must come from crates.io, not ${entry.source ?? 'nothing'}`);
        }
        if (typeof entry.checksum !== 'string' || entry.checksum.length === 0) {
          fail('nsh.lock', `${entry.name} must carry a non-empty checksum`);
        }
        if ('path' in entry) {
          fail('nsh.lock', `${entry.name} must be a registry entry without a path`);
        }
      }
    }
    for (const [name, module] of MODULES) {
      if (!locked.has(name)) {
        fail('nsh.lock', `${name} is missing`);
      } else if (locked.get(name) !== module) {
        fail('nsh.lock', `${name} is registered as ${locked.get(name) ?? 'nothing'}, not ${module}`);
      }
    }
    for (const name of locked.keys()) {
      if (!MODULES.has(name)) fail('nsh.lock', `${name} is not part of the boundary`);
    }
  }

  // 3. Every import names an allowed module or a relative path inside the app.
  const sources = walk(root, (path) => SOURCE_EXTENSIONS.has(extname(path)));
  for (const file of sources) {
    const shown = relative(process.cwd(), file);
    let source;
    try {
      source = readFileSync(file, 'utf8');
    } catch (error) {
      fail(shown, `unreadable (${error.message})`);
      continue;
    }
    const verify = (where, specifier) => {
      if (ALLOWED_MODULES.has(specifier)) return;
      const importers = HOST_IMPORTERS.get(specifier);
      if (importers) {
        if (!importers.includes(relative(root, file))) {
          fail(where, `"${specifier}" is restricted to ${importers.join(', ')}`);
        }
        return;
      }
      if (specifier === '.' || specifier === '..' || specifier.startsWith('./') || specifier.startsWith('../')) {
        if (isInside(root, resolve(file, '..', specifier))) return;
        fail(where, `"${specifier}" leaves the application`);
        return;
      }
      fail(
        where,
        `"${specifier}" is not an allowed module; Mind operations use "mindcore", the picker "folder-source", optional embeddings "viewer-embedder" (only from src/state/embedder.ts) and harness operations use "agents-hub"`,
      );
    };
    const extension = extname(file);
    if (extension === '.tsx' || extension === '.jsx') {
      const transpiler = new Bun.Transpiler({ loader: extension === '.tsx' ? 'tsx' : 'jsx' });
      let scan;
      let transformed;
      try {
        scan = transpiler.scan(source);
        transformed = transpiler.transformSync(source);
      } catch (error) {
        fail(shown, `unparsable source (${error.message})`);
        continue;
      }
      let cursor = 0;
      for (const entry of scan.imports) {
        if (typeof entry.path !== 'string') continue;
        const index = literalIndex(source, cursor, entry.path);
        if (index !== -1) cursor = index + entry.path.length + 2;
        verify(`${shown}:${lineAt(source, index === -1 ? cursor : index)}`, entry.path);
      }
      // require() calls and non-literal dynamic imports are invisible to scan;
      // the transformed source is plain JavaScript, so the retained masker can
      // read them without a JSX grammar of its own.
      const masked = maskSource(transformed);
      for (const match of masked.matchAll(COMPUTED_IMPORT_SPECIFIER)) {
        const literal = literalCall(transformed, masked, match);
        if (literal === null) {
          fail(shown, 'computed import specifier cannot be verified');
        } else if (/\brequire\s*\(/.test(match[0])) {
          const index = literalIndex(source, 0, literal[2]);
          verify(index === -1 ? shown : `${shown}:${lineAt(source, index)}`, literal[2]);
        }
      }
      continue;
    }
    const masked = maskSource(source);
    const literalImports = [...masked.matchAll(STATIC_IMPORT_SPECIFIER)];
    const computedImports = [];
    for (const match of masked.matchAll(COMPUTED_IMPORT_SPECIFIER)) {
      const literal = literalCall(source, masked, match);
      if (literal) literalImports.push(literal);
      else computedImports.push(match);
    }
    for (const match of literalImports) {
      const end = match.index + match[0].length - 1;
      const specifier = source.slice(end - match[2].length, end);
      const at = `${shown}:${lineAt(source, match.index)}`;
      if (match[1] === '`' && /\$\{/.test(source.slice(end - match[2].length, end))) {
        fail(at, 'computed import specifier cannot be verified');
        continue;
      }
      verify(at, specifier);
    }
    for (const match of computedImports) {
      fail(
        `${shown}:${lineAt(source, match.index)}`,
        'computed import specifier cannot be verified',
      );
    }
  }

  // 4. Only the private embedder crate may hold exact MindCore path edges,
  // and only on the two crates its embedding seam needs. Every other app crate
  // keeps zero MindCore edges, and any other MindCore declaration fails closed.
  const repository = resolve(root, '..', '..');
  const embedderManifest = resolve(root, EMBEDDER_MANIFEST);
  const manifests = walk(root, (path) => basename(path) === 'Cargo.toml');
  for (const file of manifests) {
    const shown = relative(process.cwd(), file);
    const pkg = cargoPackage(file, cargoPackages, fail);
    if (!pkg) continue;
    const isEmbedder = resolve(file) === embedderManifest;
    // Cargo reports the package in `name` and the local alias in `rename`.
    for (const { name, path, source } of pkg.dependencies) {
      if (!MINDCORE_DEPENDENCY.test(name)) continue;
      if (isEmbedder) {
        const expected = EMBEDDER_MINDCORE_DEPENDENCIES.get(name);
        if (expected === undefined) {
          fail(
            shown,
            `${name} is a MindCore dependency; only mindcore-spi and mindcore-nshm are allowed in ext/viewer-embedder`,
          );
          continue;
        }
        const resolvedPath = typeof path === 'string' && path.length > 0 ? resolve(path) : null;
        if (resolvedPath !== resolve(repository, expected) || source !== null) {
          fail(
            shown,
            `${name} must be an exact path dependency on ${expected.replaceAll('\\', '/')}`,
          );
        }
        continue;
      }
      fail(shown, `${name} is a MindCore dependency; the application's own crate depends on none`);
    }
  }

  return violations;
}

function main() {
  const appDir = process.argv[2] ?? 'apps/mind-viewer';
  const violations = checkViewer(appDir);
  if (violations.length === 0) {
    console.log(`${appDir}: boundary ok`);
    return 0;
  }
  for (const violation of violations) console.error(`::error::${violation}`);
  console.error(`${appDir}: ${violations.length} boundary violation(s)`);
  return 1;
}

if (process.argv[1] !== undefined && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  process.exitCode = main();
}
