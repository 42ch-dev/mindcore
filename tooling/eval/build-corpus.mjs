#!/usr/bin/env node
// Builds one evaluation bucket from pinned source checkouts, and re-verifies an existing bucket
// against its manifest (contract: .agents/specs/testing/eval-contract.md §2, §3).
//
// Every real document is read from the source commit, never from a working tree, so a dirty
// checkout changes nothing this script produces. Derived documents come from the §3 rule alone:
// no model call, no network, no clock.

import { createHash } from "node:crypto";
import { execFileSync } from "node:child_process";
import { existsSync, lstatSync, mkdirSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { dirname, join, relative, resolve, sep } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

import {
  BUCKET_COUNTS,
  MANIFEST_FILE,
  readManifest,
  refKey,
  refLabel,
  serializeManifest,
} from "./manifest.mjs";

const CORPORA = {
  specs: ".agents/specs",
  knowledge: ".agents/knowledge",
  adr: ".agents/adr",
  docs: "docs",
};
const AGENT_CORPUS = ["specs", "knowledge", "adr"];

// Every directory a bucket can hold; a rebuild clears these so no document of a previous build
// survives a pinned-set change.
const COLLECTION_DIRS = [...AGENT_CORPUS, "docs", "derived"];

// §2: every source is read at the commit this contract pins, so a checkout that moved on still
// produces the declared corpus. `--commit <repo>=<40-hex>` overrides one pin explicitly.
const PINS = {
  mindcore: "80a8ee3fc330e71016641ed48f8c1ee2d3f38159",
  nexus: "5097e185932afdc52c3127544576690b84069192",
  spoke: "2e1c8d0511f88bfa4dcea91016f1f2173c756162",
};
const PINNED_REPOS = Object.keys(PINS);
// The ref of a document is a property of the pinned sources, not of a bucket, so every build
// lists every pinned repository below every corpus directory.
const PINNED_COLLECTIONS = [...AGENT_CORPUS, "docs"];

// §2: bucket-100 takes mindcore's agent corpus only; bucket-1k takes all three repositories,
// agent corpus and docs/.
const BUCKETS = {
  "bucket-100": { repos: ["mindcore"], collections: AGENT_CORPUS },
  "bucket-1k": { repos: ["mindcore", "nexus", "spoke"], collections: [...AGENT_CORPUS, "docs"] },
};

// Output and sources are resolved against the checkout, not the caller's directory, so the
// guide's commands run the same from anywhere in the tree, worktrees included.
const REPO_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "..", "..");
const DEFAULT_OUT = join(REPO_ROOT, ".mstar", "iterations", "020-eval-corpus", "corpus");
const MAX_BLOB = 1 << 28;

const USAGE = `usage:
  node tooling/eval/build-corpus.mjs --bucket <bucket> [--source <repo>=<path>]... [--commit <repo>=<40 hex>]... [--out <dir>]
  node tooling/eval/build-corpus.mjs --check <bucket-dir> [--source <repo>=<path>]...

buckets:
  bucket-100  mindcore agent corpus (specs, knowledge, adr)      81 real +  19 derived
  bucket-1k   mindcore, nexus, spoke, agent corpus plus docs/   591 real + 409 derived

Pins: mindcore ${PINS.mindcore}
      nexus    ${PINS.nexus}
      spoke    ${PINS.spoke}

Every build and check reads all three pinned repositories, because a document_ref is a property
of the pinned sources: bucket-100 only keeps mindcore's agent corpus, but a collision with nexus
or spoke still decides its refs.
--source defaults to <repo> beside the main checkout.
--commit overrides one pin; the default pin is used otherwise.
--out defaults to .mstar/iterations/020-eval-corpus/corpus in the checkout.
--check exits 0 when the bucket matches its manifest, 1 on drift, and 2 on a usage error, a
missing source, or a pin that the checkout does not contain.`;

class Exit extends Error {
  constructor(code, message) {
    super(message);
    this.code = code;
  }
}

const sha256 = (bytes) => createHash("sha256").update(bytes).digest("hex");
const compareText = (a, b) => (a < b ? -1 : a > b ? 1 : 0);
const byRef = (a, b) => compareText(a.collection, b.collection) || compareText(a.entry_id, b.entry_id);

