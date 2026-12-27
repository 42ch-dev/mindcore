# ADR: A file-backed Knowledge domain beside the SQLite runtime domain

Status: implemented — the dual-store boundary: claim routing, tenant authority, export and startup activation ship
Date: 2026-11-27
Scope: Where a knowledge-shaped datum lives, and how one request reads both domains without giving either store authority over the other's data
Related: `2026-11-27-machine-owned-knowledge-writes.md`, `2026-11-27-per-document-versioning.md`, `2026-11-27-derived-knowledge-indexes.md`, `2026-11-25-mind-is-one-memory-space.md`

## Problem

Every knowledge-shaped datum is a SQLite row today: `knowledge_entries` holds a JSON payload, `knowledge_entry_revisions` holds its preimages with a prune floor, and the served list refuses a live set above 512 entries (`crates/mindcore-sqlite/src/knowledge.rs`). That row shape suits a discrete claim with an identity and a revision. It does not suit a long-lived document that a reader must quote section by section: there is no section identity, no byte range, no per-document history, and a whole document competes with high-write runtime rows for the single write connection.

Splitting the data across a file store and SQLite creates a risk of its own. If a document is also projected as a Fact, two stores hold the same statement under two revisions, a reader has to decide which copy is true, and every correction has to be applied twice. If a runtime record is automatically turned into document text, the resulting prose has no author, its provenance is a pipeline artefact, and the write gate cannot say who decided it.

The stakes are concrete: without a boundary rule, the refactor produces either a second authority with two answers to "what is current", or an automatic conversion path that manufactures documents nobody approved.

## Decision

Two domains exist, each the sole authority for its own data.

- **The runtime domain (SQLite)** holds Facts (`KnowledgeEntry` rows), Memory, Cognition and `MindState`-derived values. It keeps per-entry integer revisions, the preimage table, tombstone and retirement markers, and transaction semantics.
- **One SQLite authority database per tenant, selected before any Mind lookup.** The tenant admitted from the authenticated caller/session selects the SQLite authority database and the Git repository **before** any Mind or collection lookup, claim, receipt, projection, grant or history query. The existing `minds(space_id)` registry and its grants, claims and receipts live inside that tenant's database, so two `space_id` values with the same text in different tenants cannot collide. Migration splits a single SQLite authority database into one per tenant, carrying each Mind's registry, grants, claims and history to the tenant that owns them; a single shared database with tenant-qualified keys was considered and rejected as the weaker boundary.
- **The Knowledge domain (content-addressed file store)** holds Knowledge documents: long-lived, sectioned prose whose value is being quoted and applied (invariants, protocols, procedures, domain rules). Documents are machine-owned, versioned per document, and immutable in history.

Membership is decided by the shape of the datum, not by which subsystem produced it:

| Shape | Domain |
|---|---|
| A discrete claim with an identity, confidence and lifecycle | Fact (runtime) |
| An episode or observation with tombstone and hard-forget semantics | Memory (runtime) |
| A judgment about the Mind's own state | Cognition (runtime) |
| A document a reader must quote by section, and whose history must be auditable | Knowledge document (file store) |

Four rules keep the stores from becoming each other's duplicate:

1. **No datum is stored in both domains.** A Knowledge document is not mirrored as a Fact, and a Fact is not materialised as a document. Derived indexes are projections of documents, not copies of Facts (`2026-11-27-derived-knowledge-indexes.md`).
2. **No internal conversion exists in either direction.** There is no reflection promotion, no automatic distillation of runtime records into documents, and no import of documents into Facts. An external caller may submit a document through the public write entry; that is an ordinary attributed write, and the caller owns its content. The research report's proposed reflection-to-document promotion channel (§2.4) is superseded by this rule: no such channel exists, and no provenance trailer stands in for an author.
3. **A read composes without merging.** A request that wants both domains receives items from each, every item carrying its domain, its own version and its authority. The read does not fuse a Fact and a document into one entity, does not copy one into the other, and performs no cross-domain conflict resolution. Ordering and token budget are packing decisions, not truth decisions.
4. **References are one-way and versioned.** A Fact or Belief may carry a content anchor naming a document section and the document version it cited. Resolution reports staleness as a finding and never rewrites the Fact. A document may name a Fact id in prose; nothing resolves it automatically. Listing the entries anchored to a document or section checks the document version and each actual owner, so a hidden entry is omitted rather than counted.
5. **Id occupancy is explicit, not inferred from a string.** A `spec.`-prefixed id is routed by a claim inventory keyed by `(collection, entry_id)`, not by prefix inspection alone, so the same id in two collections has independent occupancy. A claim is one of `reserved` (an attempt holds the id and no published document exists yet), `published` (a file document owns it, live or tombstoned), `legacy_occupied` (an existing SQLite row owns it), or absent. A claim follows the authoritative head: a head ref always routes a by-id read to the file store, and a read that finds a head while the claim is still `reserved` reconciles the claim to `published` and serves the document; a `reserved` claim with no head routes no read to the file store and is not permanent occupancy; a `published` claim routes for the document's whole life; a `legacy_occupied` claim routes reads to SQLite with that row's identity and history unchanged; an unclaimed prefixed id routes to SQLite when a row exists and otherwise to the file store. A document create is refused an id with a `published` or `legacy_occupied` claim in that collection, and a live reservation answers a retryable conflict; a reservation whose attempt can no longer publish is released before a retry. Activation of the claim inventory, the release rule and the head-first repair order belong to `2026-11-27-machine-owned-knowledge-writes.md`; the claim is a namespace fact, not content authority.

