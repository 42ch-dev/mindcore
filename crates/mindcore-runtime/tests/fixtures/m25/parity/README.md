# M25 parity fixtures (`mindcore.parity.v1`)

The shared fixture set for the three-form parity contract
(`.mstar/iterations/m25-s10-standardisation/specs/scoped-parity.md` §4). It is
plain JSON with no Rust, JavaScript or SQL in it: one harness per language seeds
the described fixture state, drives its own form and compares canonical answers.

`vectors.json` is the whole contract. `crates/mindcore-runtime/tests/scoped_parity.rs`
is the Rust reference harness; `bindings/node/test.mjs` consumes the same file for the
binding form.

## Top level

| Member | Meaning |
|--------|---------|
| `format` | Must be `mindcore.parity.v1`. A harness reads no other shape. |
| `now` | The fixed RFC 3339 assembly instant. Every frame request sends it; replay sends the same one. |
| `tenant`, `owner`, `subject`, `foreign_owner` | The tenant, the authenticated principal, its subject, and the owner of the Mind the caller is not admitted to. |
| `shared_collection` | A collection admitted to Mind `a` beside its primary collection. |
| `minds` | Logical Mind names (`a`, `b`, `foreign`) mapped to the Mind ids a harness registers. |
| `documents` | The fixture state to seed before any vector runs. |
| `vectors` | The ordered P1–P20 declarations. |