function git(dir, args, encoding) {
  try {
    return execFileSync("git", args, { cwd: dir, maxBuffer: MAX_BLOB, encoding });
  } catch (error) {
    const detail = String(error.stderr ?? "").trim() || error.message;
    throw new Exit(2, `git ${args.join(" ")} in ${dir}: ${detail}`);
  }
}

function parseArgs(argv) {
  const args = { sources: new Map(), commits: new Map() };
  for (let i = 0; i < argv.length; i += 1) {
    const flag = argv[i];
    const value = () => {
      i += 1;
      if (i >= argv.length) throw new Exit(2, `${flag} needs a value`);
      return argv[i];
    };
    if (flag === "--bucket") args.bucket = value();
    else if (flag === "--out") args.out = value();
    else if (flag === "--check") args.check = value();
    else if (flag === "--source" || flag === "--commit") {
      const [repo, ...rest] = value().split("=");
      if (!repo || rest.length === 0 || rest.join("=") === "") {
        throw new Exit(2, `${flag} expects <repo>=<value>, got ${JSON.stringify(argv[i])}`);
      }
      if (!PINNED_REPOS.includes(repo)) {
        throw new Exit(2, `${flag}: unknown repository ${repo}; expected ${PINNED_REPOS.join(", ")}`);
      }
      (flag === "--source" ? args.sources : args.commits).set(repo, rest.join("="));
    } else if (flag === "--help" || flag === "-h") args.help = true;
    else throw new Exit(2, `unknown argument ${flag}\n${USAGE}`);
  }
  return args;
}

// Sibling checkouts of the main checkout: `--source` wins, and a worktree resolves the same
// parent as the main checkout it was carved from.
function defaultSourceParent() {
  try {
    const common = execFileSync("git", ["rev-parse", "--git-common-dir"], {
      cwd: REPO_ROOT,
      encoding: "utf8",
      stdio: ["ignore", "pipe", "ignore"],
    }).trim();
    return resolve(dirname(resolve(REPO_ROOT, common)), "..");
  } catch {
    return resolve(REPO_ROOT, "..");
  }
}

function sourceDir(dirs, repo) {
  const dir = resolve(dirs.get(repo) ?? join(defaultSourceParent(), repo));
  if (!existsSync(join(dir, ".git"))) {
    throw new Exit(2, `source ${repo} is not a git checkout at ${dir}; pass --source ${repo}=<path>`);
  }
  return dir;
}

/**
 * The pinned source of one repository: the pinned commit, and its origin remote.
 *
 * §2: the commit comes from the contract's pin, never from the checkout's HEAD, so a checkout that
 * moved on still builds the declared corpus. A pin the checkout does not contain is exit 2 rather
 * than a silent fallback to HEAD.
 */
function pinnedSource(dirs, commits, repo, remediation = `fetch it or pass --commit ${repo}=<40 hex>`) {
  const dir = sourceDir(dirs, repo);
  const commit = commits.get(repo) ?? PINS[repo];
  if (!/^[0-9a-f]{40}$/.test(commit)) throw new Exit(2, `${repo}: pin ${commit} is not a 40-hex commit`);
  try {
    git(dir, ["cat-file", "-e", `${commit}^{commit}`], "utf8");
  } catch {
    throw new Exit(2, `${repo}: ${dir} does not contain pinned commit ${commit}; ${remediation}`);
  }
  const remotes = git(dir, ["remote"], "utf8").trim().split("\n");
  if (!remotes.includes("origin")) throw new Exit(2, `${dir}: no origin remote to record for ${repo}`);
  const remote = git(dir, ["remote", "get-url", "origin"], "utf8").trim();
  return { repo, dir, commit, remote };
}

/** Tracked `*.md` files of one repository below the requested corpus directories. */
function listRealDocuments({ repo, dir, commit }, collections, selected) {
  const documents = [];
  for (const collection of collections) {
    const prefix = CORPORA[collection];
    // -z keeps paths raw and NUL-separated, so `core.quotePath` cannot C-quote a non-ASCII
    // name out of `.endsWith(".md")`. The full record also carries the mode, which is how a
    // tracked symbolic link is refused instead of copied (D22).
    const listing = git(dir, ["ls-tree", "-r", "-z", commit, "--", prefix], "utf8");
    for (const record of listing.split("\u0000")) {
      if (record === "") continue;
      const tab = record.indexOf("\t");
      const [mode, type] = record.slice(0, tab).split(" ");
      const path = record.slice(tab + 1);
      if (!path.endsWith(".md")) continue;
      // Only a document the bucket selects is refused; a link the bucket never reads is skipped, so
      // it aborts neither the build nor the check and never enters the collision set (D22).
      if (mode === "120000") {
        if (selected.includes(collection)) {
          throw new Exit(2, `${repo}: ${path} is a tracked symbolic link, refusing to copy it`);
        }
        continue;
      }
      if (type !== "blob") continue;
      documents.push({ repo, collection, path, entry_id: path.slice(prefix.length + 1, -3) });
    }
  }
  return documents;
}

