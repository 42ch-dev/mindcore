// Shape of one bucket manifest (contract: .agents/specs/testing/eval-contract.md §2). The builder
// writes through this module and the validator reads through it, so a shape change has one
// home. Serialization fixes key order, array order and the trailing newline; that is what
// makes two builds of one bucket byte-identical (AC1).

import { closeSync, constants, fstatSync, lstatSync, openSync, readFileSync } from "node:fs";
import { join } from "node:path";

export const MANIFEST_FILE = "manifest.json";
export const SCHEMA_VERSION = 1;
export const DIGEST_ALGORITHM = "sha256";

// The declared sizes of §2. A build whose real-document count differs from its row is
// refused rather than written.
export const BUCKET_COUNTS = {
  "bucket-100": { real: 81, derived: 19, total: 100 },
  "bucket-1k": { real: 591, derived: 409, total: 1000 },
};

export class ManifestError extends Error {
  constructor(message) {
    super(message);
    this.name = "ManifestError";
  }
}

const COMMIT = /^[0-9a-f]{40}$/;
const DIGEST = /^[0-9a-f]{64}$/;
const DERIVED_ID = /^d-\d{4}$/;
const ENTRY_KEYS = ["document_ref", "kind", "repo", "path", "digest", "derived_from"];
const REF_KEYS = ["collection", "entry_id"];
// D21: `derived` is reserved, so a real document lives in one of the four corpus collections.
const REAL_COLLECTIONS = ["specs", "knowledge", "adr", "docs"];

const compareText = (a, b) => (a < b ? -1 : a > b ? 1 : 0);
const compareDocuments = (a, b) =>
  compareText(a.document_ref.collection, b.document_ref.collection) ||
  compareText(a.document_ref.entry_id, b.document_ref.entry_id);

/** Index key for one `document_ref`; two refs are equal exactly when their keys are. */
export const refKey = (ref) => `${ref.collection}\u0000${ref.entry_id}`;

/** `collection/entry_id`, the form a person reads in a report or an error. */
export const refLabel = (ref) => `${ref.collection}/${ref.entry_id}`;

function assertKeys(value, keys, at, fail) {
  if (typeof value !== "object" || value === null || Array.isArray(value)) fail(`${at} is not an object`);
  const present = Object.keys(value);
  const missing = keys.filter((key) => !present.includes(key));
  const extra = present.filter((key) => !keys.includes(key));
  if (missing.length > 0) fail(`${at} is missing ${missing.join(", ")}`);
  if (extra.length > 0) fail(`${at} has unexpected ${extra.join(", ")}`);
}

function assertRef(ref, at, fail) {
  assertKeys(ref, REF_KEYS, at, fail);
  for (const field of REF_KEYS) {
    if (typeof ref[field] !== "string" || ref[field] === "") fail(`${at}.${field} is not a non-empty string`);
  }
}

/**
 * Serialize a manifest in the §2 shape: fixed key order, documents sorted by
 * `(collection, entry_id)`, sources sorted by `repo`, two-space indent, one trailing LF.
 */
export function serializeManifest(manifest) {
  const documents = [...manifest.documents].sort(compareDocuments).map((doc) => ({
    document_ref: { collection: doc.document_ref.collection, entry_id: doc.document_ref.entry_id },
    kind: doc.kind,
    repo: doc.repo,
    path: doc.path,
    digest: doc.digest,
    derived_from: doc.derived_from.map((ref) => ({ collection: ref.collection, entry_id: ref.entry_id })),
  }));
  const sources = [...manifest.sources]
    .sort((a, b) => compareText(a.repo, b.repo))
    .map((source) => ({ repo: source.repo, remote: source.remote, commit: source.commit }));
  const body = {
    schema_version: SCHEMA_VERSION,
    bucket: manifest.bucket,
    digest_algorithm: DIGEST_ALGORITHM,
    sources,
    counts: {
      real: manifest.counts.real,
      derived: manifest.counts.derived,
      total: manifest.counts.total,
    },
    documents,
  };
  return `${JSON.stringify(body, null, 2)}\n`;
}

/**
 * Parse and validate one manifest. Returns the fields plus `index`, a Map from `refKey` to
 * document, which is how a consumer answers "does this ref exist, and is it derived".
 */
