# Architecture: Mindcore serving seam

## Scope

Signed Rust SPOKE sessions over a host-supplied transport: the Memory face, the four Mind tools, and the composed per-Mind Knowledge, History and adoption faces. The library does not own a listener, accept loop, identity provisioning, publisher, or model provider. It compiles only with the opt-in `serving` feature on `mindcore-runtime` and `mindcore-sqlite`; the default closure links neither `spoke-connect` nor `libp2p`, and the daemon enables the feature.

## Current state

### Knowledge

The knowledge face is composed when `ServeFaces.knowledge` is true: `MindcoreServe::surface`
installs one `RemoteScopedKnowledgeFace { store, admission }` and `MindPorts::as_scoped_knowledge`
answers it, so `port.knowledge.get`, `port.knowledge.put` and
`port.scope.list_knowledge_entries` are served per Mind. The same flag advertises `spoke-knowledge`, `spoke-knowledge-scoped`, and `spoke-knowledge-view`
together, and with it false the three ops keep the
dispatch-deny answer — raw wire `op_unsupported`, which the Rust dialer surfaces as
`CapabilityPortMissing` with `details.wire_code`.

**`ke-ownership` is not advertised.** The admitted scope never carries a `viewpoint` — the
callback builds it with `viewpoint: None` — so `scope_matches_admission` can never match a request
that names one, and the face cannot honour the flag's one protocol gate. Advertising it would
claim a capability no admitted scope can satisfy; the face advertises only what it serves. A
request naming a `viewpoint` is therefore refused, never silently served: with the flag never
offered, no session can negotiate it, so Connect's ownership conjunct answers wire
`op_unsupported` before admission. Viewpoint support is not implemented in this layer.

`RoutedKnowledgeStore` stays the served storage port and `MindKnowledgePort` the
`ScopedKnowledgePort` the face installs over it; `ScopedKnowledgeStore` remains the in-process
local port beside `MindStore::knowledge`, not a served face.

The face is one composition for every Mind, and its admission is a callback, not a route map.
Connect supplies the authenticated peer id and, through A1, the `scope_id` the request declares or
none at all; the callback maps the peer through the host's own `principals` admission, then admits
that one Mind through `admitted_mind` — the caller's own live grant rows, the space row, then the
registry row that names the collection — and returns a `Scope` naming that Mind or refuses. A
selector that is absent, a Mind the registry does not name and a Mind the peer holds no live grant
in all stop in that sequence with one `NOT_AUTHORIZED` and no `details`, exactly as the memory
path's admission answers. There is no host-configured route map to consume and no fallback: no
collection is guessed from an entry id, `owner`, `viewpoint` or Memory `SpaceId`, and the collection
is resolved again on every call by the store's own `admit`, on the transaction the op's statement
runs on. Memory space and workflow knowledge grants remain separate and go through the existing
`MemoryWorkflowBinding` admission. The `ke-ownership` protocol gate would check a negotiated flag
for a list with an explicit `viewpoint`; it neither chooses the collection nor grants the peer
entry access, and this face does not advertise the flag (above).

**The caller the scope carries.** `ScopedKnowledgePort` carries no principal, so the callback binds the caller it admitted into the `Scope` it returns, under this workspace's own extensions namespace: `mindcore_caller` / `principal` (`mindcore_sqlite::bind_caller`, read back by `bound_caller`). `validate_admission_scope` admits that binding and the one product namespace the read carriers ride in (`mindcore`, see *Extension carriers*), and refuses every other extension selection, and the callback runs both before it returns, so no scope leaves the face unbound. Binding on every successful return is an obligation, not a precaution: Connect's `effective_scope` merges admitted extension namespaces over the request's on conflict **and passes a request's extensions through unchanged when the admitted scope carries none**, so an admission that answered an unbound scope would let a peer-supplied `mindcore_caller` decide the caller. A Mind the callback cannot resolve to a live admitted grant is therefore refused, never answered with an unbound scope (`.agents/adr/implemented/architecture/2026-11-26-knowledge-caller-in-scope-extensions.md`).

That binding stays off the wire: neither the `mindcore_caller` namespace nor the principal id bound into the scope appears in any answer, at any depth and as a key as well as a value. One explicit exception: a protocol receipt's own `requester_principal_id` member, at the receipt's own path, holding the expected scalar caller id. That member is the caller's attribution of its own request, required by the receipt polling contract, and is not the admission binding; any other position, object key, nesting or value is a leak.

**The per-operation grant rule.** `mindcore_runtime::spoke::MindKnowledgePort` is the one `ScopedKnowledgePort` the face installs, wrapping the storage port (`RoutedKnowledgeStore`). Each of its three methods runs one order — the scope's shape, then the caller's own live grant in the Mind's space, then the wrapped store:

| Operation | One live grant in the Mind's space must cover | Because |
|---|---|---|
| `port.knowledge.get`, `port.scope.list_knowledge_entries` | `knowledge_read` | it reads |
| `port.knowledge.put` | `knowledge_write` **and** `knowledge_read` | it writes, and Connect reads the entry through `get` first, for the anchor check and the compare-and-swap |

**The put's authorization runs after Connect's own pre-read.** The served put's grant check lives inside `MindKnowledgePort`, so it runs after Connect's `call_knowledge_op` has already read the entry through the same port's `get` — the read it performs for the anchor check and the compare-and-swap — and after Connect has evaluated its own revision and anchor verdicts against that read. The consequence, stated plainly because it is observable: **a caller whose grant covers `knowledge_read` but not `knowledge_write` can receive `STORED_REVISION_STALE` or an adoption-anchor refusal on a put it is not authorized to make**, rather than the port's `NOT_AUTHORIZED`. The order is Connect's, not this workspace's, and this layer does not change it. It discloses no entry content: the caller already reads the same entry through `get` under the same `knowledge_read`, so a revision number or an anchor verdict tells it nothing its authorized read did not already tell it. What the read grant does not buy is the write — the port still refuses it, and no entry is created or changed.

Requirements never union across grants: a caller holding `knowledge_write` on one row and `knowledge_read` on another is refused, exactly as `one_grant_covers` already decides for memory. A caller holding one grant covering both appends `modules.cognition.records` exactly as before: the append is guarded, not removed. The port answers by what is wrong, never with one answer for every fault: a malformed scope — `extensions` present but not exactly the binding, which the refusal table below admits as `InvalidInput` — is a caller input error and never reaches the binding read; a well-formed scope with no binding, a caller with no live grant and a grant that does not cover the operation answer one fixed `NOT_AUTHORIZED` with no `details` in Connect's admission-deny words; and the grant read takes its own connection lease, never sharing a snapshot with the store call. The guard is the protocol adapter's, not the storage crate's (`2026-11-20-storage-ir-layering.md`), so `RoutedKnowledgeStore` keeps no grant rule; a host that installs it directly skips the guard, and `MindcoreServe` never does.

**The gate order the cohort pins.** After the static capability gate, the responder applies the scope shape check, the marker and ownership conjuncts and the cognition gate, then decodes — and the order differs with the kind of scope op:

- **Shape, then marker, then ownership, then cognition** — the order the pinned cohort applies to the optional `get`/`put` case: `validate_scope_declaration` refuses a present malformed `scope` first; the marker conjunct then answers a `get` or `put` whose payload carries `scope` on a session that did not negotiate `spoke-knowledge-scoped` with wire `op_unsupported`, never a scope it would silently drop; the ownership conjunct answers a non-empty `scope.viewpoint` without `ke-ownership` with wire `op_unsupported`; then the cognition gate. This workspace's evidence covers that order in two parts, and no more: the raw wire tests establish **shape-before-marker** and **marker-before-face** for `get` and `put`; the **ownership conjunct** is established through the typed dialer on the list op, whose required scope makes ownership its only capability conjunct — and because this face advertises no `ke-ownership`, that conjunct always refuses a viewpoint list. The **cognition conjunct**, and ownership on the optional-scope ops, are the cohort's own and are not asserted here.
- **A required-scope query defers one shape failure.** On the list op — and the other required-scope query ops — a scope-declaration failure caused only by the cognition subtree is held as a deferred reject, the cognition gate runs first, and the reject is answered after it. Every other baseline shape failure still answers immediately. The marker conjunct never applies to these ops, since their `scope` is required rather than optional.
- **Decode sits between two different probes.** A payload that declares a `scope` is decoded before the ports-presence check, so a malformed scoped payload answers `INVALID_INPUT` even on a host with no ports face at all. A payload without `scope` keeps the earlier order: the ports-presence check runs first, its decode failure answers next, and only a decodable call reaches `serve_knowledge_op`, which probes `as_scoped_knowledge()` before the plain knowledge face and answers `op_unsupported` when neither exists.

Serving follows that probe: the peer, then the serve budget, then admission, then the request's scope compared with the admitted one (`scope_matches_admission` on `scope_id` and `viewpoint`, then `effective_scope` for widening), and only then the store. A refusal at any step above the store leaves the store untouched.

`list` names the admitted `scope_id` and `viewpoint`, and Connect bounds the request by the admitted scope before calling the store. `get` and `put` carry the optional `scope` member, with the negotiable `spoke-knowledge-scoped` marker saying the responder honours it: a request that names a scope on a responder without the marker is refused as unsupported — wire `op_unsupported`, `CapabilityPortMissing` in the Rust dialer — and never served from a default collection, because a dropped scope would land the read or write in a collection the caller never named. The scoped adapter binds the admitted Mind's collection on every statement. Within it, entry-id, entry-type, source-id and viewpoint filters use SPOKE's knowledge predicate (including owner-private disclosure); an explicit empty set matches nothing. The face does not serve cognition, timeline or extension-based selection; refuse unsupported constraints rather than silently ignoring them. List results are in `entry_id` order. The host admission callback validates the scope it returns with `mindcore_sqlite::validate_admission_scope` before returning it: Connect's list merge keeps only the request's cognition selection, so an admitted cognition selection reaches the collection query unless it is refused at admission. A served list reads at most `SERVED_KNOWLEDGE_LIST_LIMIT` (512) **live** rows of the admitted Mind's collection — the live predicate rides in the statement — and refuses a larger live set with `InternalError` naming the bound; the bound applies before disclosure filtering and never truncates silently. A retired row therefore never consumes list budget.

The admitted Mind's grants read/write knowledge access within its scope, not unconstrained access to the database. `put` checks the proposed payload and any existing row against the admitted constraints on the same `BEGIN IMMEDIATE` transaction, before exposing a revision or committing a change. A missing expected revision keeps create-only semantics; a supplied one performs compare-and-swap through the common store. A hidden existing row is never overwritten, and hidden entry data/revisions are never returned. No operation probes another collection.

