# Domain concepts

## Knowledge serving

### Standard view

The SPOKE 0.20 primary-collection view and hydration surface, negotiated by
`spoke-knowledge-view` and expressed with v1 entry ids.

### V1 entry id

The identity `v1:<enc(scope_id)>:<enc(entry_id)>` used on the standard path, where
`enc` is the id encoding. It is unique within one serving runtime; independent
runtimes must namespace the scope.

### Request-scoped catalog

The transient prepared document set that exists for one invoke. It is consumed
after projection and is never a long-lived cache.

### Compact handle

A long-lived issuance record containing identity, revision, issuing scope and
exact projected coordinates, but not section text. Old handles survive later
request cleanup and budget refusals.

### Session invoke gate

The per-session serialization boundary that owns one invoke from admission through
its signed response or refusal. It finishes request state before releasing the next
invoke and becomes terminal on connection-ending failure.
