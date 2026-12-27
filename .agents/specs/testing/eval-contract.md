# Testing: evaluation contract

## Scope

The measurement instrument of the knowledge evaluation: two corpus buckets and their manifests, the
rule that derives documents, the question schema, the validator rules, the four metric formulas with
the status-quo baseline, and the audit record. Buckets and question sets are instances of this page;
nothing here runs a retrieval.

Covered: `bucket-100`, `bucket-1k`, `manifest.json`, derived documents, the question file format,
`validate-questions.mjs`, Document Recall@5, MRR@10, Section Recall@10, cost per accepted task,
the status-quo baseline, and the audit record.

Not covered: the search, get and hydration signatures, the runner, any index or vector channel, the
`bucket-10k` bucket, the full 400-question set, real Mind export labelling, and the parameters of
the low-noise setting.

### Boundary with the read path

This contract is the data side of the evaluation and stops there.

It requires two things from the read path, and names nothing else about it:

- Every search hit carries `document_ref {collection, entry_id}` and a section id, the shape
  `DocumentRef` / `SectionHandle` in `crates/mindcore-spi/src/knowledge/mod.rs` already define.
  Section Recall and the cost metric read only these fields.
- Every call is observable as tokens, tool calls and wall time, because cost per accepted task is
  measured per question in the same run as the baseline.

It defines none of the following: the order or scores a search returns, the low-noise
configuration, the candidate set, or a future `document_ref` shape. If the read path changes
`document_ref`, only `schema_version` and the `answer_documents` item shape move; the corpus, the
derivation rule and every formula in the metrics table stay as they are.

## Current state

### Buckets and manifest

Two buckets exist, at fixed sizes.

| Bucket | Real | Derived | Total | Source repositories | Role |
|---|---|---|---|---|---|
| `bucket-100` | 81 | 19 | 100 | mindcore (agent corpus only) | smoke only |
| `bucket-1k` | 591 | 409 | 1 000 | mindcore, nexus, spoke | primary measurement |

Real documents per repository, counted as tracked `*.md` files at the pinned commits:

| Repository | Pinned commit |
|---|---|
| mindcore | `80a8ee3fc330e71016641ed48f8c1ee2d3f38159` |
| nexus | `5097e185932afdc52c3127544576690b84069192` |
| spoke | `2e1c8d0511f88bfa4dcea91016f1f2173c756162` |

The rows sum to `bucket-1k`. `bucket-100` takes the mindcore row's `specs`, `knowledge` and `adr`
cells only (81) and none of the `docs/` pages:

| Repository | `specs` | `knowledge` | `adr` | `docs` | Total |
|---|---|---|---|---|---|
| mindcore | 14 | 23 | 44 | 8 | 89 |
| nexus | 0 | 185 | 95 | 68 | 348 |
| spoke | 25 | 56 | 15 | 58 | 154 |
| | 39 | 264 | 154 | 134 | 591 |

#### Real documents

A real document is a tracked `*.md` file at the pinned commit under `.agents/specs/`,
`.agents/knowledge`, `.agents/adr` (the agent corpus) or `docs/`. Any other tracked file in those
trees (`.gitkeep`, `docs/assets/*`) is not a document and is not counted.

Path resolution for a source document and for a bucket file refuses symbolic links: a symlink in a
selected document is a build error, exit 2, never copied and never hashed through. A symlink in a
non-selected repository or collection is skipped, and never enters the collision set.

Its `document_ref` is two strings and nothing else:

- `collection` is the corpus directory name: `specs`, `knowledge`, `adr` or `docs`.
- `entry_id` is the repository-relative path below that directory without the `.md` suffix,
  `/`-separated. `.agents/specs/architecture/facade.md` is `{specs, architecture/facade}`;
  an illustrative path such as `docs/specs/cli/overview.md` in an external corpus (for example,
  `spoke`) maps to `{docs, specs/cli/overview}`.