| Refusal | Result |
|---|---|
| Required negotiated family, conditional ownership flag or serving face missing | Wire `op_unsupported`, exposed by the Rust dialer as `CapabilityPortMissing` with `details.wire_code`. |
| Peer unadmitted, or a request names or widens another Mind's scope | `NotAuthorized` (`NOT_AUTHORIZED`), no target details. |
| Host admission returns an unsupported selection | `NotAuthorized`, no target details: refused at admission before Connect merges the scope, so the store is never reached. |
| `get`/`put` carry a `scope` the responder's negotiated marker does not cover | Wire `op_unsupported` (`CapabilityPortMissing` in the Rust dialer): refused, never silently dropped. |
| Malformed scope/payload, or a caller-declared (request) scope with an unsupported selection | `InvalidInput`; the unsupported-selection case is refused at the store. The responder's earlier payload-dependent gates still apply. |
| Get id absent or hidden within the admitted Mind's collection | One generic `KnowledgeEntryNotFound`. An out-of-scope put is `NotAuthorized`. |
| Admitted create hits an existing visible id; admitted update carries a stale/missing stored revision | `KnowledgeEntryAlreadyExists`; `StoredRevisionStale`, respectively. Preserve backend codes; storage failures are `InternalError`. |

**The two contract obligations.** The authorization rests on two rules of Connect's that this workspace does not own: an admitted extension namespace overwrites a requested one, and — the half the first rule depends on — a request's extensions pass through unchanged when the admitted scope carries none. Both are verified against the responder's merge and neither is enforced here. Two signed loopbacks in `crates/mindcore-runtime/tests/loopback.rs` are the contract's adversarial tests, and they trip the first rule: a peer-supplied namespace must not decide the caller, and no answer may carry the binding. A cohort that merged extensions the other way would fail them.

- `a_peer_supplied_caller_namespace_does_not_override_the_admitted_caller`. A peer whose grant covers `knowledge_read` only sends list, get and put carrying `"extensions": {"mindcore_caller": {"principal": <another principal>}}` in its own request scope. List and get succeed on its own grant; put answers the fixed `NOT_AUTHORIZED` and writes nothing, while the named principal's own peer then creates the same entry. The no-scope put it also sends proves the admission boundary, not the binding rule: a missing selector reaches the callback as the empty id, so `admitted_mind` refuses before any scope is constructed or bound. It is a control for "no request scope still refuses", and the merge behaviour is tripped only by the forged-scope calls above.
- `no_wire_response_carries_the_caller`. Every answer to both peers — list, get, put, the refusals above, an absent entry, a widening scope and an unadmitted or unknown Mind — is serialized whole and asserted to name neither principal id nor the `mindcore_caller` namespace.

**One guarded scoped put.** The scoped put has exactly one boundary: the guarded method,
`put_scoped_knowledge_entry_guarded(scope, entry, expected_base_revision, guard)`, on the configured
port and on its wrapped store (`ScopedKnowledgeTx` / `ScopedKnowledgePortInTx`). The guarded boundary
owns the transaction (`BEGIN IMMEDIATE`), runs the ordinary order — the scope's shape, the caller's own
live grant, the wrapped store's put body and its receipt — and gives the caller one object-safe seam
inside it: `ScopedPutGuard::before` runs before the row is written (it may change the entry or refuse),
`after` runs once the row is written and before the commit. Any guard rejection — from `before`, from
`after`, or from the body — rolls the whole transaction back: the owner row, the claim and the records
commit together or not at all. A re-anchor whose head moved under the write refuses `HEAD_MOVED` in
`after` and takes the same rollback path — the owner write never lands, so there is nothing to undo
afterwards. The stored entry is the receipt.

**The ordinary row put delegates to that method; the guarded entry supplies the guard.**
`ScopedKnowledgePort::put_scoped_knowledge_entry` — for every non-document entry — calls the guarded
method with `NoGuard`, which inspects nothing. A transaction-capable caller enters the same method with
its own guard: the review flow's re-anchor passes `ReanchorGuard`, and its policy, audit or refusal
runs inside the boundary's transaction beside the ordinary order. A wrapper implements the guarded
method and must forward the ordinary entry to it; there is no ordinary-only implementation and no
second in-transaction writer.

**Documents take the gate path; guarded transactions are for rows.** A document is not a row: the write
gate is its only writer, it stamps its own intent and receipt, and it cannot join a caller's
transaction. The ordinary put therefore routes a document to `SplitKnowledgePort`'s document branch
exactly as before, and the guarded method refuses a document-typed entry
(`DOCUMENT_IN_TRANSACTION`) — the re-anchor's owner is always a row. This is the one inherent
exception to the single-boundary rule, and it is a routing exception, not a second row writer.

### Extension carriers

**One namespace, one shape.** The read carriers ride `scope.extensions.mindcore`, the same product
namespace the write path carries its intent in. `validate_admission_scope` admits exactly two
namespaces on a scope: the caller binding `mindcore_caller` and `mindcore` with its closed member set
`view_levels`, `span_handles`, `document_ref`, `outline_cursor`. Every other namespace, and every other member inside
either one, is `INVALID_INPUT` before a statement runs; `mindcore` values are checked as a shape only
and the protocol adapter refuses a layer, handle or reference it cannot serve by name. A no-hint scope
is admitted and answered exactly as before, so the carriers are additive.

**The layer set is explicit.** `port.scope.list_knowledge_entries` reads `view_levels` — a set drawn
from `l0` and `l1` — and writes the requested layer on each document-backed item's
`extensions.mindcore`: a `card` (the L0 view), an `outline` (the L1 view, with a complete pinned
`SectionHandle` per section) or both, always with `layers` naming what the item carries and the
document's immutable version as its `revision`. A list never recurses into a container, and `l2` on a
list is refused `INVALID_INPUT {reason: "VIEW_LAYER_UNSUPPORTED"}` rather than downgraded. The card
and outline are filtered by the same SPOKE scope predicate as the rows — `entry_ids`, `entry_types`,
`source_id` and `viewpoint` — so a document the rows were filtered out of never receives a
synthesized card, outline or appended entry; an unsupported `span_handles`/`document_ref` selection
is `MEMBER_UNSUPPORTED`.

**An outline cursor is a pinned continuation.** `extensions.mindcore.outline_cursor` is
`{document_ref: {collection, entry_id}, version, after}` — list-only, `l1`-only. It resumes that
document's outline at exactly `version`, starting after section `after`, even when the head has
advanced; the item's `revision` is that same pinned version, so the enclosing item and every handle
describe one immutable version and the next page takes `outline.continuation` as its new `after`. A
cursor without `l1` is `OUTLINE_CURSOR_REQUIRES_L1`; `l0` alongside `l1` and a cursor is
`OUTLINE_CURSOR_MIXED_SELECTION`, because the card is the head while the cursor is a pin and one
answer cannot carry both; a cursor naming a document the filtered list does not serve is
`OUTLINE_CURSOR_TARGET_ABSENT`; and a pin no longer admitted by the layered read is refused rather
than silently replaced by the head's first page.

**Spans are pinned.** `port.knowledge.get` reads `span_handles` and answers `extensions.mindcore.spans`
— text, section id, document version, byte range and digest per handle — hydrated at exactly the
version the handle names, so a commit after the outline leaves the bytes at the pinned version and
never answers `ViewStale`. Every handle must name the document the get reads: its `(collection,
entry_id)` is the `document_ref` when one is named and the primary Mind collection plus the requested
id otherwise, so a handle for any other admitted document — a sibling or a shared one — is
`INVALID_INPUT {reason: "SPAN_HANDLE_MISMATCH"}` and its text never travels under the allowed entry;
a span read on a non-document entry is `SPAN_TARGET_NOT_DOCUMENT`. An `l2` get without handles is
`SPAN_SELECTION_REQUIRED`; an `l0`/`l1` get is `VIEW_LAYER_UNSUPPORTED`.

**A qualified read names its collection.** `extensions.mindcore.document_ref {collection, entry_id}`
addresses a document in any collection of the caller's admitted read set. The primary Mind collection
keeps the claim route; any other collection is admitted through the same candidate derivation the
layered read uses (grant, admitted set, disclosure), and a collection outside that set answers
absent-like. Search results and pinned handles already carry the same `document_ref` shape, so one
spelling addresses a result everywhere. An unqualified get still resolves only the primary collection.

**`read_container_view` is the reachable container receiver.** `tools.mindcore.read_container_view`
takes `{scope_id, path, layers, collection?, after?}` with `l0` and `l1` only: the derived L0 card
and the bounded L1 direct-child navigation (id, canonical path, kind, version, continuation), never a
child body, never a fabricated container version and never the authorization fingerprint.
`collection?` selects an admitted shared collection — the primary Mind collection is the default —
and `after?` resumes the L1 continuation where a previous answer stopped. The scope is required — a
caller with several Minds has no default — and the call runs the knowledge face's own admission and
`knowledge_read` grant. `l2` on a container is `VIEW_LAYER_UNSUPPORTED`. The candidate scan is one
indexed `(collection, path, entry_id)` range over the requested container's subtree (migration
0019), never the whole collection; the direct-child predicate excludes descendants inside that
range, the keyset is `(path, entry_id)`, and rows are paged in bounded raw windows whose disclosure
is applied after the page, so hidden children neither fill a requested window nor stop the scan
before a later admitted child. The card's exact child count and kind aggregate over the container's
**direct admitted children**, but deriving that set scans the container's indexed subtree and filters
deep paths, so one container call costs O(subtree entries) — the page rows themselves remain
bounded windows, and no whole-collection scan occurs. A container with a very large subtree pays
that scan until maintained per-container metadata replaces it.

**The peer learns the features at hello.** A composed knowledge face writes
`extensions.mindcore.features` into the manifest it signs: `knowledge.view_levels`,
`knowledge.span_handles`, `knowledge.document_ref`, `knowledge.read_container_view`,
`knowledge.source_anchor`, `knowledge.write_receipt`, `knowledge.spec_delete`, `knowledge.history`,
`knowledge.assemble_mind_frame` and the M22 peer batch carrier `batch`. A peer that requires a
carrier therefore never has to tell an omission from a refusal.

The write/recovery contract behind these tools — the released intent key, receipt lookup, retry and
Git operation identity — is [`knowledge-write-entry.md`](knowledge-write-entry.md); this chapter
only states what the peer-visible tools add.