export function parseManifest(text, where = MANIFEST_FILE) {
  const fail = (message) => {
    throw new ManifestError(`${where}: ${message}`);
  };

  let data;
  try {
    data = JSON.parse(text);
  } catch (error) {
    fail(`is not valid JSON (${error.message})`);
  }
  if (typeof data !== "object" || data === null || Array.isArray(data)) fail("is not a JSON object");
  if (data.schema_version !== SCHEMA_VERSION) {
    fail(`schema_version is ${JSON.stringify(data.schema_version)}, expected ${SCHEMA_VERSION}`);
  }
  if (data.digest_algorithm !== DIGEST_ALGORITHM) {
    fail(`digest_algorithm is ${JSON.stringify(data.digest_algorithm)}, expected ${DIGEST_ALGORITHM}`);
  }
  if (!Object.hasOwn(BUCKET_COUNTS, data.bucket)) {
    fail(`bucket is ${JSON.stringify(data.bucket)}, expected one of ${Object.keys(BUCKET_COUNTS).join(", ")}`);
  }

  if (!Array.isArray(data.sources) || data.sources.length === 0) fail("sources is not a non-empty array");
  const repos = new Set();
  data.sources.forEach((source, i) => {
    const at = `sources[${i}]`;
    assertKeys(source, ["repo", "remote", "commit"], at, fail);
    if (typeof source.repo !== "string" || source.repo === "") fail(`${at}.repo is not a non-empty string`);
    if (repos.has(source.repo)) fail(`${at}.repo ${source.repo} is listed twice`);
    repos.add(source.repo);
    if (typeof source.remote !== "string" || source.remote === "") fail(`${at}.remote is not a non-empty string`);
    if (!COMMIT.test(source.commit)) fail(`${at}.commit is not a 40-hex object name`);
  });

  if (typeof data.counts !== "object" || data.counts === null) fail("counts is not an object");
  assertKeys(data.counts, ["real", "derived", "total"], "counts", fail);
  for (const field of ["real", "derived", "total"]) {
    if (!Number.isInteger(data.counts[field]) || data.counts[field] < 0) {
      fail(`counts.${field} is not a non-negative integer`);
    }
  }

  if (!Array.isArray(data.documents)) fail("documents is not an array");
  const index = new Map();
  data.documents.forEach((doc, i) => {
    const at = `documents[${i}]`;
    assertKeys(doc, ENTRY_KEYS, at, fail);
    assertRef(doc.document_ref, `${at}.document_ref`, fail);
    const key = refKey(doc.document_ref);
    if (index.has(key)) fail(`${at}.document_ref ${refLabel(doc.document_ref)} appears twice`);
    if (typeof doc.digest !== "string" || !DIGEST.test(doc.digest)) {
      fail(`${at}.digest is not a lowercase 64-hex sha256`);
    }
    if (doc.kind === "real") {
      // D21: the reserved collection and the kind must agree, or the validator would accept a
      // derived document as a real answer.
      if (!REAL_COLLECTIONS.includes(doc.document_ref.collection)) {
        fail(
          `${at}.document_ref.collection is ${JSON.stringify(doc.document_ref.collection)}, ` +
            `expected one of ${REAL_COLLECTIONS.join(", ")} for a real document`,
        );
      }
      if (typeof doc.repo !== "string" || !repos.has(doc.repo)) fail(`${at}.repo is not one of the manifest sources`);
      if (typeof doc.path !== "string" || doc.path === "") fail(`${at}.path is not a non-empty string`);
      if (!Array.isArray(doc.derived_from) || doc.derived_from.length !== 0) {
        fail(`${at}.derived_from is not empty for a real document`);
      }
    } else if (doc.kind === "derived") {
      if (doc.repo !== null) fail(`${at}.repo is not null for a derived document`);
      if (doc.document_ref.collection !== "derived") fail(`${at}.document_ref.collection is not derived`);
      if (!DERIVED_ID.test(doc.document_ref.entry_id)) fail(`${at}.document_ref.entry_id is not d-NNNN`);
      if (doc.path !== `derived/${doc.document_ref.entry_id}.md`) fail(`${at}.path is not derived/<entry_id>.md`);
      if (!Array.isArray(doc.derived_from) || doc.derived_from.length !== 2) {
        fail(`${at}.derived_from does not name exactly two documents`);
      }
      doc.derived_from.forEach((ref, k) => assertRef(ref, `${at}.derived_from[${k}]`, fail));
    } else {
      fail(`${at}.kind is ${JSON.stringify(doc.kind)}, expected real or derived`);
    }
    index.set(key, doc);
  });

  // A derived document names two real documents of this bucket, and only real ones.
  data.documents.forEach((doc, i) => {
    if (doc.kind !== "derived") return;
    for (const ref of doc.derived_from) {
      const source = index.get(refKey(ref));
      if (!source || source.kind !== "real") {
        fail(`documents[${i}].derived_from names ${refLabel(ref)}, which is not a real document of this bucket`);
      }
    }
  });

  const real = data.documents.filter((doc) => doc.kind === "real").length;
  const derived = data.documents.length - real;
  const counts = data.counts;
  if (counts.real !== real || counts.derived !== derived || counts.total !== data.documents.length) {
    fail(
      `counts {real: ${counts.real}, derived: ${counts.derived}, total: ${counts.total}} disagrees with ` +
        `the ${data.documents.length} documents (${real} real, ${derived} derived)`,
    );
  }

  return {
    schema_version: SCHEMA_VERSION,
    bucket: data.bucket,
    digest_algorithm: DIGEST_ALGORITHM,
    sources: data.sources,
    counts,
    documents: data.documents,
    index,
  };
}

/**
 * Read and validate `<bucketDir>/manifest.json`. `noFollow` is the O_NOFOLLOW bit the open uses;
 * a host without the constant passes 0 and the lstat/fstat pair still refuses a link.
 */
export function readManifest(bucketDir, noFollow = constants.O_NOFOLLOW ?? 0) {
  const file = join(bucketDir, MANIFEST_FILE);
  let fd;
  let text;
  try {
    // D22: the manifest is a bucket-owned regular file. Linking would certify whatever the link
    // points at, so the refusal cannot rest on O_NOFOLLOW existing: lstat names the link, and
    // fstat confirms the descriptor being read is the same regular file lstat saw.
    const before = lstatSync(file);
    if (before.isSymbolicLink()) throw new ManifestError(`${file}: is a symbolic link, not a bucket file`);
    fd = openSync(file, constants.O_RDONLY | noFollow);
    const opened = fstatSync(fd);
    if (!opened.isFile()) throw new ManifestError(`${file}: is not a regular file`);
    if (opened.dev !== before.dev || opened.ino !== before.ino) {
      throw new ManifestError(`${file}: is a symbolic link, not a bucket file`);
    }
    text = readFileSync(fd, "utf8");
  } catch (error) {
    if (error instanceof ManifestError) throw error;
    if (error.code === "ELOOP") throw new ManifestError(`${file}: is a symbolic link, not a bucket file`);
    throw new ManifestError(`${file}: ${error.code === "ENOENT" ? "not found" : error.message}`);
  } finally {
    if (fd !== undefined) closeSync(fd);
  }
  return parseManifest(text, file);
}
