#!/usr/bin/env node
// Fail-closed boundary check for the Mind Viewer application: every Mind
// operation goes through the one generated `mindcore` module, and the app's
// only other module is its own `folder-source` picker, beside the Native Shell
// built-ins the runtime supplies. Only the named host files may use the
// additional built-ins for consent, process overlays and the process probe.
// No second Mind or external dependency, no private Mindcore path,
// no MindCore edge in the app's own crate, and no lock entry that renames the
// single Mind module.
//
//   node tooling/ci/viewer-imports.mjs [appDir]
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
  'folder-source',
  'mindcore',
  'nsh',
  'nsh/base',
  'nsh/test',
  'process',
  'zlib',
]);
// Match the native relative path exactly, not a basename or a path suffix.
const overlayWriters = [
  join('src', 'analysis', 'destination.ts'),
  join('src', 'reasoning', 'process.ts'),
];
const HOST_IMPORTERS = new Map([
  ['crypto', [join('src', 'analysis', 'consent.ts')]],
  ['fs/promises', overlayWriters],
  ['path', [...overlayWriters, join('src', 'reasoning', 'process-boundary.test.ts')]],
]);
// The one MindCore registration and the one application-owned native module,
// each with the module name the lock must give it.
const MODULES = new Map([
  ['mindcore-nshm', 'mindcore'],
  ['mind-viewer-folder-source', 'folder-source'],
]);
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

// JSX opens only where an expression can start and only with a tag-like head,
// so comparison operators stay JavaScript. A TSX type-parameter list such as
// `<T>(x: T) => T` or `<T extends unknown>(x: T) => x` also closes its head at
// `>` (balancing nested type arguments and skipping type-level `=>` arrows),
// but the following `(...) =>` marks it as a generic function signature
// or arrow function instead of a JSX tag.
function jsxTagStart(source, index, masked) {
  if (!REGEXP_PREFIX.test(masked)) return false;
  const first = source[index + 1];
  if (first === '>') return true;
  if (first === undefined || !/[A-Za-z_$]/.test(first)) return false;
  let at = index + 2;
  while (at < source.length && /[\w$.:-]/.test(source[at])) at += 1;
  const after = source[at];
  if (after === undefined || !(/[\s>/]/.test(after) || after === '{')) return false;
  let cursor = at;
  for (let quote = null, braces = 0, angles = 1; cursor < source.length; cursor += 1) {
    const char = source[cursor];
    if (quote !== null) {
      if (char === '\\') cursor += 1;
      else if (char === quote) quote = null;
    } else if (char === '"' || char === "'" || char === '`') {
      quote = char;
    } else if (char === '{') {
      braces += 1;
    } else if (char === '}') {
      braces -= 1;
    } else if (braces === 0 && char === '<') {
      angles += 1;
    } else if (braces === 0 && char === '>' && source[cursor - 1] !== '=') {
      angles -= 1;
      if (angles === 0) break;
    }
  }
  if (cursor >= source.length) return false;
  let open = cursor + 1;
  while (/\s/.test(source[open] ?? '')) open += 1;
  if (source[open] !== '(') return true;
  let depth = 0;
  let close = open;
  for (let quote = null; close < source.length; close += 1) {
    const char = source[close];
    if (quote !== null) {
      if (char === '\\') close += 1;
      else if (char === quote) quote = null;
    } else if (char === '"' || char === "'" || char === '`') {
      quote = char;
    } else if (char === '(') {
      depth += 1;
    } else if (char === ')' && --depth === 0) {
      break;
    }
  }
  let arrow = close + 1;
  while (/\s/.test(source[arrow] ?? '')) arrow += 1;
  return !(source[arrow] === '=' && source[arrow + 1] === '>');
}