/**
 * §2: when the pinned sources would produce the same `(collection, entry_id)` more than once, each
 * occurrence's `entry_id` becomes `<repo>/<entry_id>`; the corpus index files always take it.
 *
 * The caller hands in every pinned source's documents, not one bucket's: a collision is a property
 * of the pinned set, so the same document carries the same ref in every bucket.
 */
export function disambiguate(documents) {
  const counts = new Map();
  for (const doc of documents) {
    const key = `${doc.collection}/${doc.entry_id}`;
    counts.set(key, (counts.get(key) ?? 0) + 1);
  }
  for (const doc of documents) {
    const isIndex = doc.entry_id === "README" && AGENT_CORPUS.includes(doc.collection);
    if (isIndex || counts.get(`${doc.collection}/${doc.entry_id}`) > 1) {
      doc.entry_id = `${doc.repo}/${doc.entry_id}`;
    }
  }
  const seen = new Set();
  for (const doc of documents) {
    const key = `${doc.collection}/${doc.entry_id}`;
    if (seen.has(key)) throw new Exit(2, `${doc.repo}: ${key} collides with another document`);
    seen.add(key);
  }
}

/** Blocks of a document, split on blank (empty or whitespace-only) lines. */
export function splitBlocks(text) {
  const blocks = [];
  let current = [];
  for (const line of text.split("\n")) {
    if (line.trim() === "") {
      if (current.length > 0) {
        blocks.push(current.join("\n"));
        current = [];
      }
    } else {
      current.push(line);
    }
  }
  if (current.length > 0) blocks.push(current.join("\n"));
  return blocks;
}

/**
 * §3 step 2: `R`, the real documents that carry at least one block. A zero-block document stays a
 * real document of the bucket but can never contribute, so it is not a candidate. The pool is a
 * property of the bucket, so a build computes it once and hands it to every derived document.
 */
export function derivationPool(real) {
  return real.filter((doc) => /\S/.test(doc.text));
}

/**
 * §3: one derived document, a pure function of the bucket's eligible pool and `n`.
 *
 * A one-block source contributes that whole block: §3 step 3 rounds the half up, and the
 * "No whole real document" promise still holds because the second contribution is always
 * present, so the result is never byte-equal to a real document. The contract states this
 * explicitly; the pool rule is not narrowed here.
 */
export function deriveDocument(bucket, n, pool) {
  const entryId = `d-${String(n).padStart(4, "0")}`;
  const h = createHash("sha256").update(`derive/v1|${bucket}|${n}`).digest();
  const m = pool.length;
  if (m < 2) throw new Exit(2, `${bucket}: derivation needs at least two real documents with a block, found ${m}`);
  const i = h.readUInt32BE(0) % m;
  let j = h.readUInt32BE(4) % (m - 1);
  if (j >= i) j += 1;

  const left = splitBlocks(pool[i].text);
  const right = splitBlocks(pool[j].text);
  const head = left.slice(0, Math.ceil(left.length / 2));
  const tail = right.slice(Math.max(0, right.length - Math.max(1, Math.floor(right.length / 2))));
  const from = [pool[i], pool[j]].map((doc) => ({ collection: doc.collection, entry_id: doc.entry_id }));

  const text =
    `<!-- derived ${entryId} from ${refLabel(from[0])} + ${refLabel(from[1])} -->\n\n` +
    `${head.join("\n\n")}\n\n${tail.join("\n\n")}\n`;
  const bytes = Buffer.from(text, "utf8");
  return {
    document_ref: { collection: "derived", entry_id: entryId },
    kind: "derived",
    repo: null,
    path: `derived/${entryId}.md`,
    digest: sha256(bytes),
    derived_from: from,
    bytes,
  };
}

