# Serve a peer

Use this guide to serve a Mind to peers over a signed SPOKE Connect session.
`mindcore-runtime` assembles the served API into a `MindcoreSurface`.
`mindcore-daemon` is the reference host that runs it over a Unix socket.

If your process embeds the library and calls the facade directly, follow [Quick start](quickstart.md) instead.
`mindcore-runtime` adds no storage behavior.

## Understand the two layers

- `mindcore-runtime` combines the workflow engine, per-Mind knowledge operations, the host memory service, and optional history and adoption operations into a `MindcoreSurface`.
  It provides the ports, manifest, and tool handlers that a `ConnectResponder` requires.
  It opens no listener, transport, or identity, and it never invents a journal publisher or an admission policy.
- `mindcore-daemon` is the reference host.
  It owns the TOML config, single-instance lock, store, journal root, Unix-socket listener, and shutdown drain.
  It supplies every resource that `mindcore-runtime` leaves to a host.

SPOKE Connect support is a Cargo feature rather than the default.

- The `serving` feature on `mindcore-runtime` implies `deliberation` and `spoke`.
  It also enables `mindcore-sqlite/serving` and adds `spoke-connect` with its remote adapter and `tokio-completion`.
- The `serving` feature on `mindcore-sqlite` adds `spoke-connect`.
- Default features on both crates link neither `spoke-connect` nor `libp2p`.
- `mindcore-daemon` enables `serving` on both crates.

If your embedding host serves peers, declare `default-features = false, features = ["serving"]` and supply transport, identity, admission, and journal publishing.
If your process only calls the facade, keep the default features and link no transport.

Every form reads and writes the same store through `mindcore-sqlite`.
SPOKE Connect is the cross-process contract, and no HTTP endpoint exists.

## The Native Shell form