**The receipt, delete, history, frame and batch tools add no writer and no read semantics.**
`tools.mindcore.knowledge_write_receipt {scope_id, request_id, digest?}` runs the internal decider
(`entry::receipt`) behind the same `knowledge_write`+`knowledge_read` grant a put needs; it answers
`committed`, `incomplete`, `in_flight` or `unknown`. A request recorded under another Mind answers
exactly what a never-seen id answers — `unknown`, unchanged, before any digest is judged — so the
lookup is no oracle for another Mind's operations; a request recorded under the queried Mind with a
mismatched digest is `IDEMPOTENCY_CONFLICT`. An omitted digest is absent from the answer, never a
null.
`tools.mindcore.delete_knowledge_document {scope_id, document_ref, request_id}` calls the same gate
a document put calls and appends the same tombstone; it answers one uniform
`KnowledgeEntryNotFound` for an absent or already tombstoned id, the tombstone projection
(`status: deleted`, canonical name, no sections) at its new revision for a live target, and the
original answer for a repeated request id. A retry that observes the tombstone reconciles the
recorded intent and answers the first call's receipt; a concurrent retry may instead observe the
write still in flight and is answered as retryable, never as a second success, so a client retries
once the pair has settled. A target another request has already deleted answers the uniform absence
— never an unsettled resend — and a same-id resend on a live target re-enters the retry. The intent key is `(collection, principal_id, request_id)` — the write's
own Mind, not the principal alone — so a request id recorded under another Mind is invisible to
this Mind's gate and receipt lookup: a foreign id takes the same authorized path as a never-used
one, only a same-Mind intent can conflict, and the receipt under the caller id finds this Mind's
committed delete. A different id on this Mind is a distinct delete and stays absent.
`tools.mindcore.knowledge_publish_batch {scope_id, batch_id, family: documents, correction_round,
items[{item_id, request_id, entry, collection?, base?, document?}], item_list_digest,
dependencies?}` is the M22 peer batch carrier: every item's request id must be the identity's derived
id, the declared list digest must equal `documents_declared_digest` over the submitted list (another
digest conflicts), and the answer is the `BatchReceipt` `batch::documents` derives. The carrier's
canonical form — `request_id = "b." + lowercase hex sha256 over the JCS object
{"batch_id","scope_id","family","correction_round","item_id"}`; the item-list digest from
`item_list_digest` over each item's `{position,item_id,digest,skip}`, where the item digest is the
document-write request digest — is reachable without reimplementing it:
`tools.mindcore.knowledge_batch_identity` takes the same identity and item list (without the derived
fields) and answers each item's `request_id` and the `item_list_digest`, so any peer constructs the
submit request from the endpoint. The other families keep the single-item face. A declaration is
one Mind's: uniqueness and every ownership/intent lookup and reclamation are scoped by
`(principal, scope)` / the target Mind, so another Mind's intent under the same request id neither
binds this declaration nor is reclaimed by its transfer.

**Pre-upgrade decisions survive the key move.** A batch decided before the operation id became
Mind-scoped keeps its durable decision (and later its settled record) under the legacy
principal-wide id. The gate, the receipt decider and the sweeper follow that existing decision when
the scoped ref holds none — but only when the legacy record's own targets name the asking Mind's
collection, since the legacy id is principal-wide and another Mind may have decided under the same
caller id. A foreground replay resolves its owned legacy decision and settles it in the same call
(`settle_receipt`), so it answers terminal instead of staying in flight for a sweeper pass; new
batches write the scoped id.
`tools.mindcore.knowledge_history_get {scope_id,
document_ref, revision}` is `MindHistoryReads::history` — the M23 qualified read under the same
admitted read set and disclosure rule — and answers
`{entity_id, entity_kind: knowledge_entry, collection, revision, deleted, bytes}`; a version the
admitted scope cannot see is absent-like. `tools.mindcore.assemble_mind_frame` takes the complete
replay request (mind, memory request, counterparty, scene, collection, query text and optional
vector, `k`/`per_document_cap`, budget, explicit `now`, optional watermark and `host_ext`) and calls
the pinned `assemble_mind_frame`; the tokenizer is the canonical byte-length function and no
`RetrievalMod` is injected, and the `host_ext` audit, admission, snapshot and release checks are the
kernel's. The qualified history answers absent after the gate removes a deleted document's
disclosure row (M23a), so a tombstone's replay is its delete receipt and version chain, not a
row-admitted history read.

**An anchor names its bytes.** `source_anchor.extensions.mindcore` carries
`{document_ref, version, section_id, byte_start, byte_end, span_digest}`. The Fact put already requires
that namespace (`fact_put_needs_anchor`); `mindcore_runtime::spoke::carrier::SourceAnchorCarrier` is its reader,
and its `handle()` is the pinned handle whose hydration must hash to `span_digest`.

**The frame carrier keeps the split.** The frame's carrier is its serialization
(`mindcore_spi::frame_binding`): the hard part travels in `m1` and the soft-procedure part in
`m1_proc`, with `completeness_flags.token_meter` reporting `m1_hard` and `m1_proc` separately. A
Phase 1A frame carries no `m1_proc` and decodes as an empty procedure part, never as a hard one.

### History

The `spoke-history` family publishes two operations over the same signed session: `history.revisions.get` returns a `RevisionSnapshot`, `history.revisions.prune` returns `HistoryPruneResult { deleted, floor_revision }` where `floor_revision` is the local report's floor.

The history face is composed when `ServeFaces.history` is true: `MindcoreServe::surface` installs one `RemoteHistoryService` — `HistoryPortService` over `mindcore_runtime::spoke::MindHistoryPort` and Connect's durable dedup store — and `MindPorts::as_history` answers it, so both operations are served per Mind. The same flag advertises `spoke-history`, and with it false both ops keep the dispatch-deny answer — raw wire `capability_missing`, which the Rust dialer surfaces as `CapabilityPortMissing` with `details.wire_code`. `ServeFaces.history` requires `ServeFaces.knowledge`, because both ops admit through that face's steps; `history` without `knowledge` is an assembly `InvalidInput` refusal before any port or registration exists.

One store fills two port roles: `RoutedKnowledgeStore` implements `spoke_operations::HistoryPort` beside `ScopedKnowledgePort`, so no second store module exists and the runtime owns no second history implementation — only the dedup record beside it. The face's admission is the knowledge callback's steps one to three, installed as a `ScopedHistoryAdmission` — `Arc<dyn Fn(&str, Option<&str>) -> SpokeResult<(Principal, Scope)>>`: the authenticated peer id **and** the request's scope selector, answering the `Principal` and the admitted `Scope` — rather than the peer-only `HistoryAdmission`, and its body is the host's peer mapping, then `admitted_mind` over the selector, and then it **stops**. The returned scope carries the Mind and nothing else — no caller binding, no extension namespace — because Connect compares a present request scope with the admitted scope for wire equality before it calls the port, and a binding the request cannot reproduce would refuse every scoped call. A peer the host mapping or the Mind admission rejects gets that callback's refusal, and a peer the admission lets through can therefore replay and prune exactly the scope it reads and writes through `port.knowledge.*`. Connect's own pre-port comparison still answers `NOT_FOUND` on a replayed get and `NOT_AUTHORIZED` on a prune whose declared scope is not the admitted one, the dedup claim answers a recorded outcome before the port, and the port re-applies `RoutedKnowledgeStore::admit` as its own guard.

**The per-operation grant rule.** `mindcore_runtime::spoke::MindHistoryPort` is the enforcement point: the one `HistoryPort` the face installs, wrapping the routed store's own `HistoryPort` impl. Each method authorizes on the admitted `Principal` — the trait carries it, so history needs no `Scope.extensions` binding — by reading that caller's own live grant in the Mind's space, then calls the wrapped port:

| Operation | One live grant in the Mind's space must cover | Because |
|---|---|---|
| `history.revisions.get` | `knowledge_read` | it replays a knowledge entry's revision, the equivalent of a knowledge get |
| `history.revisions.prune` | `knowledge_write` **and** `knowledge_read`, on one grant | it writes, and it is the destructive companion of a knowledge put whose anchor read passes through `get` |

Requirements never union across grants, as on the knowledge face, and the grant read takes its own connection lease without sharing a snapshot with the port call — the same recorded window (`I-000154`). The prune's dedup claim is not on this path: Connect admits the Mind, claims through `lookup`, and only then calls this port, so a refused prune settles its claim with the refusal and never reaches the store. A caller the port refuses therefore deletes nothing and replays nothing. The two faces' **authorization** refusals are one value byte for byte: `MindHistoryPort` delegates to the knowledge face's `authorize_knowledge`, so code, message and absent `details` are the knowledge put's or get's own answer for the equivalent access.

**Admission refusals are not byte-identical across the two faces.** Connect's knowledge branch replaces every admission `Reject` with its own constant — `NOT_AUTHORIZED`, `knowledge scope not authorized`, no `details` — while its history branch returns the callback's `Reject` verbatim. The **Mind-admission** cases are where that differs in text: an unknown Mind, an unadmitted Mind and a frozen Mind the caller holds no grant in all produce the runtime's own `NOT_AUTHORIZED`, `the caller is not admitted to the named mind`, no `details`, and within the history face those three are byte-identical to each other. Across the two families they share the code and the absence of `details` and differ in the message, so a refusal's text is not a stable cross-family contract; the code, that absence and the unreached port are. Two other callback outcomes are not that Mind-admission value and are not claimed to be: the shared callback first returns the host's `principals` rejection **unchanged** — the host's own code and message, which this runtime neither rewrites nor compares — and an unexpected storage fault inside the admission leaves through a separate fault channel, Connect answering that request with its own `INTERNAL_ERROR`; neither reaches a port either.

Coverage is `knowledge_entry` alone, because the store keeps no relation revision table. Any other `entity_kind` answers `HISTORY_ENTITY_UNSUPPORTED` after admission and before any statement. The entity's own disclosure rules apply unchanged: a missing, a retired and a peer-hidden row are one `NOT_FOUND` on get and on prune, so neither op tells a peer admitted to the collection which of the three it asked for — the concealment answers reuse the absence constructor, so code, message shape and `details` are equal by construction. Get checks two payloads, because visibility is a payload property: the live row decides existence and retirement, and the replayed entry is then held to the same admitted scope, so a revision whose own disclosure, viewpoint, source or entry-type fields fall outside that scope answers the same `NOT_FOUND` with no snapshot. Both ops run in one transaction — a read for get, one `BEGIN IMMEDIATE` covering the permission read and the delete for prune — and every answer passes through the same storage-failure generalization as the knowledge face, so no table or column name reaches a peer.

`RevisionSnapshot` carries `schema_version` `1`, `entity_kind` `knowledge_entry`, the requested `entity_id` and `revision`, `extensions = {}`, and the replayed entry as `snapshot`: the stored entry travels as entity data, so its timestamps keep their stored spelling and a second replay is byte-equal.

| Refusal | `details` |
|---|---|
| `entity_kind` other than `knowledge_entry` | `HISTORY_ENTITY_UNSUPPORTED` with exactly `entity_kind`, the requested kind |
| Revision below the entry's persisted floor | `HISTORY_TRUNCATED` with exactly `floor_revision`, an integer ≥ 0 |
| Revision `0`, above the live revision, or unassigned to the entry | `NOT_FOUND`, none |
| Missing, retired or peer-hidden row on get or on prune | `NOT_FOUND`, none |
| `keep == 0` | `INVALID_INPUT`, none; refused by the port, since Connect's decoder admits `0` |
| Malformed payload, or a prune integer outside the JCS exact-integer range | `INVALID_INPUT` with `details.op` |
| A fault the work could not carry out — a statement that could not run on the grant read, the route or the checkpoint reads, a commit that did not land, or a contradicted history gap | `OUTCOME_UNCERTAIN` with `retry_class: "uncertain"`; the fault is not settled as the key's outcome and the claim is released, so a retry once the fault clears executes — provided that release succeeded, since a failed delete leaves the claim and the key answers `RECEIPT_EXPIRED` |
| Same `idempotency_key` with a different payload digest, when a recorded outcome exists to compare | `IDEMPOTENCY_CONFLICT`, none |
| A claim with no outcome — another caller's live claim, one whose process never settled, or a fresh key its principal had no quota to claim (4096 rows already held by that principal in the collection's namespace) | `RECEIPT_EXPIRED`, none; the prune is not re-executed |
| The Mind admission refuses — unknown Mind, unadmitted Mind, frozen Mind without a grant | `NOT_AUTHORIZED`, none; the runtime's Mind-admission message, returned verbatim by Connect's history branch, and neither the port nor the dedup claim is reached |

