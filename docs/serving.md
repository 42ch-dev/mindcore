# Serving a peer

This is the reference page for the SPOKE-peer form: a peer reaches a Mind over a signed SPOKE
Connect session. `mindcore-runtime` assembles what is served; `mindcore-daemon` is the reference
host that serves it over a Unix socket. If your process embeds the library and calls the facade
directly, stop at [Quick start](quickstart.md) — the runtime only assembles a served surface and
adds no storage behavior.

It is a reference, not a tutorial: the host obligations, the daemon's process contract and what
the assembled surface advertises.

## Two layers

- `mindcore-runtime` composes the workflow engine, the per-Mind knowledge face, the host's memory
  service and the optional history and adoption faces into a `MindcoreSurface`: the ports, a
  manifest and the tool handlers a `ConnectResponder` needs. It opens no listener, transport or
  identity, and it never invents a journal publisher or an admission.
- `mindcore-daemon` is the reference host. It owns the process contract — the TOML config, the
  single-instance lock, the store, the journal root, the Unix-socket listener and the drain — and
  supplies what the runtime leaves to a host.

The Connect seam is a Cargo feature, not the default. `mindcore-runtime`'s `serving` feature
implies `deliberation` and `spoke`, enables `mindcore-sqlite/serving`, and adds `spoke-connect`
with its remote adapter plus `tokio-completion`; `mindcore-sqlite`'s own `serving` feature adds
`spoke-connect`. Their default closure links neither `spoke-connect` nor `libp2p`, and the daemon
enables `serving` on both. An embedding host that serves a peer declares
`default-features = false, features = ["serving"]` and supplies the transport, identity, admission
and publisher itself; one that only calls the facade keeps the default features and links no
transport.

Every form reads and writes the same store through `mindcore-sqlite`, and the cross-process
contract is SPOKE Connect. No HTTP surface exists.

## The Native Shell form

`crates/mindcore-nshm` is not a served surface and carries no transport of its own: it is the only
in-process TypeScript-host form, the in-process module a Native Shell engine links, exporting the
typed `"mindcore"` specifier that TSX imports and nothing beneath it. The host owns the authority root (and the durable journal root
when a staged write needs one), supplies the tenant and the authenticated principal, and decides
when to `await client.close()`; the nshm opens no socket, reads no ambient credential and keeps no
global registry. Its current contract is
[`native-shell-module.md`](../.agents/specs/architecture/native-shell-module.md).

Its writes are the facade's, keyed and receipted: `capture`, `review`, `absorb`, `adopt`,
`knowledgePut`, `knowledgePutCarrier` and `writeDocument` each require an `idempotencyKey` of `1` to
`128` control-free bytes, run the same validated admission and gate the Rust handle runs, and answer
one receipt whose `state`, `replayed`, `requestDigest` and per-target `outcomes` travel beside one
`provenance` naming the principal, Mind, operation, artifact ids, committed revision and timestamps.
`adopt` is exported exactly as far as the host configured it: `OpenClientOptions.adoptionRoute`
(`{ scopeId, sourceCollection }`) is the one shared source both `openMind` and `openMindAs` bind, a
client opened without it answers the fixed `NOT_AUTHORIZED`, and an invalid or empty route is
`INVALID_INPUT` before any authority directory is created.
A repeated key carrying the same request replays one record and the receipt it holds
(`replayed: true`), another request under that key rejects `IDEMPOTENCY_CONFLICT`, and `writeReceipt`
resolves a key only under the handle's own principal and Mind — another principal reads `unknown`
without learning whether the key exists or which digest it binds. A cell principal opens its own
granted handle through `openMindAs`, with a principal fixed at open and no caller switching, and
`issueGrant`, `listGrants` and `revokeGrant` administer the grants behind it; no grant is cached, so a
revocation rejects the next call on an already-open handle. None of this is served: the module opens
no listener and no wire operation changes.

Its manifest's default closure is persistence-only — no default features, no `deliberation`
feature, no `serving` transport, and neither `spoke-connect` nor `libp2p`. It depends on
`mindcore-runtime` with `default-features = false, features = ["spoke"]`; its own `deliberation`
feature forwards `mindcore-runtime/deliberation` and exports `deliberate`. The Rust assertions in
[`crates/mindcore-consumer-tests/tests/serving_feature.rs`](../crates/mindcore-consumer-tests/tests/serving_feature.rs)
and `cargo tree -p mindcore-nshm` both pin that closure. The fixture in
[`fixtures/native-shell-consumer/`](../fixtures/native-shell-consumer) compiles the module headless:
`nsh check` against the declarations Native Shell generates, then `nsh test` for the complete
deterministic journey — the client and handle lifecycles, the keyed writes with their replays,
conflicts and receipts, the cell-principal grant handle and its live revocation, the paged reads past
the 512-row bound and the context pack. A host that needs to serve peers assembles `MindcoreServe` as
above or uses `mindcore-daemon`; the Native Shell form never becomes that listener.