// Keep offsets and delimiters, not words like "import" inside UI strings.
// Template substitutions and JSX expressions are code and can themselves
// contain literal imports. JSX text is masked so its quotes and slashes cannot
// open strings or comments that hide later imports.
function maskSource(source, jsx = false) {
  let out = '';
  let quote = null;
  let mode = 'js';
  const interpolations = [];
  const jsxStack = [];
  let depth = 0;
  for (let index = 0; index < source.length; ) {
    const char = source[index];
    const next = source[index + 1];
    if (mode === 'jsxText') {
      if (char === '{') {
        interpolations.push({ kind: 'jsx', depth, mode: 'jsxText' });
        mode = 'js';
        out += char;
        index += 1;
      } else if (char === '<' && next === '/') {
        const end = source.indexOf('>', index + 2);
        const stop = end === -1 ? source.length : end + 1;
        for (let at = index; at < stop; at += 1) {
          out += source[at] === '\n' ? '\n' : '_';
        }
        const parent = jsxStack.pop();
        mode = parent ? parent.mode : 'js';
        index = stop;
      } else if (char === '<' && (next === '>' || (next !== undefined && /[A-Za-z_$]/.test(next)))) {
        jsxStack.push({ mode: 'jsxText' });
        mode = 'jsxTag';
        out += char;
        index += 1;
      } else {
        out += char === '\n' || char === '\r' ? char : '_';
        index += 1;
      }
      continue;
    }
    if (quote !== null) {
      if (char === '\\') {
        out += '__';
        index += 2;
      } else if (quote === '`' && char === '$' && next === '{') {
        interpolations.push({ kind: 'template', depth });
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
    if (mode === 'jsxTag') {
      if (char === '"' || char === "'") {
        quote = char;
        out += char;
        index += 1;
      } else if (char === '{') {
        interpolations.push({ kind: 'jsx', depth, mode: 'jsxTag' });
        mode = 'js';
        out += char;
        index += 1;
      } else if (char === '/' && next === '>') {
        const parent = jsxStack.pop();
        mode = parent ? parent.mode : 'js';
        out += '/>';
        index += 2;
      } else if (char === '>') {
        mode = 'jsxText';
        out += char;
        index += 1;
      } else {
        out += char;
        index += 1;
      }
      continue;
    }
    if (char === '{') depth += 1;
    if (char === '}') {
      const top = interpolations.at(-1);
      if (top !== undefined && top.depth === depth) {
        interpolations.pop();
        if (top.kind === 'template') quote = '`';
        else mode = top.mode;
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
    if (jsx && char === '<' && jsxTagStart(source, index, out)) {
      jsxStack.push({ mode: 'js' });
      mode = 'jsxTag';
      out += char;
      index += 1;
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

  // 1. The manifest registers exactly the two modules and nothing else.
  const manifest = readJson(root, 'nsh.json', fail);
  const declared = plainObject(manifest) && plainObject(manifest.dependencies)
    ? manifest.dependencies
    : null;
  if (manifest !== null && declared === null) {
    fail('nsh.json', 'no dependencies object');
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
      if (!plainObject(dependency) || typeof dependency.path !== 'string') {
        fail('nsh.json', `${name} must be a path dependency inside this repository`);
        continue;
      }
      const target = resolve(root, dependency.path);
      const pkg = cargoPackage(join(target, 'Cargo.toml'), cargoPackages, fail);
      if (!pkg) continue;
      if (pkg.name !== name) {
        fail('nsh.json', `${name} path ${dependency.path} carries package ${pkg.name}`);
      }
      if (module === 'folder-source' && !isInside(root, target)) {
        fail('nsh.json', `${name} must live inside the application`);
      }
    }
  }

  // 2. The lock keeps that one Mind module and one picker, by name.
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
    const masked = maskSource(source, extname(file) === '.tsx' || extname(file) === '.jsx');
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
      if (ALLOWED_MODULES.has(specifier)) continue;
      const importers = HOST_IMPORTERS.get(specifier);
      if (importers) {
        if (!importers.includes(relative(root, file))) {
          fail(at, `"${specifier}" is restricted to ${importers.join(', ')}`);
        }
        continue;
      }
      if (specifier === '.' || specifier === '..' || specifier.startsWith('./') || specifier.startsWith('../')) {
        if (isInside(root, resolve(file, '..', specifier))) continue;
        fail(at, `"${specifier}" leaves the application`);
        continue;
      }
      fail(
        at,
        `"${specifier}" is not an allowed module; Mind operations use "mindcore", the picker "folder-source"`,
      );
    }
    for (const match of computedImports) {
      fail(
        `${shown}:${lineAt(source, match.index)}`,
        'computed import specifier cannot be verified',
      );
    }
  }

  // 4. The application's own crate holds no MindCore edge.
  const manifests = walk(root, (path) => basename(path) === 'Cargo.toml');
  for (const file of manifests) {
    const shown = relative(process.cwd(), file);
    const pkg = cargoPackage(file, cargoPackages, fail);
    if (!pkg) continue;
    // Cargo reports the package in `name` and the local alias in `rename`.
    for (const { name } of pkg.dependencies) {
      if (/^mindcore\b/.test(name)) {
        fail(shown, `${name} is a MindCore dependency; the application's own crate depends on none`);
      }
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