When two source repositories would produce the same `(collection, entry_id)`, each one's `entry_id`
becomes `<repo>/<entry_id>`. The rule is a property of the pinned sources, not of a bucket, so a
document has the same `document_ref` in every bucket. Today it applies to the three corpus index
files that more than one repository carries — `specs/README`, `knowledge/README`, `adr/README`,
six files in all — and nothing else. A pair that still collides after the prefix is a build error,
exit 2 — never a merge, never a silent drop; today no such pair exists.

#### Derived documents

A derived document has `collection` `derived` and `entry_id` `d-NNNN` (four digits, numbered from
`d-0001` inside its bucket). The derivation rule below fixes how its bytes are produced. `derived`
is not one of the four real collections, so a derived `document_ref` can never equal a real one;
that is a property of the names, not a check the builder performs afterwards.

#### Bucket layout

`--out` is the output root, resolved against the checkout. It defaults inside the repository's
git-ignored harness directory, so a bucket is never tracked. Each bucket is one directory:

```text
<out>/bucket-100/manifest.json
<out>/bucket-100/<collection>/<entry_id>.md
<out>/bucket-1k/manifest.json
<out>/bucket-1k/<collection>/<entry_id>.md
```

A real document's file is the byte-exact blob at the pinned commit. A derived document's file is
the output of the derivation rule.

#### Manifest shape

One `manifest.json` per bucket. UTF-8 JSON, two-space indentation, keys in the order shown,
`documents` sorted by `collection` then `entry_id` in UTF-16 code-unit order (the shared comparator
compares the two strings directly), `sources` sorted by `repo`, one trailing newline. Two builds
from sources pinned at the same commits that spell the same `origin` URL produce byte-identical
files.

```json
{
  "schema_version": 1,
  "bucket": "bucket-1k",
  "digest_algorithm": "sha256",
  "sources": [
    { "repo": "mindcore", "remote": "https://github.com/42ch-dev/mindcore.git", "commit": "<40 hex>" },
    { "repo": "nexus", "remote": "https://github.com/42ch-dev/nexus.git", "commit": "<40 hex>" },
    { "repo": "spoke", "remote": "https://github.com/42ch-dev/spoke.git", "commit": "<40 hex>" }
  ],
  "counts": { "real": 591, "derived": 409, "total": 1000 },
  "documents": [
    {
      "document_ref": { "collection": "specs", "entry_id": "architecture/facade" },
      "kind": "real",
      "repo": "mindcore",
      "path": ".agents/specs/architecture/facade.md",
      "digest": "<64 hex>",
      "derived_from": []
    },
    {
      "document_ref": { "collection": "derived", "entry_id": "d-0001" },
      "kind": "derived",
      "repo": null,
      "path": "derived/d-0001.md",
      "digest": "<64 hex>",
      "derived_from": [
        { "collection": "specs", "entry_id": "architecture/facade" },
        { "collection": "knowledge", "entry_id": "architecture-patterns/adapter-injection-orchestration" }
      ]
    }
  ]
}
```

- `commit` is the full 40-hex object name the sources were read at.
- `remote` is the `origin` URL recorded from the checkout the bucket was built from. It is
  provenance, not identity: the same commit reached over SSH and over HTTPS records two different
  strings, so neither a rebuild comparison nor `--check` reads it. Commit and digest decide whether
  two builds are the same corpus.
- `digest` is the lowercase hex SHA-256 of the file bytes as written into the bucket.
- `kind` is `real` or `derived`. A real document has `repo` and `path` set and an empty
  `derived_from`; a derived document has `repo` `null`, `path` `derived/<entry_id>.md` and exactly
  two `derived_from` refs, both real. An entry is legal only when `collection` is `derived` if and
  only if `kind` is `derived`; a `real` entry under `derived` is a malformed manifest, exit 2, not
  a question defect.
- `counts` equals the number of `documents` entries of each kind; the builder refuses to write a
  manifest whose counts differ from the table above.

Every document in a bucket is therefore traceable to its source repository, commit and digest, and
a derived one to the two real documents it was made from.