## The reference host

```sh
cargo run --locked -p mindcore-daemon -- --config daemon.toml
cargo run --locked -p mindcore-daemon -- export --config daemon.toml \
  --tenant acme --collection ke_shared_library --entry spec.note --version 1 --out export_dir
cargo run --locked -p mindcore-daemon -- rebuild --config daemon.toml --tenant acme
```

Without a subcommand the binary serves the config's socket. `export` writes one version's
`document.md` and `manifest.json` into `--out` and exits: it reads only the config's `store_path`
as the authority root, takes no store lock and runs no recovery. `rebuild` drops one tenant's
derived projection, replays every head and exits; the tenant must already exist and the rebuild
takes the store lock, so it refuses while a serving daemon holds it. `--help` prints the usage,
and the config file is read once, at start.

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

The top level and every table deny unknown keys, so a typo is a start failure rather than a
silently ignored setting. One `[peers.<peer_id>]` row carries the key the peer's hello must prove,
the `Principal` it answers as and the tenant its knowledge runs on, so the allowlist, the peer keys,
the principal mapping and the tenant cannot disagree. The row's `tenant` selects that principal's
authority database and document repository, and the rows together are what the daemon hands to
`ServeFaces.principal_tenants` as principal → tenant. One principal belongs to exactly one tenant:
two rows naming one principal under different tenants are a start failure.

### Start and stop

The phases run in one order, and every phase begins only after the previous one succeeded:

1. Read and validate the config.
2. Resolve the store's canonical path once, and take the single-instance lock on
   `<store>.lock` **before** the store is opened.
3. Open the store through `MindStore::open`, which runs the embedded migration.
4. Create the journal root and sync its chain, so every entry is durable before the first
   publication writes into it. Directories this start creates are `0700`.
5. Assemble the surface and install both shutdown signals.
6. Bind the Unix socket (`0600`) and run the accept loop. One accepted stream gets its own
   transport and responder in its own task; the responder's first inbound frame is withheld until
   the surface's handlers are registered, so a peer cannot establish a session into an empty
   handler registry.
7. On `SIGTERM` or `SIGINT`, drain in this order: drop the listener so no connection is accepted,
   stop and await the sweeper; close every tracked responder and abort and join the connection
   set; remove the socket name — only while it is still the socket this daemon bound; close the
   store's connection; drain every registered mutating worker; then drop the lock. The process
   exits `0` when the socket name was removed or found absent, and `1` with a `socket:` refusal
   when it could not be removed.

A second instance on the same store is refused by the lock and exits `2`; every other start
failure exits `1`. A store reachable under more than one name is refused rather than locked. A
failed start leaves no listener behind: it removes the socket name it bound, unless the socket's
directory is unwritable, in which case the refusal names the leftover path. What else a failed
start may leave behind is the lock file, a store the lock created and the journal root. A socket
name occupied by anything that is not a socket is refused with its file type and never unlinked; a
socket established to be dead is replaced.

One frame on the wire is a 4-byte big-endian length followed by exactly that many body bytes, and
one frame is one Connect envelope. A length of `0` or larger than 16 MiB is a framing fault that
closes the session. `UnixSocketTransport` is public, so a host that speaks to the daemon builds
the client half from the same type.

### What the daemon composes

| Face | Composed | Carries |
| --- | --- | --- |
| knowledge | always — `ServeFaces.knowledge: true` | `port.knowledge.get`, `port.knowledge.put`, `port.scope.list_knowledge_entries` per Mind |
| history | `history = true` | `history.revisions.get`, `history.revisions.prune` per Mind |
| adoption | `[adoption]` present | `knowledge.adopt` (capability `spoke-knowledge-adoption`) |
| memory family | never — `ServeFaces.memory` is `None` | memory is reached through the tools below, not through `spoke-memory` |
| workflow tools | always | `tools.mindcore.recall_context`, `tools.mindcore.absorb`, `tools.mindcore.deliberate`, `tools.mindcore.read_cognition` |
| knowledge tools | `ServeFaces.knowledge` — always true here | `tools.mindcore.read_container_view`, and the six extension tools `tools.mindcore.knowledge_write_receipt`, `tools.mindcore.delete_knowledge_document`, `tools.mindcore.knowledge_publish_batch`, `tools.mindcore.knowledge_batch_identity`, `tools.mindcore.knowledge_history_get`, `tools.mindcore.assemble_mind_frame` |
| host tools | none | no extra registration |
| providers | none — `MindProviders::default()` | no embedder, reasoner, policy hook or domain lens |