A key that is both a retained claim and a same-key different-payload retry answers `RECEIPT_EXPIRED`: there is no recorded outcome to conflict with, and the claim wins.

`HISTORY_NOT_RETAINED` is never answered: every revision at or above the floor is rebuilt from the next checkpoint or the live row, and a contradicted gap is storage corruption, not a retention gap.

Prune is deduplicated by Connect's recorded-outcome store, keyed by `(op, effective scope, requester principal id, idempotency_key)` and holding the request digest plus the settled outcome. The face composes `crates/mindcore-runtime/src/history_dedup.rs`'s `SqliteHistoryDedupStore` through `HistoryPortService::with_dedup_store`, over the same connection handle and database file as the knowledge store — one store, one connection, one process. A host therefore gets the durable store, not the released in-memory default, and no `ServeFaces` field selects between them.

`history_dedup` keys each row by the admitted Mind's registered collection and the retry identity, in two columns under the composite primary key `(namespace, key)`. The store takes no namespace at construction: `namespace_of` parses the key as a JSON array, reads its second member's string `scope_id` — the effective scope, which is the Mind — and resolves that Mind's collection through `mindcore_sqlite::minds::registered_collection` on every `lookup` and `record`. A key that is not a JSON array, one whose second member is not an object carrying a string `scope_id`, and one whose Mind has no registry row all fail closed: no namespace resolves, so the lookup answers `Evicted`, no row is claimed and no prune runs. That parse is the boundary, not a canonicality check: it does not compare the key with the canonical serialization, so a differently spelled or otherwise non-canonical tuple whose second member still names a registered Mind resolves a namespace and is claimed like any other. Connect generates the key from its own canonical tuple, so a peer cannot construct one through the wire; strengthening the parse is a separate question tracked as `I-000163` and is not this contract. A framed string cannot carry the namespace: a collection name is arbitrary, so any separator would let two `(collection, key)` pairs collide. Two Minds on one database can share a wire scope, a principal and an idempotency key while reading different collections; the namespace keeps the second from replaying or refusing the first's prunes, and a same-collection retry replays exactly as before. Resolving per call rather than at assembly also means a Mind created after the surface was built is deduplicated from its first prune and needs no reassembly.

A third column, `principal`, carries the requester the key names — the third member of Connect's canonical `[op, effective_scope, principal_id, idempotency_key]` tuple. Each `(namespace, principal)` pair is bounded at 4096 rows, claims included. `lookup` claims the key by inserting the row before the port runs and `record` upserts the digest and the settled outcome into it, so the claim, the port call and the record each take and release the store's one connection in turn. Within one process Connect's default keyed single-flight still serializes same-key callers, which then replay the recorded outcome. A **settled outcome** is an execution result the prune reached — success, or one of the refusals that are decisions (`NOT_AUTHORIZED`, `NOT_FOUND`, `HISTORY_TRUNCATED`, `HISTORY_ENTITY_UNSUPPORTED`, `INVALID_INPUT`). A **storage fault** is not settled: `INTERNAL_ERROR` is the served path's whole fault vocabulary, so `is_storage_fault` reads that code and refuses the row, the claim is deleted so the key is claimable again, and the caller is answered `OUTCOME_UNCERTAIN` rather than a recorded fault. The rule reads the code, never the message text, and a code outside the list is settled and replayed — which keeps one transient failure from becoming this retry identity's permanent answer without ever re-executing a decided refusal. The release is why a faulted key can recover: it leaves no claim for a later `lookup` to answer `RECEIPT_EXPIRED`, so the same `idempotency_key` executes once the fault clears. Recovery therefore follows a release that succeeded, not the fault alone — the delete is an ordinary statement and can fail on the same database, in which case the claim survives and the key keeps answering `RECEIPT_EXPIRED`, the exposure the dead-process case already carries.

**Capacity.** At the bound an unseen key is not inserted: `lookup` answers `Evicted`, so Connect answers `RECEIPT_EXPIRED` and no destructive prune runs, and `record` writes no row that would cross the bound — neither the claim path nor the settle path can grow a quota past it. A key already present is unaffected, so recorded outcomes still replay and claims still refuse at the bound.

The bound is per `(namespace, principal)`, not per database and not per collection alone: every Mind registered to one collection shares that collection's namespace, but each caller holds its own quota inside it, so one high-churn principal can exhaust only its own and never disable prune for another Mind reading the same collection. A different collection has its own namespaces and quotas. Nothing is ever deleted and no clock is read, so a recorded outcome replays for the database's lifetime and no forward host-clock jump can age a live record into a re-executed prune. A caller that exhausts its quota gets refusals for fresh keys rather than a prune the store cannot dedup; recorded outcomes for existing keys keep working, a fresh key becomes available only if the table loses rows, which nothing here does, and a host that needs more headroom raises the cap or recreates the database.

The quota's principal is read the same way: `principal_of` takes the key's third member when it is a string, and any key that does not yield one — an unparsable key, an array too short, a non-string member — is charged to one shared `unknown` bucket rather than to a principal of its own, so such keys cannot mint fresh quotas. That bucket is a quota fallback for the quota only; it does not decide whether a row is claimed, which the namespace parse above does. A key that resolves a namespace but no principal still claims and replays normally under that shared bucket until it is full.

A claim with no outcome answers `RECEIPT_EXPIRED` and never reaches the port. Three states reach it: a port call still in flight, one whose serve loop died before `record`, and — if a release itself fails — a fault that was answered but not cleared. A **fault** is not one of those three by design: the store releases the claim when a settlement fails, the port answers a storage fault, or the outcome read after the claim insert fails, so a key that hit a transient failure is claimable again and executes once the fault clears. That release is best-effort, not a guarantee: a delete that itself fails leaves the claim, and the key then answers `RECEIPT_EXPIRED` exactly as a dead serve loop's claim does — the exposure stated below. Two processes serving one database therefore turn the later same-key caller into a refusal instead of waiting; one serving process per database stays the host obligation.

**Dedup consequence:** a fault is retried when its release succeeds; a crash is not. A prune whose serve loop died between its committed port call and `record` leaves a claim with no outcome, so a same-key retry across a restart — or a reassembled surface on the same file — answers `RECEIPT_EXPIRED` and never reaches the port: no checkpoint the original call never saw is deleted. That refusal is the price of at-most-once for the case the process cannot observe, and the retry does not replay the lost `{deleted, floor_revision}` either; closing it needs the retry identity to reach the port, which the released history contract does not pass. A **fault** is the case the process does observe: the store releases the claim before answering `OUTCOME_UNCERTAIN`, so once that release has succeeded the key is claimable again and the retry executes. The release is a delete like any other statement, so it can fail on the same database that just faulted; when it does, the claim survives and the key answers `RECEIPT_EXPIRED` on every later retry — the dead-process exposure above, reached by a different cause. Nothing is lost by that fallback, since the prune may have committed either way, and no answer in this path asserts it did not. The two outcomes therefore differ by cause and are honest in both directions: `OUTCOME_UNCERTAIN` says the outcome is unknown, and `RECEIPT_EXPIRED` says no outcome was recorded — which a crash, and a failed release, each make true.

**Quota consequence:** the bound costs headroom, not history. A recorded outcome replays for the database's lifetime, because nothing deletes and no clock is read, so a same-key retry never becomes a new request by aging — the failure a time-based window introduces, where a forward host-clock jump reclaims unexpired records and lets the destructive prune run again. What the bound does cost is a ceiling per caller: a principal that spends its 4096 rows is refused fresh keys until the host raises the cap or recreates the database, which is a refusal rather than a prune the store cannot dedup. Because the quota is per principal, that ceiling is the noisy caller's own and never another caller's on the same collection.

Because the claim is taken before the port runs, `RECEIPT_EXPIRED` reports one thing only: no recorded outcome for that key. It says nothing about whether the original request executed. Two states reach it — a key already present with no outcome behind it, and a key its principal had no quota to claim — and the caller cannot tell them apart, so neither is a usable distinction.

- **What history remains now** is observable: the entry's persisted `history_floor_revision` and which checkpoints still read. That state tells the caller whether another prune is still needed — nothing more; it does not attribute the floor to any particular request.
- **Whether the original request executed** is not observable. The same claim row covers a port that was never called, a port call still in flight, and a port call whose process died before `record` — and the last two may have committed.

So the answer is not a case distinction a caller can act on, and a caller must not read `RECEIPT_EXPIRED` as proof the prune did not commit. The persisted floor and surviving checkpoints are the only evidence available, and they decide whether re-pruning under any `idempotency_key` is still needed.

Adoption keeps the released in-memory default and its own restart exposure. Adoption has no equivalent permanent-loss replay path, but it is not a guaranteed no-write repeat either. While the source still resolves to the terminal the first call copied and the destination already holds the copy, the create-only CAS and the anchor rules make the retry answer `already_present` or `REVISION_CONFLICT` and write nothing. After a reassembly dropped the record, a source since retired to a different terminal resolves the same request to that new terminal; with `destination_entry_id` omitted the copy is then addressed by the new terminal's id, so the retry writes a second copy. The original copy stays intact and nothing is lost — the repeat is simply not guaranteed to write nothing once the terminal changed and no destination id was supplied.

### Workflow tools

`MindcoreServe` derives served capability ids and tool descriptors from installed faces and handlers; the host supplies identity, transport, allowed peers and non-capability manifest metadata. The runtime's own `MindPorts` / `SessionPorts` answers `as_memory`, `as_scoped_knowledge` when
`ServeFaces.knowledge` composes the knowledge face, `as_knowledge_view` and `as_hydration` for the
standard `spoke-knowledge-view` faces, `as_history` when `ServeFaces.history` composes the history
face over the same routed store, and `as_adoption` when `ServeFaces.adoption` is configured. The Memory service consumes a trusted peer-to-principal mapping and implements the advertised family contract; the runtime does not create fake baseline, reflection or transfer providers. For each accepted transport, register handlers before releasing inbound traffic; `connect_responder` starts its own SPOKE receive task and does not install handlers from the manifest.

The memory face advertises `spoke-memory` whenever a service is attached, and `spoke-memory-transfer` only when that service reports all five §7.29–§7.33 operations through `mindcore_runtime::spoke::ServedMemory::operations`. `RemoteMemoryService` exposes one `invoke` seam and names no operation, so the service itself carries the answer: `ServedMemory` extends it with an operation list whose default is empty, and a bare `RemoteMemoryService` therefore never claims the transfer family. The derivation is the only advertisement list: `face_capabilities` compares [`TRANSFER_OPERATIONS`] against what the service reports, so no host-supplied string can claim a family the bound service cannot show it dispatches.