#### Build, rebuild and drift check

```sh
node tooling/eval/build-corpus.mjs --bucket bucket-1k \
  --source mindcore=../mindcore --source nexus=../nexus --source spoke=../spoke --out <dir>
node tooling/eval/build-corpus.mjs --bucket bucket-100 --out <dir>
node tooling/eval/build-corpus.mjs --check <dir>/bucket-1k
```

- Every source is read at its pinned commit from the table above, never at its checkout's `HEAD`, so
  a checkout that moved on still builds the declared counts. `--commit <repo>=<40 hex>` overrides one
  pin for an ad-hoc corpus; a pin the checkout does not contain is exit 2, never a silent fallback to
  `HEAD`. `--check` reads the commits its manifest records and refuses `--commit`.
- Every build and every `--check` resolves all three pinned repositories, not only the bucket's: a
  `document_ref` is a property of the pinned sources, so a collision with a repository the bucket
  does not select still decides a ref inside it. `bucket-100` selects mindcore's agent corpus only
  (`.agents/specs`, `.agents/knowledge`, `.agents/adr`); `bucket-1k` selects all three
  repositories, agent corpus and `docs/`. A missing source, or a `--check` run against a checkout
  that does not contain the commit its manifest records, is exit 2.
- The builder enumerates tracked paths with `git ls-tree` and reads each blob with
  `git cat-file blob <commit>:<path>`, the byte-preserving read: no text conversion is applied. It
  never reads a working-tree file and makes no network call, so a dirty working tree changes nothing
  it produces.
- Rebuild: run the build twice into two empty directories from checkouts at the recorded commits,
  then `cmp` the two directory trees and compare the two `manifest.json` files — `cmp` them
  directly when both checkouts spell the same `origin` URL, otherwise every field but
  `sources[].remote`.
- `--check` (drift): re-read the manifest, recompute every digest from the recorded commits, and
  exit 1 listing each document whose bytes, set or `document_ref` changed; exit 0 prints
  `ok: <bucket> <total> documents`.
- Shared code: `tooling/eval/manifest.mjs` parses, validates and indexes a manifest. The builder and
  the validator both import it; a manifest shape change edits this page first, then that module.

### Derivation rule

A derived document is a pure function of its bucket's real documents and its number `n`. Nothing
else enters: no model call, no network, no clock, no random source. The same real documents and
the same `n` give the same bytes on every machine.

1. `h = SHA-256(UTF-8("derive/v1|" + bucket + "|" + n))`, 32 bytes. `u32(h, k)` is the big-endian
   unsigned 32-bit integer at byte offset `k`. `n` is written as its decimal integer with no
   zero padding (`1`, not `0001`): the `d-NNNN` spelling is the `entry_id` format, not the hash
   input. The manifest example above is illustrative, not a golden vector.
2. `R` is the bucket's real documents that carry at least one block, sorted by
   `(collection, entry_id)` in the manifest order, `m = |R|`. A file that is empty or whitespace
   only stays a real document of its bucket but is never a derivation source: a contributor that
   offers no block would break the "second contribution is always present" promise below. Fewer
   than two candidates is a build error, exit 2.
   `i = u32(h, 0) mod m`; `j = u32(h, 4) mod (m − 1)`; then `j = j + 1` when `j ≥ i`, so `i ≠ j`.
3. Split `R[i]` and `R[j]` into blocks on blank lines (a line that is empty or whitespace only).
   Take the first `ceil(b_i / 2)` blocks of `R[i]` and the last `max(1, floor(b_j / 2))` blocks of
   `R[j]`, `b` being a document's block count.
4. The file is, with a single newline at the end and blocks joined by one blank line:

   ```text
   <!-- derived d-NNNN from <collection/entry_id of R[i]> + <collection/entry_id of R[j]> -->

   <blocks of R[i]>

   <blocks of R[j]>
   ```