6. **Shared and Mind-owned Knowledge coexist without duplication.** Shared Knowledge is tenant-scoped under `tenants/<tenant_id>/shared/...`; a Mind-owned document lives under `tenants/<tenant_id>/minds/<space_id>/...`. A shared document has one stable id and one history, referenced by id by every admitted Mind in that tenant (never copied, forked or given a per-Mind version). The admitted read set for a caller includes both the caller's Mind collection and the shared collections or namespace visible under that caller's scope, so by-id reads, hydration and the qualified history tool resolve a shared stable id without a second Mind-routing field or a per-Mind copy. A tenant is an authorization and repository boundary: admission derives the tenant from the authenticated caller/session and every read and write is confined to it; a raw namespace hint never selects a tenant, and an ambiguous or foreign tenant is refused rather than defaulted. Shared does not mean public: read and write visibility is decided by the actual scope and disclosure rule, not by path alone, and an unadmitted caller sees exactly what it sees for an absent document. Cross-tenant sharing is not implicit: it requires an explicit export/import or a separately designed cross-tenant store, which is out of scope. Every write, shared or Mind-owned, passes the same controlled entry point, and no shared document is created from Memory, Cognition or a runtime record by an internal conversion.

7. **Addressing is collection-qualified, never an ambiguous `scope_id + entry_id` lookup.** Existing SQLite rows keep their `(collection, entry_id)` identity. An unqualified legacy get, list or history request resolves **only** inside the primary Mind collection selected by `scope_id`. A shared or otherwise non-primary document is addressed by a collection-qualified `extensions.mindcore.document_ref {collection, entry_id}`, returned by search and accepted by get, hydration and the qualified history tool. Search returns that qualifier for every result, so every returned result is addressable exactly. The same `entry_id` may exist in different collections, including a Mind collection and a shared collection: only a duplicate inside one collection is refused. A shared document may therefore reuse an existing Mind Fact's id, but it cannot silently shadow it: the unqualified address resolves the Fact in the primary collection, the qualified address resolves the shared document, and both histories survive. The same qualifier is required for a put, update or delete that targets a shared or other non-primary collection; an unqualified write targets only the primary Mind collection.

No request writes both domains atomically. A caller that needs both issues two writes, and the second is not implied by the first; there is no cross-engine transaction to build (`2026-11-27-derived-knowledge-indexes.md`).

On the wire, a Knowledge document is a knowledge entry of the reserved type `spec` with a reserved id prefix. "Spec" is only that wire label: it carries no claim that the document is the canonical truth of anything, and no term of the protocol depends on that reading. The prefix is reserved by the claim inventory in rule 5, so a pre-existing dynamic row under it keeps its id, its history and its SQLite route.

## Alternatives considered

- **Keep every datum in SQLite, with documents as large payloads.** Genuinely viable and closest to today. Rejected because it preserves exactly the defects that motivate the refactor: no section identity, no per-document history, a prune floor over document versions, and whole documents competing with runtime writes for one connection. It would also make the eventual move to a content-addressed store a rewrite of the read path.
- **Put Memory and Cognition in the file store too.** Viable in principle: it would give every record content addressing and history. Rejected because tombstoned forget must delete, not append an immutable version; the write rate is that of the runtime, not of curated documents; and the store's per-document chain cannot express the transactional multi-record writes Memory already relies on.
- **One store, one schema, a `kind` column.** Simplest to operate. Rejected because it forces a single write path and a single ordering across data with different lifecycles, which is precisely the dual-authority problem: a document revision and a Fact revision would have to be comparable, and one lock or sequence would govern both.
- **An automatic Memory → Knowledge promotion flow.** Rejected by the owner: it produces prose no one authored, and any provenance trailer it writes describes a pipeline, not a decision. An external caller may write a document, which keeps the decision where it belongs.
- **Mirror documents as Facts for search convenience.** Rejected: two authorities, two revisions, and a staleness question that has no answer the protocol can express. Search will read projections of documents instead.