`mindcore_runtime::spoke::TransferService` is the service this crate binds: `operations()` returns the six operation strings it dispatches — the five §7.29–§7.33 transfers and §7.28 receipt polling (`memory.receipts.get`) — and `invoke` routes each of them to the matching `MemoryAdapter` call over the host's connection handle. `RemoteMemoryService::invoke` hands the service no transaction, so the service is the caller: each op runs in one transaction — `BEGIN IMMEDIATE` for the four mutations, reads for `exports.get` and `receipts.get` — and commits only after the adapter answers `Ready`; a commit whose acknowledgement is lost answers `OUTCOME_UNCERTAIN` rather than claiming either outcome. Any other `memory.*` op is refused as `CAPABILITY_PORT_MISSING`.

**`memory.spaces.create`.** The adapter owns the operation: `MemoryAdapter::create_space` (`crates/mindcore-runtime/src/spoke/control.rs`) implements it and delegates the write to the library's `mindcore_sqlite::minds::create` on the caller's transaction rather than opening a second create path. Routing it is a host's job, not a family this crate binds: the operation is a non-transfer `memory.*` member, so a host's own `ServedMemory` implementation answers it on the same terms as every other non-transfer op — one transaction the service owns, `BEGIN IMMEDIATE`, commit only after `Ready`. This crate binds only `TransferService`, whose six operations do not include it, so on that service `memory.spaces.create` is `CAPABILITY_PORT_MISSING`. In this layer the one place the routing exists is this repository's signed loopback host (`crates/mindcore-runtime/tests/loopback.rs`, `CreateSpaceFace`), which wraps the adapter in exactly that transaction and proves the create over the wire; no shipped surface routes it yet.

The request type makes `space_id` and `idempotency_key` required, and `deny_unknown_fields`; `display_name` is the only member that reaches the space row, and `extensions` is transport metadata that is not stored. `create_space` checks the caller-scoped idempotency probe first (so a replay still answers its retained receipt after a later freeze or policy change), then enforces the host-supplied `CreateAdmission` policy before inspecting whether `space_id` exists:

1. Decode, and project the op so the payload digest binds the request as sent.
2. Idempotency probe first (scoped to `(space_id, principal_id, operation, idempotency_key)`): a retained receipt replays; the same key with another digest is `IDEMPOTENCY_CONFLICT`; an evicted body is `RECEIPT_EXPIRED`.
3. Host-supplied create-admission policy (`MemoryAdapter::with_create_admission`, defaulting to `CreateAdmission::DenyAll`): unless the policy permits `(principal_id, space_id)`, return the fixed undetailed `NOT_AUTHORIZED` admission refusal **before** checking whether `space_id` exists.
4. Existing space check: if a space row exists, require the caller's space-wide live `admin`; without it return the same undetailed `NOT_AUTHORIZED` admission refusal, never the library's `MIND_ALREADY_EXISTS`.
5. Freeze gate, existing space only: `SPACE_FROZEN`.
6. New id: the library's `create` writes the space, the carrier, the registry row and the creator's one default grant row.
7. Existing space under a fresh key: no write to space, grant or revision, and `{space_id, status, created: false, revision}`.
8. The committed receipt on that same transaction, then the ready body.

**Fail-closed create admission (`I-000155`).** `MemoryAdapter::new` installs `CreateAdmission::DenyAll`, so served `memory.spaces.create` refuses every unreceipted `(principal_id, space_id)` with the exact same undetailed `NOT_AUTHORIZED` whether the target id exists or is free. That closes both the occupancy oracle and ungranted id pre-emption by default without changing in-process `mindcore_sqlite::minds::create`. A host that exposes served creation configures an explicit `CreateAdmission::policy` predicate mapping `(principal_id, space_id)` to a decision. For a pair the host policy *permits*, the two outcomes remain distinct as before (`created: true` for a free id, or `NOT_AUTHORIZED` for an existing id without space-wide `admin`), so a host policy must only permit pairs the caller is allowed to create or probe. Because receipts are scoped to `(space_id, principal_id, operation, idempotency_key)`, probing the caller's own receipt before the policy never leaks another principal's space.

The service binds its own `MemoryAdapter::new(false)`: the transfer family reads no reflection policy, so the adapter's reflection flag serves only `describe` and the reflection operations, and no transfer op consults it. What the transferred bundle and chunks must satisfy is `data/transfer-bundle-chunking.md`.

An export bundle never discloses beyond its declared scope. A receipt row carries no subject or placement, so only a whole-space export summarizes the space's receipts; a subject-scoped export omits them, because any receipt summary there would name unrelated operations. A withheld subject contributes no subject-scoped grant summary either: naming its `subject_id` would disclose the withholding and dangle at the target's own verification.

A stored document whose `content.structured` (or a pending `proposed.content.structured`) is an explicit `null` cannot be exported: the pinned content type carries no present null in that member, so `memory.exports.create` refuses with `INVALID_INPUT` and `details.reason = "explicit_null_content_not_transferable"` rather than sealing a changed document, and final staging verification refuses an arriving bundle with the same reason. A `null` nested inside `structured` or inside a cognition record is carried unchanged.

The host's peer resolver supplies the `Principal` from the authenticated responder session, not from arguments. `ToolHandler` receives only JSON arguments, so a handler binds to its responder session (weak reference, no ownership cycle). Missing peer/principal is `NotAuthorized`. Do not share a handler closure bound to one session with a different session. Provider capabilities and `DomainLens` are host inputs. Workflows continue to enforce their own live memory/knowledge grants and settlement boundaries.

The authenticated frame session factory selects tenant authority and document storage from one
repository cache after principal resolution. A session binds the authenticated principal and
provides admitted rule reads, scoped retrieval and authorized memory recall, not a document store.
The workflow ignores caller-supplied frame dependencies when a session is bound.
`tools.mindcore.assemble_mind_frame` is registered, advertised, and dispatched when the frame
composition is wired; it returns the typed frame assembly for the authenticated session.
Frames carry a sorted memory revision snapshot and the presence and digest of ranking vectors, a
digest of the caller's grant rows, the Knowledge revision, projection cursors and the supplied time.
An optional watermark requests replay and a moved watermark is refused. Before
returning either a normal or halted frame, the workflow repeats admission, rule reads and memory
recall and refuses a changed snapshot. These are separate reads, not an atomic cross-store release:
changes after their respective checks can race the return. Without a trusted Fact verifier, admitted
hard-rule Facts refuse the frame; without a trusted Memory verifier, unverified Memory is excluded
and reported. `truncated` carries budget-dropped items plus fixed `unavailable:*` capability markers
(the frame ADR lists the exact seeded values), not per-item absence signals.
The authenticated host supplies the trusted authorization clock when constructing a frame session.
Admission, each Memory read and release revalidation query that clock at their operation boundaries,
independently of the caller's assembly timestamp. The watermark records the caller's timestamp;
the authorization instant is not part of the frame, wire representation, or replay identity.
Current admission and release checks still enforce live grant expiry and revocation. The host must
not let a frame caller control the authorization clock.
For section-level `supersedes_index` edges, a target outside the visible section inventory,
including a missing target in the same collection, is dropped and its source remains applicable.
Structural conflicts are reported independently; declared-key conflicts group only sections that
survive structural suppression and conflicts.

Connect owns the signed `{ "arguments": {…} }` request and `{ "result": … }` success wrappers. The following keys define closed argument objects; `request` and `target` use the corresponding existing SPOKE DTOs. Results use the listed fields and snake-case branch tags:

| Capability id and op | Arguments | Result |
|---|---|---|
| `tools.mindcore.recall_context` | `request` (`MemoryRecallRequest`), positive integer `max_tokens` | `{records, knowledge, tokens_used}` |
| `tools.mindcore.absorb` | `request` (`MemoryCaptureRequest`) | Array of `{status, candidate_id}` with `status` = `pending`, `dropped`, or `settled` (adds `record_ids`) |
| `tools.mindcore.absorb_pending` (registered when `providers.reasoner` is `Some`) | `space_id`, `subject_id`, `idempotency_key`, optional `context`, `max_candidates` (default 32, 1..=256), opaque `cursor`, `skip_escalated` (default false) | `{items, has_more, next_cursor}`; each item carries `status` (`pending`, `dropped`, `settled`), `candidate_id`, optional `record_ids`, and optional `escalation` (`candidate_id`, `rationale`, `cited_record_ids`) |
| `tools.mindcore.consolidate` (registered when `providers.reasoner` is `Some`) | `space_id`, `subject_id`, `idempotency_key`, optional `context`, `max_records` (default 32, 1..=256), `target` (`knowledge`, `cognition`, `both`; default `both`), opaque `cursor` | The `ConsolidateReport` JSON `{items, settled_knowledge_ids, superseded_knowledge_ids, settled_cognition_ids, escalations, has_more, replayed, next_cursor}` |
| `tools.mindcore.deliberate` | `space_id`, `subject_id`, `target`, `evidence` (`[{id, text}]`), positive integer `timeout_ms` | `{status, verdict, judgment}` with `status` = `no_change`, `needs_review` (adds `draft`), or `settled` (adds `record`, `mind_state_version`) |
| `tools.mindcore.read_cognition` | `space_id` | `{carrier_revision, records, mind_state}`; a Mind that has judged nothing answers `records: []` and a null `mind_state` |
| `tools.mindcore.assemble_mind_frame` | Complete `FrameArguments` (`request` / `watermark` / session-bound inputs) | Typed assembled frame payload |
| `tools.mindcore.read_container_view` | `scope_id`, container path and layer arguments | Container view payload |
| `tools.mindcore.knowledge_write_receipt` | `scope_id`, `request_id`, optional `digest` | Write-receipt decider result |
| `tools.mindcore.delete_knowledge_document` | `scope_id`, `document_ref`, `request_id` | Tombstone / replay outcome |
| `tools.mindcore.knowledge_history_get` | `scope_id`, document and revision selectors | Scoped history revision payload |
| `tools.mindcore.knowledge_publish_batch` | `scope_id`, `batch_id`, `family: documents`, `correction_round`, items | Batch publish outcome |
| `tools.mindcore.knowledge_batch_identity` | Same batch identity and item list without derived fields | Canonical batch identity digest |
| `knowledge.adopt` (capability `spoke-knowledge-adoption`, which requires `spoke-knowledge`; composed when `ServeFaces.adoption` is configured) | `source_scope_id`, `source_entry_id`, positive integer `source_revision`, `destination_scope_id`, optional `destination_entry_id`, `idempotency_key`, optional `extensions` | `{outcome, entry}` with `outcome` = `adopted` or `already_present`; `entry` is the stored copy either way |

`deliberate` takes no `holder`: the Mind's registry row names the carrier, and a peer that still
sends the retired member is refused `InvalidInput` by the closed object. Every served argument
object names a Mind through `space_id` and never a collection, a carrier or a principal.