`bucket-100` derives its 19 from its own 81 real documents; `bucket-1k` derives its 409 from its
591. `R` of step 2 is the subset of those that carry at least one block: every document of all three
pinned commits carries at least one, so `R` is the whole real set at these pins and the exclusion
changes no derived byte. The two `d-0001` files are different documents, which is why a question
names its bucket and the validator resolves refs only against that bucket's manifest.

The rule keeps three promises the rest of the contract relies on:

- **No id collision.** `derived` is outside `{specs, knowledge, adr, docs}`.
- **No whole real document.** At most half of one real document (rounded up, so a one-block
  document contributes that single block) is followed by part of a different one; the result is
  never byte-equal to any real document, because the second contribution is always present.
- **No answer key.** The manifest records `kind: derived`; the validator's `ANSWER_IS_DERIVED` rule
  rejects any answer that points at it, and generation constraint G1 in the question schema forbids
  the generator from reading it. Two independent barriers, one at generation, one at validation.

### Question schema

A question set is one JSON Lines file: UTF-8, LF line ends, one JSON object per line, no blank
line, one trailing newline. `tooling/eval/fixtures/pilot-40.jsonl` is the pilot set.

#### Fields

| Field | Type | Rule |
|---|---|---|
| `schema_version` | integer | `1` |
| `id` | string | matches `^q-\d{4}$`; unique in the file |
| `bucket` | string | `bucket-100` or `bucket-1k`; must equal the bucket the validator is pointed at |
| `question` | string | 1 to 500 characters after trimming |
| `answer_documents` | array of `document_ref` | 1 to 3 items; each item is exactly `{collection, entry_id}` with two string values; `[0]` is the primary answer |
| `answer_sections` | array of string | 1 to 3 items; each is a heading text, not a section id, copied verbatim from the primary answer document |
| `accepted_task` | boolean | whether the question stands for an accepted task; the cost metric counts only these |
| `origin` | string | `seed-derived` (generated from seed documents) or `real-export` (labelled from a Mind export; none exist yet) |
| `generated_by` | string | non-empty; the agent or model that wrote the question |
| `audited` | boolean | `false` until a human review is recorded |
| `audit` | object | present only when `audited` is `true`: `{ "reviewer": string, "reviewed_at": ISO-8601 UTC }` |
| `provenance` | string | non-empty; names the seed `document_ref`s and the generation batch |

Example:

```json
{"schema_version":1,"id":"q-0001","bucket":"bucket-1k","question":"How does the write gate refuse a dependency that moved after staging?","answer_documents":[{"collection":"specs","entry_id":"architecture/write-entry-orchestration"}],"answer_sections":["DEPENDENCY_MOVED","post-staging check"],"accepted_task":true,"origin":"seed-derived","generated_by":"pilot-generator","audited":false,"provenance":"seed=specs/architecture/write-entry-orchestration; batch=pilot-40"}
```

#### Generation constraints

These bind the agent that writes questions. The validator enforces G7 only; G1 to G6 are checked by
the audit record below, which is why the pilot is reviewed in full.

- **G1 Seed only.** Read only documents whose manifest `kind` is `real`. Never read, cite or
  paraphrase a derived document.
- **G2 One primary answer.** `answer_documents[0]` is the document a reader must find, and the
  question is answerable from it alone. Further entries are acceptable alternates, also real.
- **G3 Self-contained.** The question makes sense without the document and does not quote the
  document's title, file name or path.
- **G4 Language.** The question is written in the primary language of `answer_documents[0]`.
- **G5 Sections.** Every `answer_sections` entry is copied verbatim from a heading of
  `answer_documents[0]`.
- **G6 Fresh.** A new question has `audited` `false`, no `audit`, `accepted_task` `true` and
  `origin` `seed-derived`.
- **G7 Spread.** A real document is the primary answer of at most one question in a file, and no
  two questions share a normalized text. Normalized text is NFKC, lowercased, whitespace collapsed
  to one space, punctuation removed. One question per document also fits the full 400-question set
  (591 real documents in `bucket-1k`).