/**
 * Every document of the pinned sources: each pinned repository below every corpus directory.
 * Disambiguation runs over this whole set, so a ref does not depend on which bucket selects it.
 * A tracked link outside the bucket's selection is skipped rather than listed, so it cannot block
 * a bucket that never reads it.
 */
function pinnedDocuments(sources, bucket) {
  const definition = BUCKETS[bucket];
  const documents = [];
  for (const repo of PINNED_REPOS) {
    const source = sources.get(repo);
    if (!source) throw new Exit(2, `missing source ${repo}: pass --source ${repo}=<path>`);
    const selected = definition.repos.includes(repo) ? definition.collections : [];
    for (const doc of listRealDocuments(source, PINNED_COLLECTIONS, selected)) documents.push(doc);
  }
  disambiguate(documents);
  return documents;
}

/** The manifest documents of one bucket, read at the pinned commits. */
function buildDocuments(bucket, sources) {
  const definition = BUCKETS[bucket];
  const real = pinnedDocuments(sources, bucket).filter(
    (doc) => definition.repos.includes(doc.repo) && definition.collections.includes(doc.collection),
  );

  for (const doc of real) {
    const source = sources.get(doc.repo);
    doc.bytes = git(source.dir, ["cat-file", "blob", `${source.commit}:${doc.path}`]);
    doc.digest = sha256(doc.bytes);
    doc.text = doc.bytes.toString("utf8");
  }
  real.sort(byRef);

  const documents = real.map((doc) => ({
    document_ref: { collection: doc.collection, entry_id: doc.entry_id },
    kind: "real",
    repo: doc.repo,
    path: doc.path,
    digest: doc.digest,
    derived_from: [],
    bytes: doc.bytes,
  }));
  const pool = derivationPool(real);
  for (let n = 1; n <= BUCKET_COUNTS[bucket].derived; n += 1) {
    documents.push(deriveDocument(bucket, n, pool));
  }
  return documents;
}

function buildBucket(bucket, dirs, commits, outRoot) {
  // Every pinned repository is read, not only the bucket's: the ref set is a property of the
  // pinned sources, so a bucket needs the others' documents to disambiguate its own.
  const sources = new Map();
  for (const repo of PINNED_REPOS) sources.set(repo, pinnedSource(dirs, commits, repo));

  const documents = buildDocuments(bucket, sources);
  const counts = BUCKET_COUNTS[bucket];
  const real = documents.filter((doc) => doc.kind === "real").length;
  if (real !== counts.real) {
    throw new Exit(2, `${bucket}: ${real} real documents at the pinned commits, the contract declares ${counts.real}`);
  }

  const bucketDir = join(outRoot, bucket);
  // D22: the manifest is a bucket-owned regular file like every document, and the guard runs
  // before the first write so a linked manifest refuses the build instead of redirecting it.
  const manifestFile = join(bucketDir, MANIFEST_FILE);
  const manifestLink = linkedComponent(bucketDir, manifestFile);
  if (manifestLink !== null) {
    throw new Exit(2, `${manifestLink} is a symbolic link; refusing to write outside the bucket`);
  }
  // A rebuild reproduces the bucket, so the collection trees of a previous build are cleared
  // first: a pinned-set change otherwise leaves a stale document that `--check` reports as
  // drift the builder itself caused. Only known collection directories are removed, and a
  // linked one refuses the build rather than being followed.
  for (const collection of COLLECTION_DIRS) {
    const dir = join(bucketDir, collection);
    let stat;
    try {
      stat = lstatSync(dir);
    } catch {
      continue; // not built yet
    }
    if (stat.isSymbolicLink()) {
      throw new Exit(2, `${dir} is a symbolic link; refusing to write outside the bucket`);
    }
    rmSync(dir, { recursive: true, force: true });
  }
  for (const doc of documents) {
    const file = join(bucketDir, doc.document_ref.collection, `${doc.document_ref.entry_id}.md`);
    const link = linkedComponent(bucketDir, file);
    if (link !== null) throw new Exit(2, `${link} is a symbolic link; refusing to write outside the bucket`);
    mkdirSync(dirname(file), { recursive: true });
    writeFileSync(file, doc.bytes);
  }
  writeFileSync(
    manifestFile,
    serializeManifest({
      bucket,
      sources: [...sources.values()].map(({ repo, remote, commit }) => ({ repo, remote, commit })),
      counts,
      documents,
    }),
  );
  console.log(`${bucket}: ${counts.real} real + ${counts.derived} derived = ${counts.total} documents in ${bucketDir}`);
  return 0;
}