`tools.mindcore.absorb_pending` and `tools.mindcore.consolidate` are registered and advertised
whenever `providers.reasoner` is `Some` (neither is gated on the `deliberation` feature); a
reasoner-free surface omits them together with `tools.mindcore.deliberate` and `spoke-judgment`.
Their handlers open an authenticated `Mind` handle over the served store, repositories, providers,
and journal publisher and delegate to `Mind::absorb_pending` / `Mind::consolidate`, so they inherit
the same live ACL, cursor, escalation, replay, Write Lint, and write-mode rules as the in-process
facade with no duplicated workflow logic. `tools.mindcore.absorb_pending`'s `next_cursor` is an
opaque continuation token bound to `(space_id, subject_id, context)` and the last returned
candidate's `(created_at, candidate_id)`, so it remains valid after a page settles or escalates
candidates; a malformed or cross-scope cursor is refused `CURSOR_INVALID`.

An `absorb` run that updates a record and dismisses its candidate stages two intents in one transaction, the record update and the candidate dismissal, then collects the settled revisions from each staged intent's own result: a revision is yielded only for a record id the result names. The dismissal leg's result names no record, so only the update leg's result yields a revision; walking both legs adds nothing from the dismissal.

**The deliberation judgment.** Every successful `deliberate` response carries a required top-level `judgment` beside `status`, `verdict` and that branch's own members. The projection — target, revision-pinned evidence, outcome, basis, `judgment_id` identity and `created_at` — is [`mind-model.md`](mind-model.md)'s; this page owns only what the seam does with it. The workflow builds and validates the judgment in `crates/mindcore-spi/src/judgment.rs` and the tool boundary forwards it unchanged. A judgment the released validator refuses never reaches the wire: the call answers `InternalError` with `details.kind = "judgment_projection"` and no `retry_class`, and on the `settled` branch that check runs before the cognition record is committed, so a projection defect writes nothing. `spoke-judgment` is advertised exactly when `tools.mindcore.deliberate` is in the final registration list: the family has no operation of its own and gates nothing, so a surface that serves no `deliberate` advertises none.

An `absorb` replay reports what an earlier run of the same capture recorded for each consumed candidate. A candidate consumed by the update leg's dismissal is the one consumption whose result names no record, so the binding reads the update leg's own receipt — keyed by the capture key, the candidate id and `update` — for the record id: a committed receipt reports `settled` with that id and an absent one reports `dropped`. Capture and update receipts are rows of one table under one aged policy, and the binding has no per-operation retention branch; the capture receipt is minted first, so an aged-out capture receipt refuses the replay before an aged-out update receipt could be read.

The workflow tools that reach knowledge are `deliberate`'s carrier admission, `recall_context`'s knowledge slot, and `consolidate`'s distillation writes; `absorb` and `absorb_pending` consult no knowledge collection. Deliberation settles onto exactly one carrier entry, so the Mind the request names decides it: `space_id` is resolved through the Mind's registry row on the caller's transaction (`MemoryWorkflowBinding::carrier_collection`), and a binding an in-process facade opened may pin its own Mind first. Both readers — the carrier write and the recall slot — resolve through that one lookup, so no workflow consumer can reach a collection other than the admitted Mind's. Adoption resolves its destination from the same registry row after admission: it is the admitted Mind's registered collection, so a copy it writes is one the same peer reads back through that Mind's `knowledge.get`. A `space_id` with no registry row is the admission refusal, before any carrier access: one `NOT_AUTHORIZED` carrying a fixed message and no `details`, so it never reveals whether a Mind exists. The row never substitutes for a live grant — every carrier write and knowledge read still re-derives the caller's own grants on its own transaction. Recall's slot is independent of the memory page and best effort for the row and the grant: a missing row, or a missing live `knowledge_read` grant in the request's space, returns the memory result with `knowledge: []`, never a refusal. That tolerance covers the row and the grant only — a grant-store read or collection-list failure is not converted into an empty slot; it propagates and fails the recall. With both the row and the grant the slot lists only the admitted Mind's collection under the same disclosure predicate as the served knowledge list, so an `owner`-private entry never reaches the pack. The registry row is the workflow collection allowlist: `create` writes it, it is not read from the wire, and no served argument names a collection, so a peer cannot select one or change a mapping without creating a Mind. `recall_context` keeps serving for a space that is no Mind, with no slot to fill, and `absorb` keeps serving because it never consults the row. Memory authorization, withholding, snapshot revalidation and token budgeting are unchanged by routing and stay separate rules: the page is still the adapter's own ACL and withholding read, so a memory grant revoked while providers run refuses the reread as before, while a knowledge grant revoked mid-flight empties the reread's slot, which makes the snapshot differ and surfaces as the retryable `RevisionConflict` rather than a released pack.

Settlement returns its original `SpokeReject` (code, message and details); malformed arguments and `SpiError::InvalidInput` return `InvalidInput`. A `PolicyRejected` policy veto is also `InvalidInput`, with `details.kind = "policy_rejected"` and the host's reason as the message — never `NotAuthorized`, which stays the lost-admission code. A deadline returns `InternalError` with `details.kind = "deadline_exceeded"` and `details.retry_class = "retryable"`: nothing committed, so the caller may repeat the call. That no-write guarantee now also covers an expiry during the store-connection wait inside `commit_cognition`, and an expiry on a connection already in hand before the begin; it stops at `BEGIN IMMEDIATE`, whose wait for SQLite's write lock is outside the request deadline, and a write that has begun keeps its actual or uncertain outcome. [`mind-model.md`](mind-model.md) owns that boundary. The other provider errors return `InternalError` with `details.kind` set to `embeddings_unavailable`, `embedding_failed`, `reasoner_unavailable`, `reasoner_failed`, or `invalid_reasoner_output` as appropriate and carry no retry class; do not reflect provider internals into the wire message. Errors use the signed error envelope, never a success DTO. The client must negotiate each tool id it intends to invoke; descriptor `capability_id` and `op` match, and the responder owns the `mindcore` namespace.

**The deliberation budget's stated limit.** `deliberate`'s host-side pre-check runs inside the
request's budget: this implementation relies on the timer plus dropping the connection-lease wait, so an expiry
starts no workflow, and it does not use SQLite's own interrupt handle — a query already inside
SQLite's step runs to that step's end and holds its connection until then. The remaining budget is
sampled after the pre-check, and the holder and evidence are built between that sample and the
workflow's SPI deadline, so their construction is counted in neither segment.

### Adoption face

`knowledge.adopt` is the only adoption surface. It is the single registered operation of the
`spoke-knowledge-adoption` family, it requires the co-capability `spoke-knowledge`, and its request
and response are the resolved `KnowledgeAdoptRequest` / `KnowledgeAdoptResponse` from
`spoke-schemas` — no product request or response type exists. The retired private product adoption
tool is removed rather than kept as a second authority: assembly drops its reserved
`tools.mindcore.*` id from every host registration in both adoption configurations
(`crates/mindcore-runtime/src/serving.rs`, `RETIRED_ADOPT_TOOL`), so no manifest carries it and no handler answers it even
when a host registers the id.

The adoption face is composed when `ServeFaces.adoption` is `Some(route)`, and advertised as `spoke-knowledge-adoption` together with its required `spoke-knowledge` co-capability. It is one composition for every Mind: the route describes the **source side only** — the one collection every admitted Mind adopts from, plus the host-owned `scope_id` naming it on the wire and recorded in every copy's anchor — and nothing in it names a destination. The destination is resolved on every actual copy execution, inside that execution's transaction, from the registry row of the Mind the caller was admitted to, so no collection is fixed for a principal or for the surface and a Mind created after assembly adopts from its first call. A copy is therefore readable back through the admitting Mind's own knowledge face whenever the peer's admitted selection admits it.

`crates/mindcore-runtime/src/adoption.rs`'s `AdoptionService` is that transaction, and `crates/mindcore-runtime/src/serving.rs` installs it as the face. The identity comparisons on a caller-supplied target run before any transaction opens — `source_scope_id` against the configured source, the configured source id against the admitted scope id, and `destination_scope_id` against the admitted scope — so a refusal there holds no statement and no snapshot. A zero `source_revision` is request interpretation, not target identity, so it is decided after the grant: inside the transaction and only for an admitted caller. One `BEGIN IMMEDIATE` transaction then covers everything that reads or writes a row: the grant check, the zero-revision check, the destination resolution, the source's collision re-check, the retirement-chain resolution, the destination slot read, the create-only write, the anchor and inherited-governance rules and the typed response. It commits only for `adopted` and rolls back for `already_present` and for every refusal, so no caller observes a source read without its destination write and a refused response leaves no copy. Connect's `AdoptionPortService` wraps it with its wire decode and its dedup envelope; that envelope carries no transactional guarantee of its own.