Because no provider is configured, the tools that could use one answer with what they can do
without it: `tools.mindcore.deliberate` cannot complete and answers `InternalError` with
`details.kind = "reasoner_unavailable"`, `tools.mindcore.recall_context` ranks lexically when no
embedder is bound rather than refusing, and `tools.mindcore.absorb` leaves every fresh candidate
`pending` and records that decision durably.
A host that needs vector ranking, reasoning or a policy hook assembles its own surface with the
providers it has (below). An embedding host reaches the same workflows in process through the
`Mind` handle — `recall_context`, `absorb` and `deliberate` — with the providers it bound itself;
neither the daemon nor the runtime supplies a default, so that path has the same absent-provider
behavior.

The manifest's `host_id` is the config's, its roles are `["data-store"]`, and its capabilities and
tools are derived from what is served; the daemon supplies no capability string of its own.

## What the runtime assembles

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

`tenants` is the host's authority cache, and `repos` the one document-store cache over that host's
tenants. The constructor refuses an assembly whose store and cache use different `HostServices`, so
a host that composes non-default services must pass its store's to the cache too —
`.with_host_services(store.host_services().clone())`, as above. `crates/mindcore-runtime/tests/loopback.rs`
composes its surface from the same pair. `reflections` matches the memory adapter instance the host
serves. `publish` is the host's journal publisher: a settlement leg without one is refused by the
binding, and the runtime never supplies a no-op. The engine runs on the same connection the store
serves, so a tool call and a registry read see one snapshot boundary; it never opens a transaction
across provider work.

### Fill `ServeFaces`

| Field | What the host supplies | Constraint |
| --- | --- | --- |
| `manifest` | hello metadata: host id, roles, namespaces | `capabilities` and `tools` are replaced with what is served; every other member stays the host's |
| `memory` | your `ServedMemory` service | `None` composes and advertises no memory face; `spoke-memory-transfer` is earned only by implementing the complete transfer operation set |
| `knowledge` | whether the per-Mind knowledge face is composed | `true` advertises `spoke-knowledge`, `spoke-knowledge-scoped` and `spoke-knowledge-view` together; the face serves every Mind from one composition and resolves the collection from the registry row on every call |
| `history` | whether the per-Mind history face is composed | requires `knowledge`: `true` here with `false` there is an assembly `InvalidInput` refusal before any port exists |
| `adoption` | `Some(AdoptionRoute)`: the one shared source collection, or `None` | describes the source only; see below |
| `principals` | peer id → `Principal` | the mapping the workflow tools and every composed face admit through; never read from the wire |
| `principal_tenants` | principal id → tenant id | the history prune's dedup store sees only Connect's retry key — a principal and no session — so it selects the tenant from this table. The daemon derives both maps from one peer table; a host must supply the same correspondence. No `Default`: every assembly supplies it |
| `providers` | embedder, reasoner, policy hook and domain lens | injected into each workflow call; absent ones follow each workflow's own rule, which degrades except for `deliberate` (above) |
| `tools` | extra host tools | every descriptor is advertised and installed except the runtime's reserved ids — its own eleven tool ids (the four workflow tools, `read_container_view` and the six extension tools) and the retired `tools.mindcore.adopt`, twelve ids in total — which are dropped |