- **G8 Pilot coverage.** The pilot's 40 questions draw their primary answers from all three
  repositories; `bucket-1k` is the pilot's only bucket.

### Validator rules

```sh
node tooling/eval/validate-questions.mjs --questions <file.jsonl> --bucket <bucket-dir>
```

Exit 0 when every line passes. Exit 1 when at least one violation exists; every violation is
reported, the run does not stop at the first. Exit 2 for a usage error or an unreadable question
file or manifest. A violation is one stderr line, `<file>:<line>: <CODE>: <message>`.

The validator resolves references only through the bucket's `manifest.json`, read with
`tooling/eval/manifest.mjs`. It performs no retrieval, reads no bucket `.md` file, and treats the
manifest as the truth about what exists and what is derived.

| Code | Class | Fires when |
|---|---|---|
| `SCHEMA_INVALID` | invalid schema | a field is missing, has the wrong type or breaks its field rule; `answer_documents` is empty or an item is not exactly `{collection, entry_id}`; `bucket` differs from the bucket directory's manifest; `audited` is `true` without `audit`, or `false` with one. A line that is not a JSON object is reported here and its other checks are skipped. |
| `DUPLICATE_ID` | duplicate `id` | the `id` already occurred on an earlier line |
| `ANSWER_NOT_IN_BUCKET` | answer ref absent from the bucket | an `answer_documents[i]` matches no `document_ref` in the manifest |
| `ANSWER_IS_DERIVED` | answer points at a derived document | an `answer_documents[i]` matches a manifest document whose `kind` is `derived` |
| `DUPLICATE_QUESTION` | G7 | the normalized `question` already occurred, or `answer_documents[0]` already serves as another line's primary answer |

`ANSWER_NOT_IN_BUCKET` and `ANSWER_IS_DERIVED` are exclusive: kind is read only for a ref that
exists. `tooling/eval/validate-questions.test.mjs` ships these cases: one valid file (exit 0); a
BOM-prefixed file (exit 0); `SCHEMA_INVALID` on a bucket mismatch, an out-of-range `schema_version`,
an `answer_documents` of invalid length or item shape, a non-instant `audit.reviewed_at`, missing
final newline, an empty file, a blank line and CRLF line ends; one `DUPLICATE_ID`, one
`ANSWER_NOT_IN_BUCKET` and one `ANSWER_IS_DERIVED`; two `DUPLICATE_QUESTION` (repeated normalized
text, repeated primary answer); and the exit-2 IO cases (invalid UTF-8, missing file, missing
manifest, usage errors). One test reports several violations of one file at once, so the count of
tests is smaller than the count of covered rules.

### Metrics and the status-quo baseline

Notation. `Q` is the human-audited question set of one bucket (see the audit record). `answers(q)` is
the set of `document_ref` in `answer_documents`. `top_k(q)` is the ordered `document_ref` list the
measured read path returns for `q`, best first. `sections_k(q)` is the ordered list of
`(document_ref, section)` pairs the read path returns inside its top-k documents, `section` being
the shipped section id the read path returns for a heading (`SectionHandle.section`).

A section's identity is its shipped section id, not its heading text: a renamed heading keeps its
id (`.agents/adr/implemented/feature/2026-11-27-stable-section-identity-and-drift.md`, lines 20, 24
and 92). `answer_sections` stores heading text, so each gold heading resolves to an id before
measurement: its exact text must match exactly one heading of `answer_documents[0]`, and that
section's id is the gold id. A gold heading that matches no section, or more than one, makes the
question invalid; it is excluded from `Q` before any metric is computed.