**Admission is the admitting Mind's knowledge-face admission**, composed as
`(principals(peer)?, knowledge_admission(peer)?)` like the history family's: a peer the knowledge
face does not admit cannot adopt, and a principal the knowledge admission refuses answers the
target-free `NOT_AUTHORIZED` where the removed product tool would have served it. The face installs
the scoped form of that admission — `ScopedAdoptionAdmission`, the peer id and the request's scope
selector answering the `Principal` and the admitted `Scope`. **That selector is the request's
`destination_scope_id`**: Connect hands it to the admission, so the member chooses *which Mind the
call is admitted against*, and only after admission is its equality with the returned scope checked
(by Connect above the port, and again by the port's own pre-transaction comparison). What the member
cannot choose is a collection — the registry row of the Mind it selected names that — nor can it
bypass admission for a Mind the caller holds no grant in. The callback carries the Mind and nothing
else, no caller binding, and the principal still comes from the authenticated peer, never the
payload.

**The admission also enforces the operation grant.** `serving.rs::admit_adoption_grant` runs after
`admitted_mind`, on the callback's thread: it opens its own short transaction, calls the same
`authorize_knowledge` the port calls, requiring one live grant of the caller in the admitted Mind's
space covering both `knowledge_write` and `knowledge_read`, and rolls the transaction back without
writing. It exists because Connect answers a **recorded adoption replay** after Mind admission alone:
the dedup lookup happens above the port, so a peer whose knowledge grant was revoked could receive
the recorded entry while any other live grant still admits it to the Mind. Requiring the grant in
admission refuses that peer on every path, replayed outcomes included, and the recorded-replay path
itself needs no change. It is deliberately **not** one step with the port's check: the two are
separate transactions, so a revocation that commits between admission and the port does not stop the
copy the port then authorizes — the same recorded window the knowledge and history faces carry as
`I-000154`, and narrower here because the replay path is closed.

**The grant rule.** `knowledge.adopt` requires **one** live grant of the caller in the admitted
Mind's space covering both `knowledge_write` and `knowledge_read`, on one row — it is a knowledge
put and a get together, and requirements never union across grants. The check runs first inside the
transaction, ahead of every read, and delegates to the knowledge face's own `authorize_knowledge`,
so its refusal is that face's fixed `NOT_AUTHORIZED` with no `details`, byte for byte the answer a
put gets. A caller the check refuses therefore learns nothing the knowledge face would not tell it,
and no copy is written.

**The transaction's step order**, because the reads are ordered and one re-check is what keeps a
later Mind out of the source:

1. The grant check above, on the transaction's own snapshot.
2. The destination: the admitted Mind's `minds` row. No row is the target-free `NOT_AUTHORIZED`.
3. The source's collision re-check, against the **whole** registry: the configured source is
   `NOT_FOUND` if any Mind's `knowledge_collection` equals it or any Mind's `space_id` equals the
   configured source scope id. Assembly refuses those same two configurations, but a Mind created
   after assembly can take either, and the source must not become a collection another Mind's
   caller reads with no grant checked against it. The re-check is therefore the call's contract,
   not a limitation: it runs after the grant check and before any source read, and it answers the
   same generic absence a missing source does.
4. The source's retirement-chain resolution, and the terminal's revision rules.
5. The destination slot read under the admitted selection, then the create-only write.
6. The typed response, built before the transaction settles.

**Scope mapping.** Every scope member of the request is compared with what the surface fixed, and
exactly one of them doubles as a routing input: `destination_scope_id` is the selector the admission
resolves, so it chooses which Mind the call is admitted against, and is then compared with the scope
that admission returned. The rest are comparisons only, and no member selects a collection:

| Request member | Must equal | Otherwise |
|---|---|---|
| `source_scope_id` | the host-configured source's `scope_id` | `NOT_FOUND`, no details — the same generic absence as a missing source |
| `source_entry_id` | a live or retired row of the host-configured source collection | `NOT_FOUND`, no details |
| `source_revision` | the live source's current revision; never compared for a retired source; never `0`, decided after the grant so a caller without the live grant answers `NOT_AUTHORIZED` for any revision | `REVISION_CONFLICT`, no details / `INVALID_INPUT` |
| `destination_scope_id` | the Mind it selected, as the admission returned it; a Mind the caller holds no grant in is refused before this comparison | the target-free `NOT_AUTHORIZED`, no details, before the source is read |
| `destination_entry_id` | absent → the resolved terminal's `source_entry_id`; a supplied value may name that same id | — |
| `idempotency_key` | 1–128 code points | `INVALID_INPUT`, refused by Connect's decoder |

The destination collection is the admitted Mind's registered collection and nothing else: the row
the request's Mind id resolves to, read after admission, never a surface-wide field and never a
wire value. It is that Mind's one collection with one slot per `destination_entry_id`: the first
adoption of a given id claims that slot, and a later call naming the same id is answered from the
stored copy's anchor instead of writing a second one. The admitted `Scope`'s `entry_ids`,
`entry_types`, `source_id` and `viewpoint` refinements still apply to it, because the admitted scope
is the host's statement about which entries of that Mind's collection the peer may reach.
Adoption applies them to the destination entry it would return and to the copy it would write: an
entry outside the admitted selection is neither served nor written, and answers the ordinary
occupancy refusal — `REVISION_CONFLICT` with no details, byte-identical to a visible occupant's —
so a hidden occupant, a visible one and a retired one are the same answer. What the caller observes
is one occupancy whatever the row's state: the destination read returns a live occupant, which the
adoption refuses before any write, and it resolves a retired row the store's live-only read reports
as an absence by checking the row including superseded ones and answering the same occupancy. Either
way no revision gate is reached and no put runs. The invariant is the observable answer — code,
message shape and absent `details` — not a shared constructor, and no path reveals the occupant's
content, revision or visibility.

**The `NOT_AUTHORIZED` answers on this face**, kept apart because they do not all come from one
place:

- **The port's fixed authorization refusal** is `MindcoreServe`'s `authorize_knowledge` answer:
  `NOT_AUTHORIZED`, `knowledge scope not authorized`, no `details`. It is one value for a caller with
  no live grant in the admitted Mind's space, one whose grant does not cover both capabilities, and
  — when the destination cannot be resolved — an admitted Mind with no registry row. It is byte for
  byte the refusal a knowledge put gets for the same access, because it *is* that check.
- **Connect's own destination mismatch** happens above the port: the request's
  `destination_scope_id` is what Connect hands the scoped admission as the selector, and after
  admission it compares that member with the admitted scope, answering `NOT_AUTHORIZED` with
  `adoption destination scope is outside the admitted context`. Same code, no `details`, and the
  source is never read — but the text is Connect's own and is not claimed to match the port's.
- **The admission-level refusals** — an unknown Mind, an unadmitted Mind, a frozen Mind the caller
  holds no grant in — answer with the callback's own value, which Connect's adoption branch returns
  verbatim. Within this face those cases are byte-identical to each other, as the history section
  states for its own callback; across families the text may differ, so the code, the absence of
  `details` and the unreached store are the stable part of the contract, never the message.

None of the three selects a collection from the wire: the registry row selects the destination, and
the admitted selection narrows what the call may touch inside it.

**Slot occupancy is a permitted disclosure.** A create-only destination answers occupied for an
occupied id and success for a free one, so the answer reports whether the `destination_entry_id`
slot is taken. That is permitted and discloses nothing wider than the knowledge face the copy lands
on: a create-only `KnowledgeEntryPort::put_knowledge_entry` over that same face already
distinguishes an occupied id from a free one while hiding the entry. Adoption therefore reports
occupancy and nothing about a concealed occupant — never its content, revision or visibility; the
one occupant detail it can return, `details.adopted_revision`, needs the destination port to have
handed that occupant back, so only a copy the caller can already read carries it. An absolute
"existence is never revealed" claim would be false and is not made here.

**Assembly** refuses five configurations, every one with `InvalidInput` before any port or
registration exists:

1. an empty source scope id;
2. an empty source collection;
3. adoption requested without the knowledge face that admits it (`ServeFaces.adoption` with
   `ServeFaces.knowledge` false);
4. a source collection equal to any registered Mind's `knowledge_collection` — the assembled Mind's
   own included, and including a Mind that is not currently connected;
5. a source scope id equal to any registered Mind's `space_id`.

A source that is also a destination would let one Mind's adopted copy become the shared entry
another Mind reads, and a source scope equal to a Mind's id would let that Mind adopt from its own
destination. Refusals four and five see only the Minds that exist at assembly, which is why the
call re-makes the same two decisions against the whole registry inside its transaction.

**A colliding source id disables shared adoption, by design.** If a host's `CreateAdmission`
policy allows a peer (or an in-process caller of `mindcore_sqlite::minds::create`) to register a
Mind whose id is the configured source's `scope_id`, the call-time registry check refuses every
fresh adoption execution — a copy execution entering the transaction — into every Mind, because the
source is a registered Mind's id, which is exactly refusal five. A same-key
same-digest reconnect that already holds a recorded outcome skips the port's in-transaction checks —
this collision re-check and the grant check inside the transaction — and is answered the recorded
result with `outcome` normalized to `already_present`: every other member of that result is served
as it was recorded, and nothing is re-derived from the store. The admission's own grant read still
runs, because Connect admits before it consults the dedup record, and that read is what refuses a
revoked peer on every path, replay included. The failure is deliberate rather than a defect to
narrow. Hosts must therefore keep every shared source's `scope_id` denied in their
`CreateAdmission` policy and treat it as reserved configuration that no peer can claim and no
in-process caller hands out as a Mind id. `I-000155` (closed by fail-closed `CreateAdmission::DenyAll`) defines the served create-admission contract; this
page owns only the consequence for a composed adoption face.

**The call-time `NOT_FOUND` cases.** Three request or registry states answer the same generic
`NOT_FOUND` with no `details`, so a peer cannot tell them apart:

- `source_scope_id` is not the configured source's `scope_id`;
- the configured source collides with a registered Mind — the re-check in the transaction's step 3,
  which is how a Mind created after assembly is refused;
- the requested `source_entry_id` is not a live or retired row of the configured source collection.

The first and third are the refusals the request's pre-transaction checks and the source read
produce; the second is the re-check. All three answer the fixed `source knowledge entry not found`,
which is also why the collision is indistinguishable from an absent entry.

**Terminal anchor.** The requested source resolves through `spoke_operations::resolve_retirement_chain`
inside the same transaction before anything is read for the copy: a live source resolves to itself,
and a retired source resolves to the first live entry along its markers, so the copy's
`adoption_anchor` names that terminal's `(source_scope_id, source_entry_id, source_revision)` while
the copy's own `entry_id` is `destination_entry_id` when supplied and the terminal's id otherwise.
A chain that cannot resolve — a cycle, an ambiguous merge, a missing hop, more than the resolver's
32 edges — answers `SOURCE_RETIRED` with `details.retirement_chain`, the visited ids in order. A
retired source's requested revision is not compared, because the anchor records the terminal's own
revision. A live source that moved off the requested revision is classified by the copy helper after
the destination slot is read, so the repeat rule below decides it: a repeat whose stored anchor
records the requested revision is served `already_present`, and one anchored at another revision is
`REVISION_CONFLICT`. A resolved terminal whose *stored* revision is above Mindcore's served ceiling of
`2^53 - 1` has no conformant success to report, because the anchor is the only carrier of that
revision: the `adoption_anchor.source_revision` member records the terminal's revision and must
satisfy the IEEE-754 safe-integer bound, which is Mindcore's own check and narrower than the numeric
check Connect applies to the request. That guard bounds the stored revision a create would anchor,
never the requested one: a request naming an out-of-range revision the source does not hold is the
copy helper's ordinary conflict. The copy's own `revision` is never that value — it is the
destination row's write revision, assigned by the store (`1` on a create) — so the response's
`entry.revision` is checked separately on return. The call refuses before writing anything, with the
fixed fault message and `details.kind = "store"`; the copy is never committed for a response the
wire cannot carry.

**Copy and inherited governance.** `body`, `canonical_name`, `entry_type` and `status` come from the
terminal; `modules` loses `cognition` rather than keeping an emptied envelope; `source_anchor` stays
unset; `adoption_anchor` records the terminal triple; `revision`, `created_at` and `updated_at` are
left for the store to assign; the request's `extensions` are not copied. `owner` and `disclosure` are
inherited from the terminal rather than reset to the destination's, because the destination is
the admitted Mind's registered collection — the collection that Mind's knowledge face serves and the
access boundary itself — and the port refuses every source the viewpoint-free predicate does not see,
so an inherited policy cannot disclose anything the admitted principal could not already read. The
copy's `entry_id` is the caller's `destination_entry_id` when supplied — a caller may supply the
terminal's own id — and the terminal's id otherwise; the anchor names the terminal either way.

**Refusals and dedup.** The call reads only the host-configured source and writes only the admitted
Mind's registered collection, committing on one `BEGIN IMMEDIATE` transaction that commits for
`adopted` and rolls back for `already_present`. `NOT_FOUND`, `NOT_AUTHORIZED`, `REVISION_CONFLICT`,
`SOURCE_RETIRED`, `ADOPTION_ANCHOR_IMMUTABLE` and `INVALID_INPUT` travel as the contract builds
them; a repeat naming the copy's own anchor triple returns `already_present` with the stored copy,
another revision of the same source is `REVISION_CONFLICT` with exactly `details.adopted_revision`,
and any other occupant is `REVISION_CONFLICT` without that member, left byte-identical. A
create-only put that meets an occupancy the preceding read missed re-reads the slot and answers by
the same rule; a re-read answering absence or occupancy is that occupancy, one refusing
`NOT_AUTHORIZED` or `REVISION_CONFLICT` travels as the destination reported it, and one faulting for
storage reasons becomes the fixed `InternalError` below rather than the put's own refusal. Any other
store answer becomes `InternalError` with the fixed message `knowledge adoption could not complete`
and exactly one `details` member, `kind: "store"` — the only value an adoption fault carries. The
failing stage (`begin`, `commit`, `store` or `response`) and the serde, SQL and stored-payload text
are host-side diagnostics: they name local tables and columns, so they go to the host's stderr and
never enter the signed refusal. A stored
`adoption_anchor` revision above `2^53 - 1` is the same fixed `store` fault, never a
`REVISION_CONFLICT` carrying the out-of-range integer — but only when that anchor names the
requested source scope and entry. An unrelated occupant's anchor is never read as this adoption's
revision, so it is the ordinary occupied conflict without `details`. The typed response is built
before the transaction settles, so a copy the response cannot describe rolls the write back instead
of committing one Connect would reject. Connect's `AdoptionPortService` dedups by
`(op, effective scope, requester principal id, idempotency_key)` with the whole-payload digest: a
same-key same-digest replay returns the recorded outcome with `outcome` normalized to
`already_present` and never reaches the port, a same-key different-digest replay answers
`IDEMPOTENCY_CONFLICT`, and a replay of an evicted key answers `RECEIPT_EXPIRED`. The bounded
in-memory default is the shipped store, so its records live for one service instance; see the dedup
consequence above for what a restart exposes.

**Per-peer hiding is a host obligation**, not a runtime setting. Connect signs its hello from one
fixed manifest and the runtime installs the surface's handlers on the responder before inbound
traffic reaches it, while admission learns its peer only from the established session. A host that
must hide adoption from particular peers therefore selects the surface and its matching allowlist
before hello using its own trusted routing, verifies the selected peer against the authenticated
session, and re-evaluates actual admission at call time. The runtime serves one manifest and one
handler set per surface and exposes no per-principal manifest or handler set.

**Where the transaction lives, and why not in the storage crate.** `crates/mindcore-sqlite`
implements `ScopedKnowledgePort` and `HistoryPort` but no `spoke_operations::AdoptionPort`, and it does not gain one: the operation needs the registry read, the source's collision re-check and two scoped port handles over one transaction, and grant evaluation belongs to the protocol adapter (`2026-11-20-storage-ir-layering.md`). `crates/mindcore-runtime/src/adoption.rs`'s `AdoptionService` holds that transaction and supplies the two borrowed-transaction port handles; `crates/mindcore-spi`'s `adopt_knowledge_entry_typed` keeps the copy, repeat and occupancy rules. A body assembled from separate port calls could not carry the guarantee, because the destination read and the create-only write would no longer share the source read's snapshot or its rollback — which is why the transaction is one function, not a sequence. Connect's `AdoptionPortService` dedup envelope is outside it and never carried that guarantee.

### Store shape

The runtime serves a **protocol-shaped** store: the memory tables the workflows read are the Nexus protocol shape, not the pre-release legacy shape. `MindStore::open` applies the one embedded migration, so a freshly opened store already carries that shape and serves `recall_context` and `deliberate`; the loopback fixture opens that same production path and only seeds the rows the faces read, so it is no longer the only protocol-shaped store. Nexus host-only objects — the writer guards, outbox/immutability triggers, `nexus_writer_*` UDFs and the `core_*` tables — stay absent, so `open` needs no writer runtime. This plan's acceptance is therefore runtime reachability of the served tools against a store the production open path produced.

## Invariants

- No caller-provided principal, Mind id, or manifest capability can bypass a host admission or storage guard.
- No baseline provider is required for either face and an absent face/tool is denied. Advertisements and handler registrations describe the same capabilities.
- Adoption's source is the one host-configured collection and its destination is the collection the Mind selected by the request's `destination_scope_id` registered; both are resolved inside the copy's transaction, no wire value selects a collection, and the selector chooses only which Mind is asked of admission. The source's collision with any registered Mind is re-checked against the whole registry on every actual copy execution — after the grant check and before any source read — while a replay that already holds a recorded outcome redoes only Mind admission and re-runs neither check; and a `destination_scope_id` that differs from the scope admission returned answers the target-free refusal.
- Adoption's answer reports `destination_entry_id` slot occupancy — occupied or free — and nothing about the occupant: a concealed occupant is byte-identical to a visible one. That disclosure is permitted and no wider than the knowledge face it lands on, whose create-only `put_knowledge_entry` already distinguishes occupied from free while hiding the entry; entry content, revision and visibility stay undisclosed.
- Ablation: peer admission plus scoped storage are both required. Connect authenticates the peer and bounds the list request; the store applies the admitted collection and entry rules before reading, revealing or mutating data.
- An admitted scope is validated where the face is assembled and again in the store: neither Connect's list merge nor a caller-declared scope may drop or bypass an admitted constraint.
- Every served knowledge operation is authorized on the caller the admitted scope carries, per operation: a read needs one live grant covering `knowledge_read`, a write one grant covering both `knowledge_write` and `knowledge_read`. The admission binds that caller into every scope it returns, so Connect's merge can only keep the admitted value; a scope with no binding, a caller with no live grant and a grant that does not cover the operation are one `NOT_AUTHORIZED` with no `details`, and the caller binding never appears in a wire answer — except a receipt's own `requester_principal_id` attribution, scoped exactly as the caller paragraph above states.
- `memory.spaces.create` refuses in this order: caller-scoped dedup probe, host-supplied `CreateAdmission` policy (defaulting to `CreateAdmission::DenyAll`), the existing-space `admin` requirement, then the freeze gate. A replay answers its retained receipt even after a later freeze or policy change; an unpermitted `(principal_id, space_id)` receives the fixed undetailed `NOT_AUTHORIZED` admission refusal before any space lookup, closing both the occupancy oracle and ungranted id pre-emption for unpermitted callers (`I-000155`); and an existing Mind without space-wide live `admin` answers the same undetailed `NOT_AUTHORIZED` and never a taken-id refusal. In-process `mindcore_sqlite::minds::create` is unchanged.
- A create writes the space, the carrier, the registry row, the creator's one default grant row and its committed receipt on the one transaction the host service opened; a repeat under a fresh key writes only its receipt, and nothing else changes.
- History grants no access the knowledge face does not: both `history.*` ops admit through the knowledge face's two callbacks and the routed store's own `admit`, so a peer replays and prunes exactly the scope it reads and writes, and `MindHistoryPort` authorizes each op on the caller's own live grant by the rule above. The face is composed only with the knowledge face, never beside it; `face_capabilities` advertises `spoke-history` exactly when it is.
- Every served `deliberate` response carries the judgment its own attempt produced, and every judgment it carries passed the released validator before the call returned; the identity rule [`mind-model.md`](mind-model.md) states holds on the wire, and `spoke-judgment` is advertised exactly with the tool.
- The assessment context is a trusted input resolved once from the request alone: a request naming neither an explicit context nor a subject to derive one from is the caller's invalid input on every verdict branch, and no provider or storage phase runs first, so a `none` verdict cannot make such a request succeed.

## Where it lives

- SQLite scoped store beside `crates/mindcore-sqlite/src/knowledge.rs` and its borrowed-transaction helpers; the served face binds it per Mind through `RoutedKnowledgeStore`, which resolves the registered collection on every call. The same file implements `HistoryPort` for `RoutedKnowledgeStore` and projects the replay onto `RevisionSnapshot`.
- `crates/mindcore-runtime/src/spoke/workflows.rs` owns workflow storage admission and the settlement transaction; `crates/mindcore-spi` owns the workflow contracts and their orchestration.
- `crates/mindcore-runtime/src/spoke/control.rs` owns `MemoryAdapter::create_space`, `list_spaces`, `freeze_space` and `unfreeze_space`; `crates/mindcore-runtime/src/spoke/served_knowledge.rs` owns `MindKnowledgePort` and the `authorize_knowledge` check; `crates/mindcore-sqlite/src/knowledge.rs` owns `bind_caller`, `bound_caller` and `validate_admission_scope`.
- `crates/mindcore-runtime/src/serving.rs` owns `ServeFaces` (manifest metadata, the memory service, the knowledge, history and adoption switches, the peer-to-principal admission, providers and host tools), the runtime's `MindPorts`, `MindcoreServe::scoped_knowledge`, `MindcoreServe::served_history` and `MindcoreServe::served_adoption` (the three faces, the shared `admit_peer` admission and `adoption_assembly`'s five refusals), the retired-id filter and `face_capabilities`; the composed faces are `ServeFaces.knowledge`, `ServeFaces.history` and `ServeFaces.adoption`, and `crates/mindcore-runtime/src/adoption.rs` owns the adoption transaction (`AdoptionService`, `AdoptionRoute`) while `crates/mindcore-runtime/src/history_dedup.rs` owns `SqliteHistoryDedupStore`. The module and `history_dedup.rs` compile only with the `serving` feature, and `lib.rs` re-exports the public items. `spoke-connect`'s `AdoptionPortService` supplies the wire decode, effective-scope check and dedup seam around that port; `crates/mindcore-runtime/src/tools.rs` owns the served workflow tool registrations and their advertised ABI. `crates/mindcore-runtime/tests/loopback.rs` asserts each advertisement against a signed session — the knowledge face's served ops and its two adversarial loopbacks, the history face's per-Mind replay and prune with its grant and admission cases, and the adoption face's adopt-and-read-back, grant, target-free and `NOT_FOUND` cases over the composed surface; `crates/mindcore-runtime/tests/surface.rs` asserts the three knowledge capabilities exactly when `ServeFaces.knowledge` is true, `spoke-history` exactly when `ServeFaces.history` is, `spoke-knowledge-adoption` exactly when `ServeFaces.adoption` is `Some`, and the assembly refusals of `history` or `adoption` without `knowledge`.

