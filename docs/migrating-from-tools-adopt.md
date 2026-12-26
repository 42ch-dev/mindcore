# Migrate from `tools.mindcore.adopt`

Adoption is served only as the published protocol operation `knowledge.adopt` under the `spoke-knowledge-adoption` capability, and it requires `spoke-knowledge`.
The private product tool `tools.mindcore.adopt` is removed.
The runtime drops that ID from every host registration, so no manifest advertises it and no handler answers it.

## Update your request and response fields

Map callers from the removed product tool to `knowledge.adopt` as follows.

| Product tool | Protocol operation |
| --- | --- |
| `entry_id` | `source_entry_id` |
| Positive integer `expected_source_revision` | Positive integer `source_revision` |
| None | `source_scope_id`, required. Must equal `AdoptionRoute.scope_id` in `ServeFaces.adoption`. |
| None | `destination_scope_id`, required. The admitted Mind's scope ID. |
| None | `idempotency_key`, required. `1` to `128` code points. |
| None | `destination_entry_id`, optional. If absent, the copy takes the resolved terminal entry ID. |
| `outcome` `created` | `outcome` `adopted` |
| `outcome` `already_present`, `entry` | Unchanged |

## Target the admitted Mind collection

The destination is no longer per principal.
`knowledge.adopt` writes the copy into the knowledge collection of the Mind that admitted the call, which is the same collection that Mind's `knowledge.get` and `knowledge.list` read.
Any copy is therefore readable through the same `knowledge.get` and `knowledge.list` operations that admitted the adoption.

No host field and no wire member picks that collection.
`destination_scope_id` selects the Mind, and the Mind's registry row supplies the collection it serves.

Slot rules apply per collection.

- Each collection holds one slot per `destination_entry_id`, and the first adoption claims that slot.
- A repeat returns `already_present` with the stored copy only when its anchor names the same source revision.
- Adopting at a different revision fails with `REVISION_CONFLICT` and `details.adopted_revision`.
- A peer whose admitted selection hides the copy receives the occupancy refusal instead of the copy.

Adoption checks no workflow-facing setting.
It requires one live grant in that Mind's space covering both `knowledge_write` and `knowledge_read`.

## Fix breaking assembly changes

Hosts that pointed the adoption source at a collection served by a Mind previously assembled, because the copy went to a per-principal collection.
Assembly now refuses that configuration with `InvalidInput` and the message `"the adoption source <collection> is a registered Mind's knowledge collection"`.
Assembly also refuses a source scope ID equal to any registered Mind's ID.

Because every registered Mind is a possible destination, any collision fails assembly.
The port repeats both checks on each call, because a Mind created after assembly can still claim a colliding ID or collection.

Update your host configuration with these two steps.

1. Name a distinct adoption source collection that differs from every registered Mind's knowledge collection, and choose a scope ID that differs from every registered Mind's ID.
2. Remove any expectation that configuration names an adoption destination. The admitted Mind's registry row is the destination.

## Account for behavior changes

Two runtime behaviors changed from `tools.mindcore.adopt`.

- **Knowledge grants are always required.** Admission runs the Mind admission and then checks the operation grant.
  A peer that the knowledge admission rejects, or one whose live grant lacks both `knowledge_write` and `knowledge_read`, receives `NOT_AUTHORIZED`.
  This check also applies to replayed adoptions, because admission runs before Connect returns the recorded outcome.
- **Sources resolve through their retirement chain first.** An adopted entry anchor names the live terminal instead of a retired hop.
  A chain that cannot resolve because of a cycle, an ambiguous merge, a missing hop, or more than 32 edges fails with `SOURCE_RETIRED` and `details.retirement_chain`.

## Handle refusal codes

Local refusals match the protocol refusal vocabulary.

| Refusal | Meaning |
| --- | --- |
| `NOT_FOUND` | Missing, private, or out-of-scope source |
| `REVISION_CONFLICT` | Copy already adopted at another revision (`details.adopted_revision`) |
| `NOT_AUTHORIZED` | Another destination scope |
| `ADOPTION_ANCHOR_IMMUTABLE` | A put that would detach a stored anchor |

The contract reset for `owner` and `disclosure` is not applied.
A copy inherits the governance of its source.

## Check storage compatibility

The first upload to crates.io fixed the migration set.
Existing migration files are immutable, and new schema arrives only as appended files.
`tooling/migrations/migrations.lock.json` locks that set.
It is written in the release pull request and re-checked on the tagged commit.

A database whose applied migrations match the embedded set reopens normally and keeps its records.
A pre-release checkout whose `0001_init.sql` differs from the locked file is refused.
See [Storage compatibility](storage-compatibility.md) for the full contract.

`MindStore::open` takes the store root open lock, classifies `_sqlx_migrations` on one connection, and migrates forward from a known prefix.
When a database cannot be served, `open` returns one of these typed refusals and leaves its bytes intact, including any pending `-wal` file.

- `schema_newer` requires a build that embeds every applied version.
- `schema_divergent` covers both a changed checksum and a subset with a gap (matching `SchemaRefusalKind::DivergentSchema` in [Storage compatibility](storage-compatibility.md)).
  A changed checksum opens only under a build whose embedded file for that version matches the recorded checksum.
  A gap is refused by any build whose embedded set still names the missing version, including the producing build while it does; it opens under a build whose embedded set begins with the observed applied versions and matches their checksums, or from a known-good copy.
- `schema_unrecognized` (a nonempty file with user tables and a missing or empty `_sqlx_migrations` table) requires a known-good copy or a diagnosed repair.
- `schema_dirty` requires a known-good copy or a diagnosed repair.

Keep a refused store or a copy with its sidecars.
Never treat recreating the store or downgrading as a recovery step.
See [Storage compatibility](storage-compatibility.md) for full recovery rules per refusal kind.