function listMarkdown(dir) {
  let entries;
  try {
    entries = readdirSync(dir, { recursive: true, withFileTypes: true });
  } catch (error) {
    if (error.code === "ENOENT") throw new Exit(2, `${dir} does not exist`);
    throw error;
  }
  // Symbolic links are kept in the inventory so `--check` can name them instead of ignoring
  // them; a directory entry is not a document.
  return entries.filter((entry) => !entry.isDirectory() && entry.name.endsWith(".md"));
}

// Manifest paths are POSIX, and `join` output follows `sep`; every split or comparison below
// reads a path in the manifest form, so the conversion happens once, here.
export const toPosix = (path) => path.split(sep).join("/");

/** D22: the first path component of `file` below `bucketDir` that is a symbolic link, if any. */
function linkedComponent(bucketDir, file) {
  let at = bucketDir;
  for (const part of ["", ...relative(bucketDir, file).split(sep).filter(Boolean)]) {
    at = part === "" ? bucketDir : join(at, part);
    let stat;
    try {
      stat = lstatSync(at);
    } catch {
      return null; // not created yet, so nothing below it can be a link
    }
    if (stat.isSymbolicLink()) return at;
  }
  return null;
}

function checkBucket(bucketDir, dirs) {
  const manifest = readManifest(bucketDir);
  const drift = [];

  // B4: `--check` certifies one complete bucket, so the manifest must both declare that bucket's
  // fixed profile and agree with the tree it is certifying. The parser already refuses a manifest
  // whose counts disagree with its own document list (exit 2); these guards cover what it cannot
  // see — a self-consistent partial manifest is legal for the validator, never as a bucket.
  const declared = BUCKET_COUNTS[manifest.bucket];
  const counts = manifest.counts;
  if (counts.real !== declared.real || counts.derived !== declared.derived || counts.total !== declared.total) {
    drift.push(
      `${manifest.bucket}: counts {real: ${counts.real}, derived: ${counts.derived}, total: ${counts.total}} ` +
        `are not the declared {real: ${declared.real}, derived: ${declared.derived}, total: ${declared.total}}`,
    );
  }
  // A manifest the builder would never write must not certify: both buckets are built from the
  // whole pinned source set, because a document's ref is decided by collisions across it. Such a
  // manifest is not a bucket, so there is nothing to rebuild against; report and stop.
  const declaredRepos = [...PINNED_REPOS].sort().join(", ");
  const manifestRepos = manifest.sources.map((source) => source.repo).sort().join(", ");
  if (manifestRepos !== declaredRepos) {
    for (const line of drift) console.error(line);
    console.error(`${manifest.bucket}: sources are ${manifestRepos}, the pinned source set is ${declaredRepos}`);
    return 1;
  }
  const inventory = listMarkdown(bucketDir);
  const onDisk = { real: 0, derived: 0 };
  for (const entry of inventory) {
    const rel = toPosix(join(entry.parentPath, entry.name).slice(bucketDir.length + 1));
    if (rel.split("/")[0] === "derived") onDisk.derived += 1;
    else onDisk.real += 1;
  }
  if (onDisk.real !== counts.real || onDisk.derived !== counts.derived) {
    drift.push(
      `${manifest.bucket}: the bucket holds ${onDisk.real} real + ${onDisk.derived} derived files, ` +
        `the manifest counts ${counts.real} real + ${counts.derived} derived`,
    );
  }

  // §2: `--check` reads the commits the manifest records, and refuses (exit 2) a checkout that does
  // not contain one — the bucket's own manifest decides, so an explicit build pin stays checkable.
  // A source the manifest omits is still resolved (at the contract pin) so the omitted-source line
  // above is drift the run reports rather than an unbuildable checkout it aborts on.
  const recorded = new Map(manifest.sources.map((source) => [source.repo, source.commit]));
  // `--check` refuses `--commit`, so its remediation names only the fetch.
  const sources = new Map();
  for (const repo of PINNED_REPOS) sources.set(repo, pinnedSource(dirs, recorded, repo, "fetch it"));

  const expected = new Map(buildDocuments(manifest.bucket, sources).map((doc) => [refKey(doc.document_ref), doc]));
  for (const doc of manifest.documents) {
    const ref = doc.document_ref;
    const label = refLabel(ref);
    const built = expected.get(refKey(ref));
    if (!built) {
      drift.push(`${label}: in the manifest but not produced at the recorded commit`);
      continue;
    }
    expected.delete(refKey(ref));
    // §2 provenance: a manifest that names another repo, path, kind or digest than the pinned
    // commit yields must not certify; each differing field is named.
    for (const field of ["repo", "path", "kind"]) {
      if (built[field] !== doc[field]) {
        drift.push(
          `${label}: ${field} is ${JSON.stringify(built[field])}, the manifest says ${JSON.stringify(doc[field])}`,
        );
      }
    }
    if (built.digest !== doc.digest) drift.push(`${label}: bytes differ from the recorded commit`);
    if (built.derived_from.map(refKey).join("\n") !== doc.derived_from.map(refKey).join("\n")) {
      drift.push(`${label}: derived_from differs from the recorded commit`);
    }
    // D22: a link is not the bucket's own materialized document; hashing through it would
    // certify whatever it points at.
    const link = linkedComponent(bucketDir, join(bucketDir, ref.collection, `${ref.entry_id}.md`));
    if (link !== null) {
      drift.push(`${label}: ${relative(bucketDir, link)} is a symbolic link, not a bucket document`);
      continue;
    }
    let bytes;
    try {
      bytes = readFileSync(join(bucketDir, ref.collection, `${ref.entry_id}.md`));
    } catch {
      drift.push(`${label}: bucket file is missing`);
      continue;
    }
    if (sha256(bytes) !== doc.digest) drift.push(`${label}: bucket file differs from its manifest digest`);
  }
  for (const doc of expected.values()) {
    drift.push(`${refLabel(doc.document_ref)}: produced at the recorded commit but not in the manifest`);
  }
  for (const entry of inventory) {
    const rel = toPosix(join(entry.parentPath, entry.name).slice(bucketDir.length + 1));
    const ref = { collection: rel.split("/")[0], entry_id: rel.slice(rel.indexOf("/") + 1, -3) };
    // A link the manifest lists is already named by the loop above; only an unlisted one is new.
    if (entry.isSymbolicLink()) {
      if (!manifest.index.has(refKey(ref))) drift.push(`${rel}: bucket file is a symbolic link and not in the manifest`);
      continue;
    }
    if (!manifest.index.has(refKey(ref))) drift.push(`${rel}: bucket file is not in the manifest`);
  }

  if (drift.length > 0) {
    for (const line of drift) console.error(line);
    return 1;
  }
  console.log(`ok: ${manifest.bucket} ${manifest.documents.length} documents`);
  return 0;
}