| Metric | Input | Formula | Gate |
|---|---|---|---|
| Document Recall@5 | `Q`, `top_5(q)` | `\|{q ∈ Q : answers(q) ∩ top_5(q) ≠ ∅}\| / \|Q\|` | ≥ 0.85, mandatory |
| MRR@10 | `Q`, `top_10(q)` | `(1 / \|Q\|) Σ_q rr(q)` where `rr(q) = 1 / rank` for the smallest 1-based `rank ≤ 10` at which `top_10(q)[rank] ∈ answers(q)`, else `0` | ≥ 0.75, mandatory |
| Section Recall@10 | `Q`, `sections_10(q)`, at the low-noise setting | `(1 / \|Q\|) Σ_q \|S(q)\| / \|A(q)\|` where `A(q) = {(answer_documents[0], resolve(s)) : s ∈ answer_sections(q)}`, `resolve(s)` the unique section id that gold heading `s` resolves to in `answer_documents[0]`, and `S(q) = sections_10(q) ∩ A(q)` as sets of `(document_ref, section id)` pairs. `\|A(q)\|` is the resolved answer-section count; each answer section contributes at most one hit, so a per-question term is at most 1 | ≥ 0.70, mandatory |
| Cost per accepted task | `Q_acc = {q ∈ Q : accepted_task}`; per question the measured `tokens`, `tool_calls` and `wall_ms` over every operation the question performs; the status-quo baseline measured in the same run on the same bucket | per component `c ∈ {tokens, tool_calls, wall_ms}`: `cost_c = (1 / \|Q_acc\|) Σ_q c(q)`; reduction `r_c = (baseline_c − treatment_c) / baseline_c` | `r_c ≥ 0.60` for each of the three components, on `bucket-1k` (and on `bucket-10k` once it is re-enabled), mandatory |

Both sides of the Section Recall comparison are `(document_ref, section id)` pairs: the returned
side is the shipped id, the gold side the id its heading resolved to. Set membership is what bounds
the numerator: a returned list that names one section twice, or two `answer_sections` entries that
resolve to one id, counts once, so a per-question term cannot exceed 1.

The cost triple is one span per question per arm. The runner opens the span before the question's
first read operation and closes it after the question's last operation. For the baseline that span
holds every collection's `knowledge_list`, the scoring and merge, any `knowledge_get` that supplies
text, and the match. `tokens` and `tool_calls` are summed over the operations inside the span, and
`wall_ms` is the span's elapsed time. Creating and filling the baseline Minds is per-bucket setup and
lies outside every span. No per-question operation sits outside the span, so an arm cannot report a
smaller triple than the work it performed.

Which set a number is computed over decides what it means:

- **Gate numbers** come from the human-audited subset of the full 400-question set (25% of it) on
  `bucket-1k`, and every gate in the table above — recall, MRR and the three cost components — is
  measured there. `bucket-100` is smoke only and is never a gate input; `bucket-10k` joins the cost
  gate only when it is re-enabled.
- **Pilot numbers**, when any exist, come from `pilot-40` and are reported as schema and process
  evidence only. Forty questions cannot carry a 0.85 gate, and the pilot's model audit is not a
  human audit (see the audit record).
- The real export is recorded as absent, never synthesized.

No runner exists yet, so no metric is computed here. The formulas are normative now so that an
implementation does not re-decide them.

#### Status-quo baseline

The baseline is the knowledge read path of `main` at the commit the evaluation pins, measured in
the same run as the treatment. It has three parts:

1. `knowledge_get(entry_id, revision)` — `read_entry` on the row's collection, or
   `read_entry_at_revision` when a revision is named (`crates/mindcore-runtime/src/mind.rs`,
   `knowledge_get`).
2. `knowledge_list()` — `list_entries_in` on the row's collection. Bounded: a collection with more
   than 512 live entries answers `COLLECTION_OVER_CAPACITY` (`SERVED_KNOWLEDGE_LIST_LIMIT`,
   `crates/mindcore-sqlite/src/knowledge.rs`). The baseline has no page path — it is the pinned
   `main` read path — so a bucket collection over 512 live entries cannot be listed by it. The
   current facade also offers `knowledge_list_page`; a treatment, or a later pin, may use it, and
   that page is not part of this baseline.
