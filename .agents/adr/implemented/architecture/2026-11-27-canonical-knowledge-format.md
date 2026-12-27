# ADR: One machine-first knowledge grammar with a deterministic compiler

Status: implemented — `crates/mindcore-runtime/src/knowledge/` ships the one dialect (`grammar.rs`), the deterministic `CanonicalCompiler` (`compiler::VERSION` in `compiler.rs`), the metadata and digest derivation (`metadata.rs`, `digest.rs`) and the reject-never-repair write gate (`validator.rs`); `crates/mindcore-spi/src/knowledge/` declares the `Compiler` DTOs it produces
Date: 2026-11-27
Scope: The accepted document syntax, the determinism of outline compilation, the parser choice, and what the write gate refuses
Related: `2026-11-27-machine-owned-knowledge-writes.md`, `2026-11-27-stable-section-identity-and-drift.md`, `2026-11-27-derived-knowledge-indexes.md`, `2026-11-27-layered-knowledge-retrieval.md`, `2026-12-27-cjk-tokenizer-and-query-ranked-recall.md`

## Problem

Knowledge entries are JSON payloads whose body is a closed object of summary, tags and attributes (`schemas/data/knowledge-entry.schema.json`). That shape has no sections, so a document cannot be cited by section, no byte range can be verified, and a reader either takes the whole entry or nothing.

Writers are machines, so the syntax can be strict — but without a written grammar, section boundaries become whatever the parser of the day decides, frontmatter is unparsed text, and the gate can neither accept nor reject a document deterministically. If the outline is produced by a model, two runs over the same bytes differ, a cache cannot be keyed on anything stable, and a summary can drift from the text it summarises with no event to notice it. If the gate repairs non-conforming input, two writers submitting the same logical document produce different stored bytes, so a diff review shows changes nobody made.

The stakes are that every downstream decision assumes a document can be compiled to the same outline twice, and that an invalid document cannot enter the store.

## Decision

The Knowledge domain accepts exactly one Markdown dialect, machine-first and machine-checked.

- **Structure.** One H1 that equals the document's canonical name; a leading metadata block in a restricted key/value grammar rather than general YAML; sections as headings that carry a stable id and one kind; a canonical path derived from the metadata. (The draft's fixed-form constraint/invariant/interface-signature lines were cut in implementation review: the grammar as shipped carries everything in metadata and headings — iteration 018, compass D-records.) Section ids are unique within a document.
- **No HTML escapes.** A document uses the dialect's own constructs only; an inline HTML block that changes rendering is refused. The heading id and kind attribute are the only allowed attribute form.
- **Whitespace is significant, with one exact exception.** Trailing whitespace outside fenced blocks is refused, because inside a fence it is content and outside it two trailing spaces are a hard break; a silent trim would change meaning. The grammar therefore provides an explicit hard-break marker instead of a trailing-space one. The only transformation the compiler may treat as equivalent is a change in the **length** of interior blank-line runs outside fenced blocks, or any change to leading/trailing boundary runs — interior runs collapse to one and boundary runs are dropped, so inserting a blank line where there were zero interior blanks is still significant — and that equivalence is used only inside the two digests — the section fingerprint and the document digest, both under unchanged projected fence membership — never to accept a different document (`2026-11-27-stable-section-identity-and-drift.md`).
- **Compilation is a pure function of bytes and compiler version.** The L0 card and L1 outline are derived from declared metadata, headings, kinds and declared blocks. There is no model, no network, no clock and no randomness in compilation or in the gate. The same bytes and version produce the same output on any host.
- **The cache key is `(blob, compiler version)`.** A compiler change invalidates derived rows rather than reinterprets them (see `2026-11-27-derived-knowledge-indexes.md`).
- **A model enhancement is a separate derived artifact, never part of compilation.** The deterministic L0 card and L1 outline remain the required baseline, produced only from document bytes, metadata, AST and compiler version. An optional model-generated abstract or summary may be derived from that projection, but it is never required for availability, the write gate, compilation or baseline ranking. The artifact carries model id/version, prompt id/version and input digest (visible projection, document version and compiler version); its cache identity includes all of them. That digest is the **projection mode**, not the embedding identity: the actual embedding identity is `(provider, model, model version, dimensions)` plus the existing identity fields, and store, fill and query check both. A provider, model, version or dimension change never compares old and new vectors. Baseline vectors and indexes are retained alongside any enhancement, so fallback needs no model call and no reindex. A missing, stale or failed artifact falls back to the deterministic projection under the **same active embedding identity**, never to an incompatible old vector, and an enhancement never silently replaces that view: a response identifies which artifact was used.
- **The gate rejects and never repairs.** Every violation is reported with its rule and span — a byte range for byte-addressable rules, an index into the offending sequence for manifest rules — and nothing is stored. A document is not normalised, reformatted or re-serialised on the way in.
- **Parser.** `pulldown-cmark` is the reference parser: it yields events with byte ranges over the source, exposes heading ids and attributes, and is a single pass. `comrak` is a genuine alternative — an arena tree with source positions and a front-matter extension — but it carries a heavier build and a newer minimum Rust version. The grammar is defined by rule vectors, not by either parser, so a second parser can be admitted only against the same vectors.