// `main` is importable so the derivation rule and the drift check can be exercised directly;
// the CLI entry runs only when this file is the process entry point.
export function main(argv) {
  const args = parseArgs(argv);
  if (args.help) {
    console.log(USAGE);
    return 0;
  }
  const dirs = new Map([...args.sources].map(([repo, dir]) => [repo, dir]));
  const commits = new Map([...args.commits]);

  if (args.check !== undefined) {
    if (args.bucket !== undefined || args.out !== undefined) {
      throw new Exit(2, `--check takes a bucket directory, sources and nothing else\n${USAGE}`);
    }
    if (commits.size > 0) {
      throw new Exit(2, `--check reads the commits in the bucket's manifest; drop --commit\n${USAGE}`);
    }
    return checkBucket(resolve(args.check), dirs);
  }
  if (args.bucket === undefined) throw new Exit(2, `pass --bucket <bucket> or --check <bucket-dir>\n${USAGE}`);
  if (!Object.hasOwn(BUCKETS, args.bucket)) {
    throw new Exit(2, `unknown bucket ${args.bucket}; expected ${Object.keys(BUCKETS).join(", ")}`);
  }
  return buildBucket(args.bucket, dirs, commits, resolve(args.out ?? DEFAULT_OUT));
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  try {
    process.exitCode = main(process.argv.slice(2));
  } catch (error) {
    console.error(`error: ${error.message}`);
    process.exitCode = error instanceof Exit ? error.code : 2;
  }
}