3. Naive full-text matching — done by the runner over the entry text that `knowledge_list()` returns
   for each collection: term overlap between the question and the entry, scored by the tokenizer and
   ordered by the total-order key defined below. `ReadBinding::search` on `main` returns an empty
   list (the seam shortcut in `crates/mindcore-spi/src/knowledge/memory.rs`), so the baseline cannot
   and does not call it.

##### Route: one baseline Mind per bucket collection

Neither read takes a collection: `knowledge_get` and `knowledge_list` both answer on the collection
of the Mind that serves them, fixed when that Mind is created
(`.agents/specs/architecture/facade.md`; `crates/mindcore-runtime/src/mind.rs`).
A bucket spans up to five collections and repeats `entry_id` values across them, so the baseline
routes by collection:

- **One Mind per bucket collection.** For each collection `c` of the bucket the runner creates one
  baseline Mind `m_c` and loads that collection's documents into it with `knowledge_put`
  (`crates/mindcore-runtime/src/mind.rs`), one entry per document, carrying the document's
  `entry_id`. A Mind's collection is `mind:<mind_id>`, derived from its id and not chosen by the
  caller (`crates/mindcore-sqlite/src/minds.rs`), so the runner records the pair `(c, m_c)`
  and serves `c` through `m_c` alone. Filling the Minds is setup: it happens once per bucket,
  outside every per-question cost triple.
- **A qualified ref resolves collection first.** A `document_ref {collection, entry_id}` selects
  `m_collection`, then asks that Mind for `entry_id` — `knowledge_get(entry_id, revision)`. An
  `entry_id` alone is never resolved, because it names a document in no particular collection.
- **Every candidate's ref is composed from its route.** An entry carries no collection: the store
  row owns it, beside the entry (`write_entry` in
  `crates/mindcore-sqlite/src/knowledge.rs`). The runner composes each candidate's
  `document_ref` as `(c, entry_id)` from the Mind it listed, so a ref compared against
  `answer_documents` is always the bucket pair, never the Mind's `mind:<mind_id>`.
- **The carrier is not a candidate.** Creating a Mind writes its carrier entry `ke_carrier` into
  the same collection (`crates/mindcore-sqlite/src/minds.rs`), so the list returns it beside the
  corpus. The runner drops `ke_carrier` before scoring.

##### Total order and tokenizer

**Order.** Scored candidates from every collection merge into one list, ordered by score
descending, then by `(collection, entry_id)` ascending. That key is a total order over a bucket's
documents: `DocumentRef` orders on `collection` then `entry_id` and derives `Ord`
(`crates/mindcore-spi/src/knowledge/mod.rs`), and no two documents of a bucket share a pair
(invariant I2). The repeated `README` pairs therefore order deterministically — `mindcore/README`
in `adr` before `specs`, `nexus/README` in `adr` before `knowledge`, `spoke/README` in `knowledge`
before `specs`.

**Tokenizer.** Lowercase with the Unicode default case mapping, then split wherever a character
that is neither a Unicode letter nor a Unicode digit borders one that is; each maximal run of
letters and digits is one token. No stemming, no stopword list, no synonyms, no term frequency.
The score of an entry for a question is the size of the intersection of their token sets: a shared
token counts once however often either side repeats it.

Two consequences the contract records rather than hides:

- Every collection of a bucket must stay at or below 512 live entries for the baseline to list it,
  and the Mind's one carrier entry counts toward that bound, so at most 511 corpus documents fit in
  one Mind collection. The largest collections of `bucket-1k` are `derived` with 409 and
  `knowledge` with 264 documents; `bucket-100` is far below. A bucket whose largest collection
  exceeds 511 corpus documents needs a recorded baseline decision before it is measured.
- The baseline is weak, and that is disclosed. A stronger baseline is a later recorded decision,
  never a silent replacement.

### Audit record

Two records, and only one of them is question-level gate evidence.