## Consequences

A knowledge document lives in one tenant's bare Git store and its claim lives in that tenant's SQLite authority; the claim decides which store a by-id read uses, and the two never disagree because the gate is the only writer and the claim is repaired from the head it finds. Serving and export read through one containment policy, and startup activates every configured tenant before the daemon binds.

The criteria below are what the shipped code and its tests hold;
keep them as the acceptance evidence for this decision.


- A schema and repository check will show no document blob in a SQLite payload column and no Fact, Memory, Cognition or `MindState` row in the file store.
- A read that requests both domains will return each item tagged with its domain and its own version; a test will assert that no item appears in both domains and that no item carries a merged identity.
- A seeded `spec.` Fact will be read, written and replayed from SQLite before and after activation; a document create under its id in the same collection will be refused, while a document with the same id in another collection may exist and will be reachable only through its qualified address.
- An id whose only claim is a live reservation will read as absent, will route no read to the file store, and will answer a retryable conflict to a second create; after the reservation can no longer publish it will be released, and one root will then exist.
- A head that exists while its claim is still `reserved` will be served by a by-id read and the claim repaired to `published`, before any collection search or sweeper runs; no read will hide the document and no release will occur while the head exists.
- A shared document will be readable by two admitted Minds in the same tenant with one history and no per-Mind copy; an unadmitted Mind in that tenant and any request from another tenant will answer as absent, and no cross-tenant read will be implicit.
- Admission will select the tenant's SQLite authority database and Git repository before any Mind, collection, grant, claim, receipt, projection or history lookup. A principal selecting Mind `X` in tenants A and B will see independent grants, reads, writes, searches, history and receipts, with no cross-tenant collision.
- Two admitted Minds will resolve the same shared version through search, get, hydration and the qualified history tool from their admitted read set; an unadmitted Mind will receive absent-like results.
- With a pre-existing `spec.policy` Fact in the primary Mind and a shared document of the same id, the shared document may be created in its own collection; an unqualified read returns the Fact, a qualified `document_ref` returns the shared document, both histories survive, and only a duplicate inside one collection is refused.
- A shared update or delete by qualified `document_ref` will change only the shared document; the primary Mind's same-id entry and history stay unchanged. A missing shared write grant is refused, and an unqualified write cannot target the shared collection.
- Admission will derive the tenant from the authenticated caller/session; a caller-supplied extension value cannot change it. An ambiguous or foreign tenant will be refused, and the same-named Mind id in two tenants will not resolve into one shared history.
- Listing the entries anchored to a section will omit an entry the caller may not see, without changing the count or revealing its existence.
- A static check will show no call path from a Memory or Cognition write to a document write, and no path from a document write to a dynamic knowledge write other than a refusal of the reserved namespace.
- A Fact anchored to a section whose drift fingerprint changed will gain a drift finding while its payload stays byte-identical.
- A document whose content is a list of discrete claims will still be accepted if it satisfies the format, and no rule will convert those claims into Facts: the boundary will be enforced by reviews and by the format's required section structure, not by content inspection.
- The boundary table above will appear in the specs entry point for Knowledge, so a reviewer of a new datum type has one question to answer.

### Risks and mitigations

- **Two read paths cost more than one.** A composition that wants documents and Facts will make two reads. Mitigation: the layered read returns a token-priced pack from both, and the cost gate of the delivery record measures the combination, not each read alone.
- **Operators will expect a join.** Someone will ask for "all documents mentioning this Fact". Mitigation: no joined view will be exposed; the answer is an explicit read of each domain, and the boundary rule says a cross-domain reference is a pointer, not a foreign key.
- **The boundary erodes under convenience.** A future feature will be tempted to store a document summary as a Fact. Mitigation: the derived indexes own summaries; a Fact that merely repeats a document is refused at review, and the format requires each document to declare the constraint blocks that make it more than a summary.
- **Two backup and restore regimes.** SQLite and the file store will have separate recovery points, and no joint restore is promised. Mitigation: each domain documents its own recovery, and the delivery record makes file-store backup a first-class stage rather than an afterthought.
- **Anchors create a third kind of staleness.** A Fact can now be stale with respect to a document version. Mitigation: staleness is a finding with a severity and a review flow, never an automatic rewrite.
- **Routing has two occupancy sources.** The file store owns document ids by head ref; SQLite holds the claim inventory for legacy rows. Mitigation: every routing decision reads the claim, activation writes it in one transaction before any document may exist, and no row is ever renamed or migrated, so the two sources cannot disagree about an existing id.
- **A shared path could be mistaken for public access.** Mitigation: visibility is always evaluated by the scope and disclosure rule, not by namespace, and acceptance requires an unadmitted caller to receive the same not-found answer as for an absent document.