`CanonicalCompiler` implements the seam's `Compiler` trait over these rules: `compile(&[u8])` returns the `Compilation` the SPI declares — metadata card, sections with `span_digest` and `fingerprint`, outline, document digest and violations. Its only dependencies are `pulldown-cmark` and `blake3`; the crate's purity note records the check that no model, network, clock or randomness source reaches the compile path.

### Verification

The criteria this record accepted; the deterministic compile and gate path is what `crates/mindcore-runtime/src/knowledge/` ships today, and the enhancement and embedding clauses below take effect with the projection and retrieval stages.

- A positive fixture bundle compiles with its byte ranges, both section digests and an outline asserted exactly, from bytes written in the test.
- Each grammar rule has at least one negative fixture refused with the rule name and the offending byte range.
- Compiling the same bytes twice, in two processes and on two hosts, produces identical output bytes.
- A compiler version change yields a different cache key and leaves no derived row attributed to the old version.
- A static check shows no model, network or clock dependency in the compile and gate path.
- A write with no model artifact compiles and is gated identically to one with an artifact present; a model call is never on the gate's critical path.
- An enhancement artifact exposes model, prompt and input digest, and a change to any of them produces a new cache identity; a missing or failed artifact returns the deterministic view rather than a summary it cannot justify.
- An enhancement never silently replaces the deterministic L0/L1 view, and a response that uses it says so.
- Store, fill and query check both the actual embedding identity `(provider, model, model version, dimensions)` and the projection mode (deterministic baseline or enhanced model/prompt/input digest). Changing provider, model, version or dimensions does not compare or mix old and new vectors.
- Enabling enhancement keeps the baseline index and vectors; invalidating or failing the artifact restores the exact pre-enhancement deterministic view and baseline ranking without reindexing, under the same active embedding identity.
- A stored document is byte-identical to the submitted bytes; no path normalises it.
- A document without a heading id, with a duplicate id, with a reused id, with an invalid lineage target, or with trailing whitespace outside a fence is refused; a blank-line edit insignificant under the normaliser’s exact rule (interior run-length or boundary-run changes outside a fence, under unchanged projected fence membership) is accepted and compiles to the same drift fingerprint; an indentation change that alters block structure or any change inside a fence compiles to a different fingerprint.

## Alternatives considered

- **YAML frontmatter.** Familiar and expressive. Rejected: anchors, folds, implicit typing and duplicate-key rules make the parse ambiguous at the edges, and every ambiguity becomes a gate exception or a dependency choice. A small explicit key/value grammar needs no YAML parser.
- **TOML frontmatter.** Unambiguous and standardised. Rejected as more grammar surface than the metadata needs, with awkward multiline values for a summary.
- **A JSON document.** Least ambiguous. Rejected: prose becomes string escapes, line-level review and diff reading degrade, and the token cost of quoting rises.
- **HTML or XML.** Rejected: verbosity inflates context and review noise, and the format would fight the Markdown-shaped tooling people already read.
- **Free Markdown plus a model-based normaliser at write time.** Rejected: nondeterministic output, unbounded cost per write, no rule a gate can enforce, and a model becomes the gate.
- **Put a model summary in the compiler's required output.** Rejected: it would make an optional, nondeterministic artifact part of the gate, the cache key and baseline ranking. The optional enhancement is a separate derived artifact with provenance and a deterministic fallback, never a compiler dependency.
- **reStructuredText or AsciiDoc.** Viable, with stronger directed structure. Rejected because byte-exact span support and heading-attribute support are weaker in the available Rust parsers, and either would need a grammar of its own before the gate could exist.
- **Keep JSON entries and synthesise sections in code.** Rejected: the document's structure would live in the reader rather than in the document, ids would not survive a rewrite, and a second consumer would rebuild a different outline.