- **Pilot — model audit.** The pilot's 40 questions are audited by three independent LLM judges
  working from the question, its primary answer document and the generation constraints. A question
  changes only on a majority; a changed question is re-audited by all three. This is *model-audited*,
  not a human audit. The audit record lists every round: the seats, their report paths, per-question
  `ok` / `fix` / `drop` counts, the majority disposition and the re-audit. A question line keeps
  `audited` `false` and carries no `audit` object, because the `audit` object is the human record.
  Pilot numbers stay schema and process evidence, never gate input.
- **Full set — human audit.** The full 400-question set is human-audited as a 25% sample (100
  questions); the sample's selection seed is written in the record and the sampled questions are
  the gate set `Q` of the metrics table. This audit is deferred with the runner: no question
  carries one yet.
- **Per question (human).** `audited` `true` plus the `audit` object (`reviewer`, `reviewed_at`) on
  the question's own line. `reviewer` names the human who reviewed; `reviewed_at` is the review
  time in ISO-8601 UTC. A rejected question is corrected and reviewed again, or removed from the
  set.
- **Per set.** The audit record carries one table row per human-reviewed question — `id`,
  `reviewer`, `reviewed_at`, `decision` (`accept` or `reject`), `note` — beside the model rounds
  above; a row stays after the question is corrected or removed.
- **Reporting.** Every metric report states the human-audited count, lists the `id`s still at
  `audited: false` separately, and names the reviewers. A number computed over questions without a
  human `audited: true` is labelled non-gate; model-audited counts are reported as process evidence,
  separately from human ones.

## Invariants

- I1 Two builds of one bucket from the same pinned sources give byte-identical manifests and trees.
- I2 Within a bucket no two manifest documents share a `document_ref`.
- I3 No derived `document_ref` equals a real one, because `derived` is not a real collection.
- I4 Every `answer_documents` entry of a validated question is a real document of that bucket.
- I5 A validated file has unique `id`s, unique normalized questions and one primary answer per real
  document.
- I6 The metric formulas read only `document_ref`, section id and the per-question cost triple. No
  read-path signature, score or ordering rule appears in them.
- I7 A derived document is never a whole real document and never carries a real `document_ref`.

## Where it lives

| Artifact | Path |
|---|---|
| Corpus builder | `tooling/eval/build-corpus.mjs` |
| Manifest reader shared by builder and validator | `tooling/eval/manifest.mjs` |
| Validator and its tests | `tooling/eval/validate-questions.mjs`, `tooling/eval/validate-questions.test.mjs` |
| Pilot question set | `tooling/eval/fixtures/pilot-40.jsonl` |
| Buckets and manifests (not tracked) | `--out`; default inside the git-ignored harness directory |
| Roadmap and metric source | `.agents/adr/rejected/process/2026-12-02-gated-knowledge-lifecycle-after-s5.md`; historical metric table in `.agents/adr/rejected/process/2026-11-27-full-lifecycle-delivery-and-evaluation.md` |
| Baseline code anchors | `crates/mindcore-sqlite/src/knowledge.rs`, `crates/mindcore-sqlite/src/minds.rs`, `crates/mindcore-runtime/src/mind.rs`, `crates/mindcore-spi/src/knowledge/mod.rs`, `crates/mindcore-spi/src/knowledge/memory.rs`, `.agents/specs/architecture/facade.md` |

## Change obligations

Each of these changes updates this page in the same change:

- A change to the real-document set, a pinned commit, the derivation rule or the manifest shape:
  bump `schema_version`, rebuild every bucket, re-validate every question set, and re-audit every
  answer whose document moved.
- A change to `document_ref` in the read path: update the manifest section and the
  `answer_documents` item shape. No formula changes.
- A new bucket: add its row, and check every collection against the 511-corpus-document bound of
  the baseline section.
- `SERVED_KNOWLEDGE_LIST_LIMIT` changing, or `ReadBinding::search` ceasing to return an empty list:
  update the baseline section; a different baseline is a recorded decision, not an edit.
- A new validator code: add it to the validator rules together with its negative test.
- A question set leaving or entering audit: update the question line and the audit record in the
  same change.