There is no route map. A served call names a Mind through the wire (`space_id`, or the knowledge
scope's `scope_id`), admission maps the peer to its `Principal`, and the Mind's registry row names
the collection and the carrier. No host-supplied field selects a collection per principal.

The knowledge, history and adoption admissions are synchronous callbacks that Connect runs on its
blocking pool; each drives its own store read through a runtime-neutral local driver on the calling
thread, so it needs no Tokio handle of its own. The host still runs its transport tasks and signals
on the runtime it chose — the reference daemon uses a multi-thread Tokio runtime and composes its
`HostServices` from it.

### Build the `ServeFaces` value

Every field the runtime cannot invent is supplied in one value:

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

`principal_tenants` is keyed by principal id and names the same tenant as the `principals`
mapping; the daemon derives both from one `[peers]` table, and a host must supply the same
correspondence.

### Assemble, then register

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

`connect_responder` starts its own receive task and never installs handlers from the manifest.
The ports are per connection — `ports_for_session` binds that connection's session into every
knowledge admission, so two live connections of one peer carry distinct attribution — and binding
the returned negotiation to the same responder is what a retirement decision reads; a session left
unbound keeps the pre-negotiation answer, no retirement. Register before the first dialer connects:
a dialer may invoke an advertised tool as soon as the session is established. The daemon closes the
same window from the transport side by withholding the first frame until registration succeeds.

`assemble_view_policy` is never negotiated: it is the host's current-view policy for a served
`assemble` carrying a current cognition selection, and `mindcore_runtime::assemble_view_policy()`
answers with the same selection the derived `MindState` uses.

### Rotating an embedding identity

`MindcoreSurface::retire_embedding_identity` clears the engine's in-memory query slot and deletes
the stored vectors for that identity. Call it between recalls: a recall already in flight is not
drained, and a fill that commits afterwards recreates rows the call deleted.

## Adoption route

`AdoptionRoute` names a shared source collection and the host-owned scope id peers use to reach it.
It describes the source side only; the destination of every call is the collection the admitted
Mind registered.

Assembly refuses, before any port or registration exists, when:

- the scope id or collection is empty,
- the source collection is the collection of any Mind registered at assembly,
- the source scope id is the id of any Mind registered at assembly,
- the route is configured without `knowledge`.

Every registered Mind is a possible destination, so a collision with one is refused whatever Mind
holds it. A Mind created afterwards can still take a colliding id or collection, and assembly has
already run: the port repeats both registry checks inside the adoption transaction, after the
grant check and before the source is read, and answers the generic `NOT_FOUND`. The invariant
therefore holds without a reassembly, and the caller cannot tell the collision from a missing
source.

The request's `destination_scope_id` selects which Mind the call is admitted against — Connect
hands it to the admission callback as the selector, and that Mind's registry row supplies the
collection. No wire value selects a collection: neither side of a copy is chosen by a request
member. Adoption reuses the knowledge face's admission, so a peer the knowledge face does not
admit cannot adopt, every copy is readable through the same `knowledge.get`/`list`, and a peer
holding no live grant covering both `knowledge_write` and `knowledge_read` in that Mind is refused.

## What gets advertised

The manifest follows the composed faces and the registrations, never a host-supplied capability
string:

- `spoke-memory` when a memory service is attached; `spoke-memory-transfer` only when that service
  reports every one of the five transfer operations. A bare `RemoteMemoryService` reports none.
- `spoke-knowledge`, `spoke-knowledge-scoped` and `spoke-knowledge-view` together when `knowledge`
  is true, and none of them otherwise — without the marker a per-Mind face could not serve a scoped
  `get` or `put` at all. `ke-ownership` is never advertised: every admitted scope carries no
  `viewpoint`, so the flag cannot be honoured and a request naming one is refused rather than
  served.
- `spoke-history` when `history` is true, and never otherwise.
- `spoke-knowledge-adoption` when an adoption source is configured.
- `spoke-judgment` when the `tools.mindcore.deliberate` tool is registered, and one capability id
  per registered tool — the runtime's eleven tool ids when the knowledge face is composed (the four
  workflow tools, `read_container_view` and the six extension tools), plus any host tool that
  survives the reserved-id filter, which also drops the retired `tools.mindcore.adopt`. The
  `mindcore` namespace is advertised when at least one tool is registered.
- The retired product tool `tools.mindcore.adopt` is dropped from every registration: no manifest
  advertises it and no handler answers it. `knowledge.adopt` replaces it; migration details are in
  [Migrating from `tools.mindcore.adopt`](migrating-from-tools-adopt.md).

A face the host does not switch on is never advertised and never served; its operations keep the
dispatch-deny answer rather than a default collection.

## Admission validation

The admitted scope is validated where the face is assembled, because Connect's list merge keeps
only the request's cognition selection: a selection the face does not serve must be refused before
the merge can drop it. The admitted scope must also name the Mind this surface serves — the routed
store refuses any other id.

Host admission is not peer input: an unsupported admitted selection is refused as the same generic
`NotAuthorized` a rejecting resolver returns, never as the caller-declared `InvalidInput` the
routed store keeps for request scopes. The peer learns nothing about what the face does not serve.

## Verify the wiring

`crates/mindcore-runtime/tests/loopback.rs` runs signed in-process Connect sessions against a real
SQLite store, including the negative cases: a face the host did not compose is never advertised
and its ops answer the dispatch deny, and an unserved tool answers `op_unsupported`.
`crates/mindcore-daemon/tests/serve.rs` drives the binary over a real socket: it binds an
owner-only socket, serves a stored entry to a signed dialer, refuses a second instance on the same
store with exit `2`, and drains on `SIGTERM`, removing the socket it bound.