`documents[]` entries are `{ mind, collection, entry_id, body, write? }`. `collection`
is `primary` (the Mind's registered collection, `mind:<mind-id>`) or `shared`. `body`
is the exact Markdown document the harness publishes (head + disclosure record +
projection walk). `write` is `direct` (default: store publish + disclosure row) or
`gate` (the tenant's write gate, the shape the retained delete vector expects; the
harness activates the tenant before a gate write). A harness must seed every document
before the first vector and must admit `shared_collection` to `a`.

The fixture also gives `owner` a live `recall` grant on the `foreign` Mind that
`foreign_owner` owns: the Mind is visible at the registry read, so P16 opens it and
the view answers the generic `NOT_AUTHORIZED`. A registry-invisible Mind would answer
`NOT_FOUND` at open instead.

## Vectors

```json
{ "id": "P6", "title": "...", "requires": ["P1"], "steps": [ { "op": "...", "mind": "a", "args": {}, "expect": {} } ] }
```

- `id` — `P1` … `P20`.
- `requires` — vector ids that must run first on the same form (the referenced
  answers are the *same form's*, so each form resolves its own dependencies).
- `steps[].mind` — the logical Mind the step addresses, default `a`.
- `steps[].op` — one of the operations below.
- `steps[].argsChecks` — JSON pointer → expected value on the **resolved request**
  (tokens already resolved). It proves what the step sent, not only what came back; it
  is the check that makes P2's replay request provably carry P1's watermark.
- `steps[].expect` — omitted means "compare across forms only". Present means the
  assertions below.

Vectors run in file order, once per form, and the *same* form's earlier steps are
visible to later steps. A harness that shares one fixture database between two forms
must run each vector's steps on both forms before moving to the next vector, so a
mutating vector (P14) is never observed half-applied.

## Operations

Each operation names a value the form can produce; a harness maps it to its own
surface (the facade method, the SPOKE tool or the binding function).

| `op` | `args` | Answer |
|------|--------|--------|
| `assemble_frame` | The complete replay request (`mind_id`, `memory`, `counterparty_id`, `scene_ctx`, `collection`, `retrieval`, `budget`, `now`, optional `host_ext`/`watermark`). | The frame value. |
| `knowledge_view` | `{ entry_id, layers }`. | `KnowledgeViewEntry`. |
| `knowledge_view_list` | `{ layers }`. | `Vec<KnowledgeViewEntry>`. |
| `knowledge_hydrate` | `{ handles }`. | `KnowledgeHydrateResponse`. |
| `knowledge_container_view` | `{ collection?, path, layers, after? }`. | The wire container value: the declared `layers` plus `card`/`children`/`truncated`/`omitted`/`continuation` for the selected layers. |
| `knowledge_history_get` | `{ document_ref: { collection, entry_id }, revision }`. | The history value. |
| `knowledge_delete_document` | `{ document_ref, request_id }`. | The tombstone value. |
| `knowledge_write_receipt` | `{ request_id, digest? }`. | The receipt value (`digest`, `outcomes`, `request_id`, `state`). |
| `bare_list` | none. | `Vec<KnowledgeEntry>` on the old-cohort list. |
| `bare_get` | `{ entry_id }`. | `KnowledgeEntry` on the old-cohort get. |

`knowledge_container_view` over SPOKE takes `scope_id` from the step's Mind; the
harness adds it. The facade returns the typed view, so the in-process harness reduces
it with the same wire projection (`mindcore_spoke::carrier::container_value`) before
comparison. The delete and receipt are reduced with `DeletedDocument::to_value` and
`write_receipt_value`. No other reduction exists.

## Tokens

Any JSON value may be a token object (exactly one `$` key). Tokens resolve before the
step runs, and in `expect` values too.

| Token | Resolves to |
|-------|-------------|
| `{ "$mind": "a" }` | The registered Mind id. |
| `{ "$primary": "a" }` | Mind `a`'s registered collection. |
| `{ "$shared": true }` | `shared_collection`. |
| `{ "$subject": true }` | `subject`. |
| `{ "$now": true }` | `now`. |
| `{ "$v1": ["a", "x"] }` | The canonical v1 id `v1:<enc(mind)>:<enc(entry)>` (the store codec is the oracle). |
| `{ "$args": { "vector": "P1", "set": { ... } } }` | The resolved `args` of that vector's step 0 on the current form, with `set` members replaced. |
| `{ "$ref": { "vector": "P1", "path": "/watermark", "step": 0, "set": { ... } } }` | That step's answer value at the JSON pointer, with `set` replacing top-level members. `step` defaults to 0. The step may be earlier in the same vector. |

## Expectations

Canonical encoding is key-sorted compact JSON (`serde_json::to_string` of a
`serde_json::Value` in Rust, the same sort in the JavaScript harness). Every number is
an integer below `2^53`.

| Member | Assertion |
|--------|-----------|
| `kind` | `ok` or `reject`. A refusal is never an `ok`. |
| `canonical` | The answer's canonical value equals this value exactly. |
| `sameAs` | The answer's canonical value equals the referenced vector's step 0 answer, after `ignore`. |
| `ignore` | JSON pointers removed from both sides of `sameAs`. |
| `checks` | JSON pointer → expected value. An expected `{ "startsWith": "…" }` asserts a string prefix. |
| `excludes` | The answer's canonical bytes do not contain this substring. |
| `code` | The refusal code (`SpokeRejectCode::as_str`, e.g. `INVALID_INPUT`). |
| `details` | The refusal's `details` equals this value. |
| `detailsAbsent` | The refusal carries no `details`. |
| `messagePrefix` | The refusal's message starts with this string. |

Every step, expect or not, is compared across forms: both forms must classify alike
(ok/reject), `ok` answers must canonical-equal, refusals must carry the same `code`
and canonical `details`, and a refusal holds no value. `message` is compared only
through `messagePrefix`, because the served faces deliberately generalise some
messages.

## P1–P20

| # | Steps | What it proves |
|---|-------|----------------|
| P1 | `assemble_frame` | Fresh frame; `host_ext_keys` is `[]`. |
| P2 | `assemble_frame` (P1 + watermark) | Complete replay at the same `now` equals P1. |
| P3 | `assemble_frame` (P1 + stale watermark) | `REVISION_CONFLICT`, no value. |
| P4 | `assemble_frame` (P1 + admitted `host_ext`) | Equal to P1 except `host_ext_keys`. |
| P5 | `assemble_frame` (P1 + `scene`) | `INVALID_INPUT` named `HOST_EXT_DECISION_BEARING`, no value. |
| P6 | `knowledge_view` l0+l1 | The view bytes and handles. |
| P7 | `knowledge_hydrate` | P6's beta handle hydrates to its own text. |
| P8 | `knowledge_hydrate` | A valid never-issued handle answers `{ spans: [] }`. |
| P9 | `knowledge_view` l2 | `INVALID_INPUT`, details `{ reason: "unsupported_view_layer", layer: "l2" }`. The pinned `spoke-operations` 0.20.0 validator supplies exactly those two members; the cohort spec's extra `field` member is not produced by the pinned library, and Mindcore implements no layer logic of its own. |
| P10 | `knowledge_container_view` | The container page bytes. |
| P11 | `knowledge_container_view` l2 | `INVALID_INPUT`, no page. |
| P12 | `knowledge_history_get` | The shared collection's copy, not the primary's. |
| P13 | `knowledge_history_get` revision 999 | The retained `NOT_FOUND`. |
| P14 | `knowledge_delete_document` ×2 | The tombstone, then the idempotent replay. |
| P15 | `knowledge_write_receipt` | The four-member unknown receipt, no receipt body. |
| P16 | `knowledge_view` foreign Mind | `NOT_AUTHORIZED`, no details. |
| P17 | `knowledge_history_get` ×2 | Same local id, two collections, two bodies. |
| P18 | view ×2, hydrate ×2 | Two Minds, same local id and revision, own bytes and handles. |
| P19 | view ×3 | `ENTRY_ID_BARE`, `ENTRY_ID_MALFORMED`, `ENTRY_ID_SCOPE_MISMATCH`. |
| P20 | `knowledge_view_list`, `bare_list`, `bare_get` | Bare ids on the old cohort; the `v1:` string is an unknown local id. |

P14 shares one fixture database between the forms in the Rust harness, so after the
in-process form has deleted `spec.delete` the SPOKE form's first step observes the
tombstone and replays the same request id: both steps still answer the same tombstone
bytes. A fresh-wire delete is already proven by the retained V14 vector; the parity
vector's contract is cross-form byte equality.

## Frame settings

Frame parity runs on a fixture served with `reflections = false` and again on a
fixture served with `reflections = true`. On the `true` fixture the harness drives
three forms for P1–P4: the `Mind` facade (which assembles with the in-process default),
`frame_tool::assemble(…, true, …)` and the SPOKE `tools.mindcore.assemble_mind_frame`
tool under the `reflections = true` serve. All three must answer canonical-equal
frames, so the facade cannot silently diverge from the served tool.