## Consequences

- One dialect, one compiler version and one set of digest rules now stand between a writer and the store: `CanonicalCompiler` produces the metadata card, sections, outline and document digest the seam declares, and `validator::validate_write` adds the rules a single compilation cannot see before any byte reaches storage.
- The store receives bytes only after this gate; format rules are not the store's job (`2026-11-27-bare-git-knowledge-store.md`). A grammar or compiler change is a new record plus a `compiler::VERSION` bump, never a gate exception, because the cache key `(blob, compiler version)` identifies exactly one byte-to-output interpretation. The subsequent tokenizer bump lives in `2026-12-27-cjk-tokenizer-and-query-ranked-recall.md`.
- The model-enhancement and embedding-identity clauses are not built in this crate: the projection and retrieval stages own them, and until they exist the deterministic L0/L1 view is the whole answer.
- **Strictness blocks writers.** A writer that emits near-Markdown is refused. Mitigation: rejections name the rule and the byte range, writer tooling targets the grammar, and a grammar change is a new ADR with a compiler version, not a gate exception.
- **Grammar and compiler versions must move together.** A grammar change without a version change would reinterpret stored documents silently. Mitigation: grammar and compiler versions are recorded on the commit and in the cache key; a change triggers rebuild, not reuse.
- **Parser differences.** A second parser may accept different edge cases. Mitigation: rule vectors are the contract and a parser is admitted only when it passes them; until then only the reference parser is supported.
- **Declared metadata duplicates Facts.** A document summary can look like a Fact. Mitigation: the boundary record says where a datum belongs; metadata exists to compile an outline, not to store claims.
- **The dropped fixed-form constraint syntax would have cost bytes.** Mitigation was: it is what makes L1 decision-dense. The implementation review cut the construct entirely (see the structure note); L1 density comes from metadata and headings instead.
- **An optional enhancement is nondeterministic and costs calls.** Mitigation: it is never on the write, compile or baseline-ranking path; its provenance and cache identity are explicit, and the deterministic view is the fallback. The evaluation reports it separately from the mandatory baseline.

## References

- `crates/mindcore-runtime/src/knowledge/compiler.rs`, `grammar.rs`, `metadata.rs`, `digest.rs` — the dialect, the deterministic compiler and its digests
- `crates/mindcore-runtime/src/knowledge/validator.rs`, `lineage.rs` — the write gate and the manifest DTOs it validates
- `crates/mindcore-spi/src/knowledge/mod.rs` — `Compiler`, `Compilation`, `MetadataCard`, `Section`
- `crates/mindcore-runtime/docs/grammar.md` — the grammar page
- `.agents/specs/architecture/knowledge-grammar.md` — the iteration 018 compiler contract (control checkout)
- `2026-11-27-stable-section-identity-and-drift.md` — section identity, the two proofs and drift
- `2026-11-27-bare-git-knowledge-store.md` — the store that receives the gated bytes
- `2026-11-27-storage-agnostic-knowledge-seams.md` — the frozen `Compiler` contract this record's output satisfies
- `2026-12-27-cjk-tokenizer-and-query-ranked-recall.md` — the later compiler version bump for shared CJK and ASCII tokenization

## Revisions

- **2026-11-29 — promoted from proposed to implemented (iteration 018 D27).** `## Proposal` becomes `## Decision` in present tense, the acceptance criteria are kept as `### Verification`, and `## Risks` folds into `## Consequences`; no rule, grammar construct or refusal changed. The fixed-form constraint/invariant/interface-signature lines recorded as cut in the structure note were cut by the same review, and the grammar carries everything in metadata and headings instead.