`crates/mindcore-nshm` is not a served API and carries no transport.
It is the only in-process TypeScript-host form, exporting the typed `"mindcore"` module for Native Shell engines.
See [The Native Shell form](quickstart.md#the-native-shell-form) for the usage guide and pointers to the module README and consumer fixture, and [`native-shell-module.md`](../.agents/specs/architecture/native-shell-module.md) for the normative contract.
To serve peers, assemble `MindcoreServe` or run `mindcore-daemon`.

## Run the reference host

Use `mindcore-daemon` to serve a socket, export one document version, or rebuild a tenant projection.

```sh
cargo run --locked -p mindcore-daemon -- --config daemon.toml
cargo run --locked -p mindcore-daemon -- export --config daemon.toml \
  --tenant acme --collection ke_shared_library --entry spec.note --version 1 --out export_dir
cargo run --locked -p mindcore-daemon -- rebuild --config daemon.toml --tenant acme
```

Follow these command behaviors.

- Without a subcommand, `mindcore-daemon` serves the Unix socket from the config file.
- `export` writes one version's `document.md` and `manifest.json` into `--out` and exits.
  It reads only `store_path` as the authority root, takes no store lock, and runs no recovery.
- `rebuild` drops one tenant's derived projection, replays every head, and exits.
  The tenant must already exist.
  Because `rebuild` takes the store lock, it refuses to run while a serving daemon holds that lock.
  It exits `0` when clean and `3` if unclassifiable anchors remain.
- `--help` prints usage.
- The daemon reads the config file once at start.

### Configure `daemon.toml`

Create a TOML config file matching this structure.

```toml
store_path = "mind.db"
socket_path = "mind.sock"
host_id = "wren-bookshelf"
history = false

[identity]
# 64 hex digits, mode 0600: a group- or other-accessible seed is a start failure.
seed_file = "responder.seed"

[journal]
dir = "journal"

[invoke]
# Optional; absent keeps spoke-connect's own default.
timeout_ms = 10000

[peers.wren]
public_key = "<64 hex digits>"
principal = "caller_wren"
tenant = "acme"

# Optional, and present as a whole or not at all.
[adoption]
scope_id = "shared_library"

[adoption.source]
collection = "ke_shared_library"
```

The top level and every table deny unknown keys, so a typo fails start instead of being ignored.

Each `[peers.<peer_id>]` table binds the key the peer hello must prove, the `Principal` it answers as, and the tenant its knowledge uses.
This single row prevents the allowlist, peer keys, principal mapping, and tenant from disagreeing.
The row's `tenant` selects that principal's authority database and document repository.
Together, the peer rows populate `ServeFaces.principal_tenants`, which maps each principal to its tenant.
One principal belongs to one tenant only, so two rows naming the same principal under different tenants fail start.

### Understand start and stop phases

Each start phase runs only after the previous phase succeeds.

1. Read and validate the config file.
2. Resolve the canonical store path once.
   Take the single-instance lock on `<store>.lock` before opening the store.
3. Open the store through `MindStore::open`, which runs the embedded migration.
4. Create the journal root and sync its chain so every entry is durable before the first publication writes to it.
   Directories created during start use mode `0700`.
5. Assemble the `MindcoreSurface` and install both shutdown signals.
6. Bind the Unix socket with mode `0600` and start the accept loop.
   Each accepted stream gets its own transport and responder in its own task.
   The daemon withholds the responder's first inbound frame until handler registration finishes, so a peer cannot open a session against an empty registry.
7. On `SIGTERM` or `SIGINT`, drain in this exact order.
   Drop the listener so no new connection is accepted.
   Stop and await the sweeper.
   Close every tracked responder, then abort and join the connection set.
   Remove the socket name only if it is still the socket this daemon bound.
   Close the store connection, drain every registered mutating worker, and drop the lock.
   The process exits `0` when the socket name is removed or absent, and `1` with a `socket:` refusal when removal fails.

Handle start failures and framing limits according to these rules.

- A second instance on the same store is refused by the lock and exits `2`.
  Every other start failure exits `1`.
- A store reachable under more than one name is refused rather than locked.
- A failed start leaves no listener behind.
  It removes the socket name it bound unless the socket directory is unwritable, in which case the refusal names the leftover path.
  A failed start may still leave the lock file, a store created by the lock, and the journal root.
- If a non-socket file occupies the socket path, start fails with its file type and never unlinks it.
  If a dead socket occupies the path, start replaces it.
- Each wire frame contains a 4-byte big-endian length followed by that many body bytes.
  One frame holds one Connect envelope.
  A length of `0` or more than 16 MiB is a framing fault that closes the session.
- `UnixSocketTransport` is public, so a host talking to the daemon builds its client half from the same type.

### Check what the daemon composes

The daemon assembles these operations and settings.

| Feature area | Composed | Operations or behavior |
| --- | --- | --- |
| knowledge | Always (`ServeFaces.knowledge: true`) | `port.knowledge.get`, `port.knowledge.put`, `port.scope.list_knowledge_entries` per Mind |
| history | `history = true` | `history.revisions.get`, `history.revisions.prune` per Mind |
| adoption | `[adoption]` present | `knowledge.adopt` (capability `spoke-knowledge-adoption`) |
| memory | Never (`ServeFaces.memory` is `None`) | Memory is reached through the tools below, not through `spoke-memory` |
| workflow tools | Always | `tools.mindcore.recall_context`, `tools.mindcore.absorb`, `tools.mindcore.read_cognition` |
| reasoner tools | `providers.reasoner` is `Some` | `tools.mindcore.deliberate`, `tools.mindcore.absorb_pending`, `tools.mindcore.consolidate`, and the `spoke-judgment` capability (the `serving` feature already enables `deliberation`) |
| knowledge tools | Always (`ServeFaces.knowledge: true`) | `tools.mindcore.read_container_view`, plus the six extension tools `tools.mindcore.knowledge_write_receipt`, `tools.mindcore.delete_knowledge_document`, `tools.mindcore.knowledge_publish_batch`, `tools.mindcore.knowledge_batch_identity`, `tools.mindcore.knowledge_history_get`, `tools.mindcore.assemble_mind_frame` |
| host tools | None | No extra registration |
| providers | None (`MindProviders::default()`) | No embedder, reasoner, policy hook, domain lens, or Layer 3 prompt extensions |

Because no provider is configured, the reference daemon advertises and composes none of the reasoner-backed workflow tools.

- `tools.mindcore.deliberate`, `tools.mindcore.absorb_pending`, and `tools.mindcore.consolidate` are neither registered nor advertised, and `spoke-judgment` is absent from the manifest. A call to an unregistered tool receives the dispatch-deny answer, not a reasoner-unavailable payload. See [`daemon-kernel.md`](../.agents/specs/architecture/daemon-kernel.md) for the daemon's provider contract.
- `tools.mindcore.recall_context` ranks lexically without an embedder instead of refusing.
- `tools.mindcore.absorb` leaves every fresh candidate `pending` and records that decision durably.

When a custom host injects a `Reasoner` through `ServeFaces.providers`, the surface registers and advertises `tools.mindcore.absorb_pending` and `tools.mindcore.consolidate` (both depend only on `Reasoner`, not on the `deliberation` feature), plus `tools.mindcore.deliberate` and `spoke-judgment` when the feature is compiled. A reasoner-free surface omits all three tools. On an in-process `Mind` handle, calling `Mind::deliberate` without a bound reasoner still refuses with `InternalError` and `details.kind = "reasoner_unavailable"`.

To enable semantic ranking, reasoning, or a policy hook, assemble your own `MindcoreSurface` with your providers.
With a `Reasoner` injected and no `policy_hook`, the runtime's `BoundedAutoPolicy` settles validated candidate drafts; install `HumanReviewPolicy` or a custom `PolicyHook` to hold or route them. Layer 3 `PromptExtension` modules attached to `MindProviders.prompt_extensions` are appended after the built-in methodology modules for the reasoner workflows that consume them (`absorb`, `absorb-pending`, `consolidate`, and `deliberate`); extensions do not yet apply to `rerank`, `route`, or `ingest` prompts. See [`mindcore-cli.md`](../.agents/specs/applications/mindcore-cli.md) and [`native-shell-module.md`](../.agents/specs/architecture/native-shell-module.md) for the CLI and Native Shell settlement surfaces.
An embedding host reaches `recall_context`, `absorb`, `absorb_pending`, `consolidate`, and `deliberate` in process through the `Mind` handle with its own bound providers.
Neither the daemon nor `mindcore-runtime` supplies provider defaults; on an in-process `Mind` handle without a reasoner, `deliberate` still refuses with `InternalError` and `details.kind = "reasoner_unavailable"`.

Lexical ranking uses `mindcore_base::tokenize` (CJK and ASCII tokenization) for both Memory and Knowledge.
`tools.mindcore.recall_context` ranks Knowledge entries by query when `query` is supplied, and compiles documents with `canonical-knowledge/3` (`compiler::VERSION`).
`tools.mindcore.assemble_mind_frame` returns the unified `MindFrame` payload, including typed `suppressed_reasons` (`SuppressionReason`) in `completeness_flags` and these optional soft-layer fields:

- `cognition`: derived `MindState` JSON for the Mind's registered cognition carrier, omitted when no current-view judgment exists.
- `fact_knowledge`: admitted non-carrier, non-spec Knowledge entries ranked by the frame's query, omitted when empty (the registered carrier and `spec` entries are never placed here). An empty query keeps deterministic `entry_id` order; a non-empty query ranks by BM25 and fuses reciprocal ranks with vector similarity when matching-identity knowledge vectors exist.
- `completeness_flags.retrieval_readiness`: retrieval channel readiness for the frame's search, carrying `lexical` and `vector` readiness (`served` or `unavailable`) plus the `truncated` count removed by the per-document cap; omitted when the frame halted before search. `vector` is `served` only when section vectors or at least one `fact_knowledge` candidate actually ranked under the query vector and identity. A query vector with no matching rows never reports `served`.

The soft layers share the request's remaining budget after `m2`, and an over-budget item is named in `completeness_flags.truncated` rather than cut. Absent optional fields serialize as absent so older frames round-trip unchanged. For the normative frame contract, read [`facade.md`](../.agents/specs/architecture/facade.md#the-handle) and [`serving-seam.md`](../.agents/specs/architecture/serving-seam.md).

The manifest sets `host_id` from the config file and sets `roles` to `["data-store"]`.
Capabilities and tools are derived from what is served, and the daemon adds no capability string of its own.

### Gate served space creation with `CreateAdmission`

Served `memory.spaces.create` defaults to `CreateAdmission::DenyAll`, so unreceipted create calls fail closed with the undetailed admission refusal.
Hosts that expose served creation configure an explicit predicate with `MemoryAdapter::with_create_admission(CreateAdmission::policy(...))`.
Caller-scoped idempotency deduplication (`admission::probe`) runs before the policy check, so a replay of an already-committed create returns its recorded receipt even if the predicate changes later.
Hosts that also configure an `AdoptionRoute` must deny shared adoption `scope_id` values inside their `CreateAdmission` predicate so peers cannot create a Mind colliding with the shared source.

## Assemble a custom host with `mindcore-runtime`

Use `MindcoreServe::new` when your process supplies its own transport, identity, admission, and journal publisher.

```rust
use std::sync::Arc;

use mindcore_runtime::{MindcoreServe, TenantAuthorities, TenantRepos};
use spoke_operations::SpokeResult;

// The host already opened the store and its authority root. `TenantAuthorities` caches one
// authority database per tenant; `TenantRepos` is the document-store cache built over it.
let tenants = Arc::new(match TenantAuthorities::open(authority_root).await {
    SpokeResult::Ok(tenants) => tenants,
    SpokeResult::Reject(reject) => return Err(reject.into()),
});
let repos = Arc::new(
    TenantRepos::new(Arc::clone(&tenants)).with_host_services(store.host_services().clone()),
);

let serve = match MindcoreServe::new(
    store,   // the opened MindStore
    tenants, // the host's TenantAuthorities cache
    repos,   // the one TenantRepos cache over those tenants
    false,   // reflections: matches the memory adapter instance the host serves
    |targets| {
        // Must publish every staged target. Returning Ok(()) without writing loses them.
        publish_journal_targets(targets)
    },
) {
    SpokeResult::Ok(serve) => serve,
    SpokeResult::Reject(reject) => return Err(reject.into()),
};
```

Pass the same `HostServices` to both the store and the repository cache.
If you compose non-default services, call `.with_host_services(store.host_services().clone())` on `TenantRepos`.
The constructor refuses a store and cache whose `HostServices` differ.
See `crates/mindcore-runtime/tests/loopback.rs` for a complete assembly using this pair.

Match `reflections` to the memory adapter instance your host serves.
Your `publish` callback must publish every staged target.
A settlement leg without a publisher is refused, and `mindcore-runtime` never supplies a no-op.
The engine runs on the same connection the store serves, so tool calls and registry reads share one snapshot boundary.
It never opens a transaction across provider work.

### Supply `ServeFaces`

Populate every field that `mindcore-runtime` cannot invent.

| Field | What the host supplies | Constraint |
| --- | --- | --- |
| `manifest` | Hello metadata including host ID, roles, and namespaces | `capabilities` and `tools` are replaced with what is served. Other fields stay yours. |
| `memory` | Your `ServedMemory` service | `None` composes and advertises no memory operations. `spoke-memory-transfer` is earned only by implementing all five transfer operations. |
| `knowledge` | Whether to compose per-Mind knowledge operations | `true` advertises `spoke-knowledge`, `spoke-knowledge-scoped`, and `spoke-knowledge-view` together. Every Mind is served from one composition, and the collection resolves from the registry row on each call. |
| `history` | Whether to compose per-Mind history operations | Requires `knowledge: true`. Setting `history: true` with `knowledge: false` fails assembly with `InvalidInput` before any port exists. |
| `adoption` | `Some(AdoptionRoute)` for the one shared source collection, or `None` | Describes the source only. See [Configure the adoption route](#configure-the-adoption-route). |
| `principals` | Mapping from peer ID to `Principal` | Used for workflow tools and every composed operation. Never read from the wire. |
| `principal_tenants` | Mapping from principal ID to tenant ID | History prune deduplication sees only Connect's retry key, which carries a principal and no session, so it selects the tenant from this map. No `Default` exists. Supply the same correspondence as `principals`. |
| `providers` | Embedder, reasoner, judge, policy hook, and domain lens | Injected into each workflow call. Absent embedder or reasoner degrades `recall_context` and `absorb`; an optional `judge` accelerates non-generative write-workflow judgment legs while `deliberate` stays registered and advertised only when `reasoner` is `Some`. |
| `tools` | Extra host tools | Runtime-reserved IDs are dropped: the workflow tools, `read_container_view`, the extension tools, and retired `tools.mindcore.adopt`. |

There is no route map.
A served call names a Mind on the wire with `space_id` or the knowledge scope's `scope_id`.
Admission maps the peer to its `Principal`, and the Mind's registry row names the collection and carrier.
No host-supplied field selects a collection per principal.

Connect runs knowledge, history, and adoption admissions synchronously on its blocking pool.
Each callback drives its store read through a runtime-neutral local driver on the calling thread, so it needs no Tokio handle.
Your host still runs transport tasks and signals on its chosen runtime.
The reference daemon uses a multi-thread Tokio runtime and builds its `HostServices` from it.

### Build the `ServeFaces` value

Build `ServeFaces` with every required mapping.

```rust
use std::collections::BTreeMap;
use std::sync::Arc;

use mindcore_runtime::{AdoptionRoute, KnowledgeScope, MindProviders, ServeFaces};

// The host's peer table supplies both maps: peer id -> Principal and principal id -> tenant id.
let principals = peer_admission(); // MemoryAdmission
let principal_tenants = Arc::new(
    [("caller_wren".to_owned(), "acme".to_owned())]
        .into_iter()
        .collect::<BTreeMap<_, _>>(),
);

let faces = ServeFaces {
    manifest,          // hello metadata; capabilities and tools are replaced from what is served
    memory: None,      // or Some(memory_service): the host's ServedMemory
    knowledge: true,   // composes the per-Mind knowledge face and all three knowledge capabilities
    history: false,    // requires knowledge: true
    adoption: None,    // or Some(AdoptionRoute { scope_id, source: KnowledgeScope::new(collection) })
    principals,        // peer id -> Principal, never read from the wire
    principal_tenants, // principal id -> tenant id; no Default, every assembly supplies it
    providers: MindProviders::default(),
    tools: Vec::new(), // extra host tools; runtime-reserved ids are dropped
};
```

Key `principal_tenants` by principal ID and match the tenant assignment in `principals`.
The daemon derives both maps from one `[peers]` table.

### Assemble and register

Assemble the `MindcoreSurface`, bind negotiation, and register handlers before inbound traffic arrives.

```rust
use std::sync::Arc;

use spoke_connect::remote::{connect_responder, ConnectResponderOptions, RemoteIdentity};
use spoke_operations::SpokeResult;

let surface = match serve.surface(faces).await {
    SpokeResult::Ok(surface) => surface,
    SpokeResult::Reject(reject) => return Err(reject.into()),
};

// The knowledge admission binds a session, so the ports are composed per connection: `session` is
// this connection's id.
let ports = surface.ports_for_session(session).await;
let negotiation = Arc::clone(ports.negotiation());

let responder = connect_responder(ConnectResponderOptions {
    transport: host_transport,
    identity: RemoteIdentity { seed: host_seed },
    manifest: surface.manifest.clone(),
    allowlist,
    peer_keys,
    ports: Some(Arc::new(ports)),
    assemble_view_policy: Some(mindcore_runtime::assemble_view_policy()),
    invoke_timeout_ms: Some(10_000),
})
.await;

// Before inbound hello traffic can reach the responder.
negotiation.bind(&responder);
surface.register(&responder)?;
```

Follow these ordering rules when registering a responder.

- `connect_responder` starts its receive task immediately and never installs handlers from the manifest.
- Call `ports_for_session` once per connection.
  It binds that connection's session into every knowledge admission, so two live connections from one peer carry distinct attribution.
- Call `negotiation.bind(&responder)` before handling requests.
  Retirement decisions read that binding, and an unbound session keeps the pre-negotiation answer of no retirement.
- Register handlers before the first dialer connects.
  A dialer may invoke an advertised tool as soon as the session opens.
  The daemon closes this window by withholding the first inbound frame until registration succeeds.

`assemble_view_policy` is never negotiated.
It defines the host's current-view policy for a served `assemble` call carrying a current cognition selection.
`mindcore_runtime::assemble_view_policy()` returns the same selection that the derived `MindState` uses.

### Rotate an embedding identity

Call `MindcoreSurface::retire_embedding_identity(&EmbeddingIdentity)` between recalls to retire an embedding identity.
It returns `SpokeResult<u64>`: it clears that identity's in-memory query slot and deletes all rows for its `identity_hash` across all three disk partitions (`memory_embedding_vectors` for Memory records, `vectors` for document sections, and `knowledge_vectors` for Knowledge entries) in one transaction, returning the total row count deleted across the three tables. Rows belonging to other identities are untouched.

The method does not drain in-flight recalls or in-flight vector fills. Call it only after the host has quiesced that identity's recall and fill producers: an already in-flight recall is not drained by the call, and a fill that commits afterward can recreate rows for the retired identity. A later write or `reindex_vectors` under that identity can also write fresh rows. For the normative storage and retirement rules, read [`embedding-vector-store.md`](../.agents/specs/data/embedding-vector-store.md).

## Configure the adoption route

`AdoptionRoute` names one shared source collection and the host-owned scope ID that peers use to reach it.
It describes only the source side.
Every call's destination is the collection registered for the admitted Mind.

Assembly refuses a route, before any port or registration exists, under any of these conditions.

- The scope ID or collection is empty.
- The source collection matches the collection of any Mind registered at assembly.
- The source scope ID matches the ID of any Mind registered at assembly.
- `knowledge` is `false`.

Every registered Mind is a possible destination, so any collision is refused.
A Mind created after assembly can still claim a colliding ID or collection.
To preserve the invariant without reassembly, the port repeats both registry checks inside the adoption transaction after the grant check and before reading the source.
When a collision occurs there, it returns the generic `NOT_FOUND` so the caller cannot distinguish a collision from a missing source.

The request's `destination_scope_id` selects the Mind to admit against.
Connect passes it as the selector to the admission callback, and that Mind's registry row supplies the destination collection.
No wire value selects a collection on either side of the copy.
Adoption reuses the knowledge admission rules.
An unadmitted peer cannot adopt, every copy is readable through `knowledge.get` and `knowledge.list`, and a peer without a live grant covering both `knowledge_write` and `knowledge_read` in that Mind is refused.

## Check what gets advertised

The manifest reflects composed operations and registrations, never a host-supplied capability string.

- `spoke-memory` appears when a memory service is attached.
  `spoke-memory-transfer` appears only when that service reports all five transfer operations.
  A bare `RemoteMemoryService` reports none.
- `spoke-knowledge`, `spoke-knowledge-scoped`, and `spoke-knowledge-view` appear together when `knowledge` is `true`, and none appear otherwise.
  Without the scoped marker, a per-Mind composition cannot serve a scoped `get` or `put`.
  `ke-ownership` is never advertised because admitted scopes carry no `viewpoint`.
  Requests naming a `viewpoint` are refused.
- `spoke-history` appears when `history` is `true`.
- `spoke-knowledge-adoption` appears when an adoption source is configured.
- `spoke-judgment` appears when `tools.mindcore.deliberate` is registered, which requires `providers.reasoner` to be `Some`. Without an installed reasoner, neither the tool nor the capability is advertised.
  One capability ID is added per registered tool.
  When knowledge operations are composed, the runtime registers the workflow tools, `read_container_view`, and the extension tools, plus any host tools that pass the reserved-ID filter.
  The `mindcore` namespace appears when at least one tool is registered.
- The retired tool `tools.mindcore.adopt` is dropped from every registration.
  No manifest advertises it, and no handler answers it.
  Use `knowledge.adopt` as the replacement for the dropped `tools.mindcore.adopt` tool.

Unconfigured operations are never advertised or served.
Calls to them return the dispatch-deny answer rather than falling back to a default collection.

## Understand admission validation

Admission validates the admitted scope during composition because Connect's list merge keeps only the request's cognition selection.
An unsupported selection must be refused before that merge drops it.
The admitted scope must also name the Mind served by this `MindcoreSurface`, because the routed store refuses any other ID.

Host admission is not peer input.
An unsupported admitted selection returns the generic `NotAuthorized` that a rejecting resolver returns, never the `InvalidInput` reserved for request scopes.
The peer learns nothing about what the composition does not serve.

## Verify your wiring

Run both integration test suites to verify your setup.

- `crates/mindcore-runtime/tests/loopback.rs` runs signed in-process Connect sessions against a real SQLite store.
  It also checks negative cases, confirming that uncomposed operations stay unadvertised and return dispatch deny, and that unserved tools return `op_unsupported`.
- `crates/mindcore-daemon/tests/serve.rs` drives the binary over a real Unix socket.
  It binds an owner-only socket and serves a stored entry to a signed dialer.
  It also refuses a second instance on the same store with exit `2`, drains on `SIGTERM`, and removes the bound socket.