## Change obligations

A new scoped-put entry point is not a new boundary: there is exactly one required row-put method
(`put_scoped_knowledge_entry_guarded`), and every ordinary row entry delegates to it with `NoGuard`
while a transaction-carrying entry passes the caller's own guard — never a second implementation,
never an exported writer. Documents
are the recorded exception: their ordinary path is the gate's document branch, and the guarded method
refuses them rather than writing a row or joining a transaction the gate cannot use. The guard seam
stays object-safe (no generic parameter on the boundary method), and neither `before` nor `after` may
run outside the boundary's transaction. A wrapper that implements the guarded method and forwards the ordinary
row put to it must observe both the ordinary row put and a guarded one; a test installs one and proves
it, and the document path keeps its own create/update tests.

Changing an advertised face, tool id, argument/result shape, or scope admission rule updates this spec and the signed loopback assertions in the same change. This page is the served history contract's only home: a change to the refusal set, its `details` members, the `RevisionSnapshot` projection, the dedup store, its claiming rule, its namespace, its bound, its retention or its lifetime updates this page; a change to the local replay or retention semantics those answers carry updates `.agents/specs/data/knowledge-lifecycle.md` as well. This page is also the served adoption contract's only home: a change to the scope mapping, the terminal-anchor rule, the refusal vocabulary, the copy's inherited governance or the idempotency envelope updates this page, `serving-principal-routing.md` and the signed loopback assertions in the same change.
