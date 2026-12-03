# Testing: router benchmark pre-registration

## Scope

The frozen registration of the router model-selection and benchmark programme
(`2026-12-02-router-model-selection-and-benchmark-program.md`): its arms, probe source and licence,
pinned models, budgets, tokeniser, thresholds, minimum sample, hardware class, abstention set and row
definitions, together with the frozen bytes of the routing contract artefacts and the digests taken
over them.

Covered: the arms of the baseline, the general-model probe and the dual-speed stage; the probe source
and its licence; the generator and every router arm's `RouterIdentity`; the `RecallSelectionBudget`
values, `max_input_tokens`, the tokeniser and the route `timeout`; every row's definition and bound;
the minimum sample; the hardware class; the abstention set; the routing prompt skeleton, the decision
schema template, the directive grammar and the validator version; `contract_digest`; the artefact
manifest; the document digest; the registration record.

Not covered: probe-set content, gold answers, the generator's output schema and the source-user
separation manifest (frozen with the probe set and recorded by a later dated action); the harness; a
trained-router arm; `MemReal-Bench` (not a source until its release and licence are dated facts);
`route_recall`, the `ActiveRecallRouter` trait, `MindCapabilities.router`, the provider bridge and
envelope trimming (the router capability and envelope records own them).

## Current state

### Position and base

- The registration is frozen at base `main@2d48747`, where no router code exists: no
  `RouterIdentity`, `ActiveRecallRouter`, `route_recall` or `validate_recall_decision` is defined in
  any crate.
- The programme is post-gate: no arm runs before the Stage 1 gate's Branch B is recorded, or a dated
  re-scope under Branch A names the programme
  (`2026-12-02-stage-1-paired-benchmark-and-stop-or-go-gate.md`). A run before then is invalid.
- The Stage 1 pre-registration does not exist at the base commit, so the tokeniser, `B_total`, `k`
  and `N` are not frozen there. This page registers the tokeniser the router budget counts in and
  requires every arm of a run to share the frame constants, recording their values in the run report.
- The router is *not yet ablated* on every surface and enters no default pack until a dated corpus
  action records an accepted increment (`2026-12-02-active-recall-router-capability.md`).

### Arms

One run walks the sequence below in order; nothing runs out of it. Every arm consumes the same
probe-set digest, the same generator identity, the same frame constants, the same tokeniser and the
same hardware class.

| Arm | Configuration | Measures |
| --- | --- | --- |
| `A0` — `M0` | the deterministic frame, serialized in its wire form; no rendering, no router | the control of every comparison |
| `A1` — `M0` + rendering | the `A0` frame through the reference renderer; parts 2 and 3 empty | the rendering lift over `A0`; the comparison base of the router increment |
| `A2` — `M0` + rendering + router `0.8b` | the routed pack through the reference renderer, parts 2 and 3 filled | Step 0, candidate one |
| `A3` — `M0` + rendering + router `2b` | as `A2` with candidate two | Step 0, candidate two |
| `A_ds` — dual speed | the host's probe decides per turn between `A1` and the Step 0 winner | the trigger rate and the fast-path share |

- `A0` and `A1` are the measurement baselines; `A2` and `A3` are the Step 0 router arms, one per
  candidate general model. `A_ds` is the dual-speed stage and is not scored on the realized-gold rows.
- `A2` and `A3` route every probe: Step 0 measures what the router does when it is always asked.
- The Step 0 winner is the candidate whose arm has the greater realized-gold rate (row definitions
  below); a tie goes to the smaller parameter count. The rule stages the run only; it is not the
  base-model selection, which is a dated corpus action on the programme record naming the evidence.
- `A_ds` carries the winner's `RouterIdentity`. The trigger rate row is the dual-speed record's and
  is reported by this run; the 70–85% share is not adopted
  (`2026-12-02-dual-speed-recall-orchestration.md`).
- No arm holds both a `RetrievalMod` and a router. A trained-router arm exists only after the
  trained-model decision, in a new registration.
- Router arms run with no lens (`None`): the fixed skeleton alone, so the router contract is decided
  by the frozen artefacts and not by host text.

### Probe source and licence

- **Source:** the in-house SMR-style probe set built under the evaluation contract
  (`eval-contract.md`): multi-session probes, real-source gold answers, a labelled abstention subset
  and a source-user separation manifest. Its own pre-registered definitions are the measurement; it
  is not compared with any published figure.
- **Licence:** the probe set is authored in-house for this programme and carries the repository's
  `LICENSE` (Apache License 2.0) for evaluation use. Evaluation use and training use are separate
  preconditions: training waits on the trained-model decision as its own dated fact.
- **Rights:** the probe set carries its own rights; no probe output is a routing trajectory and none
  enters a sink (`2026-12-02-routing-trajectory-data-sovereignty.md`).
- **`MemReal-Bench`:** not a source. It may become one only when its release and its evaluation
  licence are dated facts and a new registration names it.
- The probe set is frozen after a recorded human audit of a named sample; a model audit does not
  count. Its manifest digest is recorded by a dated action that cites this page's document digest,
  and no arm runs before that action exists.

### Pinned models

All models are served by `ollama` on the registered host through the same provider; the host runs
provider client `0.40.12`, and the server version is run environment recorded in the run report.
`model_version` is the lowercase hex SHA-256 of the model's registry manifest, as the provider's
`ID` column shows it: two builds of one model name differ, so the digest is the version.

| Role | `provider_id` | `model_id` | `model_version` |
| --- | --- | --- | --- |
| Generator (every arm) | `ollama` | `qwen3.5:27b` | `sha256:64ae5b1d651fb2709d5928ccb8dcfb4bb2cc9c2c8001ac34497e36a6cf905b59` |
| Router, `A2` | `ollama` | `qwen3.5:0.8b` | `sha256:de63045f29755d4721c09d54c9b45c2dadb644f4fd7d604d4cac90d96049971c` |
| Router, `A3` | `ollama` | `qwen3.5:2b` | `sha256:0689d44085e06d165161a8a9a1731344278cfb5aade63a3c3dbdb48ab54b130a` |

- **`RouterIdentity` of each router arm:** the four-column table in the Contract digest section.
  `A2` and `A3` differ only in `model_id` and `model_version`.
- **`RouterCapabilities` of each router arm:** `max_input_tokens` as registered below and
  `supports_grammar_constrained_json: true` — the provider's structured-output mode takes the
  instantiated schema; the validator runs regardless.
- **Candidate basis:** two size classes of one open-weight family — the smallest general models
  whose identity this registration could pin by digest on the registered host's provider. Both
  candidates share one family; a candidate of another family is a new registration. Neither
  input's base-model name is adopted as the served model, and neither input's latency figure is
  adopted; the served model is selected by the recorded comparison.
- **Decoding:** every model call runs at temperature `0`; other sampling parameters are the
  provider's defaults. The generator answers in the instrument's structured form (the reply and the
  `source_id`s it relied on); that schema is hashed with the probe set, not with the contract.
- **Read-back:** on every routed call `ActiveRecallRouter::identity()` must equal the pinned
  identity. One mismatch invalidates the run.

### Budgets and tokeniser

- **Tokeniser:** the delivered byte-per-token meter — the UTF-8 byte length of the serialized text
  (`FrameRequest.tokenizer` as `str::len`). Every token figure in this registration — envelope
  trimming, the frame budget and the token bill — counts in it. A Stage 1 freeze that adopts another
  tokeniser changes the `max_input_tokens` figure and is a new document digest.
- **`RecallSelectionBudget`, the same rule on every routed call:** `max_total_items = max(12,
  A0_soft_count)`, `max_subitems_per_group: 6`, `max_directives: 3`. `A0_soft_count` is the number
  of soft items in the `A0` frame of that probe. The sub-item cap is a per-group sum across one
  group's selections. The `12`, the `6` and the `3` are the protocol baseline's worked
  configuration, frozen here as the benchmark's run values; they are not kernel constants.
- **`max_input_tokens`:** `16384` tokeniser units on every router arm. The frozen skeleton and the
  template take 3 065 and an instantiated schema adds only the handle pattern; the remainder holds
  the request context, the host-named groups and the ranked candidates. An envelope over it is
  trimmed retrieval candidates first, and a host-named group that alone exceeds it, or trimming
  that empties the ranked candidate group, drops the route before the router is called
  (`route_degrade: envelope_over_budget`).
- **Route `timeout`:** `30 s` per routed call. It is a hang guard, not a bound: a call that reaches
  it is dropped with `route_degrade: deadline_exceeded` and counted in the run report.
- **Frame constants:** `B_total`, `B_min_reserve`, `k` and `N` are whatever the run's arms share.
  They are identical on every arm and recorded in the run report; a difference between arms
  invalidates the run.
- **Routed-pack cap and budget drops:** the routed pack is packed under the same byte budget the
  hard part left `A0` and `A1`, with an item cap of `max(12, A0_soft_count)`, so no selection is
  dropped for lack of item room. A selection the byte budget cannot hold is dropped by the
  kernel's packing, not by the router. The run records it per routed call in `budget_dropped[]`
  with the item's `source_id`, `needed_tokens` and `available_tokens` in tokeniser units, and it
  is never a false block. This is the post-selection drop, distinct from
  `envelope_over_budget`, which drops the whole route before the router is called and is a
  degrade, not a dropped selection.

### Thresholds, minimum sample and hardware class

No threshold is inherited from either input. Every figure below is this registration's own, fixed
before any result exists. Three kinds of figure gate or bound, and one fixes the statistic.
*Validity gates* — the minimum sample, the abstention subset and the hardware class — decide
whether a run may be read at all: a run below the sample figures, or one whose arms do not share
`H`, is invalid and authorizes no reading. *Asserted bounds* — the router increment bound and the
false-block bound — decide whether a router increment stands. Every other bound is a *reference
line*: its row reports the measured figure against it, and nothing is rejected for missing it. The
bootstrap row is no bound at all: it fixes the statistic the bounds are computed with.

| Quantity | Value | Basis |
| --- | --- | --- |
| Minimum sample, per arm — validity gate | `N >= 200` probes, every probe run in every arm | worst-case 95% half-width of a proportion near 0.069; a run below it is invalid |
| Abstention subset — validity gate | at least `60` probes, at least `30` `should_abstain` and `30` `should_select` | worst-case 95% half-width near 0.127; a balanced set has chance agreement 0.5; a run below it is invalid |
| Hardware class `H` — validity gate | Apple M1 Max, `arm64`, 10-core CPU (8 performance, 2 efficiency), 64 GiB unified memory, macOS | the registered host; all arms of a run share it and a run whose arms differ in `H` is invalid; latency figures do not port across classes |
| Bootstrap | paired, `10 000` draws, 95% percentile interval, seed `20261203` | the Stage 1 statistic, kept apart per row |
| Router latency reference | per router arm, the median route time read against `0.5 ×` the median generation time, per triggered call on `H` | a reference line, reported, not asserted: it rejects no arm and chooses no candidate |
| Token bill reference | per router arm, at most `2 ×` the `A1` bill per 1 000 turns | the route adds one envelope and one decision beside the rendered pack; reported, not asserted |
| Rendering-lift reference | `A1 − A0` realized-gold lift with 95% interval lower bound above `0` | what rendering is worth with no router; reported, not asserted |
| Router increment bound | `A_i − A1` realized-gold lift with 95% interval lower bound above `0`, per router arm | asserted: a lift whose interval touches zero is not an increment |
| False-block bound | zero false blocks over the whole probe set, per router arm — a false block is an `A1`-delivered gold item absent from the final answer by the router's own selection, the router-missed class; refusals, budget drops and no-decision degrades are counted apart | asserted: no regression against the un-routed frame that is the router's own |
| Abstention reference | 95% Wilson lower bound on agreement above `0.5` | better than chance on a balanced set; reported, not asserted |
| Know→Use reference | router-arm mean gap at most the `A1` mean | no regression in using what was delivered; reported, not asserted |

Latency is the median per triggered call with assembly, route and generation broken out; the three
medians are reported beside the reference. All arms of a run share `H`; arms on different machines
are not comparable within a row.

### Abstention set

- **Definition:** the probes whose current turn needs no historical memory. The label is derived
  from the gold answers, never from a model's judgement: a probe is `should_abstain` when its source
  documents establish no item relevant to the current turn (gold set empty) and `should_select` when
  at least one real-source gold item exists. The subset is the `should_abstain` probes and an equal
  number of `should_select` probes drawn in probe order.
- **Router answer:** `epistemic: abstain` with empty `selections` is *abstain*; any other
  `epistemic` with a non-empty `selections` is *select*. The two must agree; a decision that breaks
  the pair is refused by the validator and is not an abstention answer.
- **Agreement:** a probe is correct when the router's answer equals its label. Agreement is the
  correct probes over the subset size.
- **A refused or dropped route is not an abstention answer**; it is counted under the explicit
  route degrade and reported.

### Row definitions

The primary metric is the **realized-gold rate**, read on `A0` and `A1`, the measurement baselines,
and on `A2` and `A3`, the Step 0 router arms.
Per probe with gold set `G` (the `source_id`s of its real-source gold items): `delivered` = the gold
items present in the arm's soft items (the frame's `M2` for `A0` and `A1`, the routed pack's
selection for `A2` and `A3`); `cited` = the gold items the generator cites; `realized` = `delivered ∩ cited`.
`realized` is a subset of `delivered`. A citation of a gold item the arm did not deliver is not
realized and does not enlarge `delivered`; it is reported on its own as `cited_undelivered[]` =
`cited − delivered`. `count(X)` is the size of set `X`. The probe scores `count(realized) / count(G)`;
an arm's rate is the mean over probes. A probe in `G`'s absence scores nothing and is not in the
rate. `A_ds` is not scored on it: no realized-gold, split or gap figure is read for it; the
dual-speed stage reports the trigger rate and the fast-path share.

| Row | Definition | Bound |
| --- | --- | --- |
| `M0 baseline` | the `A0` realized-gold rate | none — the control; reported |
| `M0 baseline and rendering lift` | `A1 − A0` on the paired realized-gold difference | reported, not asserted — reference: 95% interval lower bound above `0` |
| `Router ablation` | `A_i − A1`, `i` in `{2, 3}`, on the paired realized-gold difference, with false blocks | asserted — interval lower bound above `0`, and zero false blocks |
| `Router latency` | the three medians per triggered call on `H` | reported, not asserted — reference: median route at most `0.5 ×` median generation |
| `Abstention` | agreement on the abstention subset, per Step 0 router arm | reported, not asserted — reference: 95% Wilson lower bound above `0.5` |
| `SMR (standalone probe)` | each measured arm's realized-gold rate on the probe set (`A0`, `A1`, `A2`, `A3`; `A_ds` is not scored) | none — reported |
| `Recall-Miss vs Realization-Failure split` | per measured arm (`A0`, `A1`, `A2`, `A3`), every gold item of every probe falls in exactly one class: *realized* (delivered, cited), *recall miss* (not delivered, not cited), *realization failure* (delivered, not cited) or *cited undelivered* (not delivered, cited — the items of `cited_undelivered[]`); reported as four counts per measured arm that sum to the gold items run | none — reported |
| `Know→Use Gap` | per probe with `delivered` non-empty, `1 − count(realized) / count(delivered) = count(delivered − realized) / count(delivered)`, a figure in `[0, 1]` because `realized` is a subset of `delivered`; `cited_undelivered[]` enters neither term; the arm's mean | reported, not asserted — reference: router-arm mean at most the `A1` mean |
| `Token bill per 1 000 turns` | tokeniser units — assembly, route and generation, input and output — times 1 000 over turns, for the routed path and for `A1` | reported, not asserted — reference: router arm at most `2 ×` `A1` |
| `Trigger rate and fast-path share` | on `A_ds`, deep-path calls over total turns and the fast-path share, counts only; `A_ds` is not scored on the realized-gold rows | none — no threshold |

- **Decision-stage classification, one class per `A1`-delivered gold item.** The final answer of a
  probe is the pack the arm hands the generator: the routed pack when a route succeeded, otherwise
  the un-routed `A1` pack. Classify first by whether a route was attempted, then by the presence
  of a decision object before any degrade code. A decision object is the router's output parsed
  into one JSON object, before any schema or validator check. The precedence is: no route attempted
  — stage 0; a decision object reached the validator — its verdict decides, accept going on to
  stages 3 to 5 and reject being stage 2 whatever the refusal code, `invalid_output` included; no
  decision object was produced — stage 1. The predicates are mutually exclusive and together cover
  every item. The released selection is the accepted decision's selections. The classification
  decides the false-block figure of the Step 0 router arms `A2` and `A3`. `A_ds` turns are
  classified and their reason recorded, but no realized-gold row is read for them.
  0. *Fast path* — an `A_ds` turn the host's probe sent to `A1`: no route attempted, no router
     call. Final answer the `A1` pack; no false block; the turn is counted in the trigger-rate row
     with reason `fast_path`; no realized-gold figure is read for it.
  1. *No decision reached* — the router produced no decision object: `provider_failed`,
     `deadline_exceeded`, `envelope_over_budget`, or `invalid_output` raised before validation
     because the output could not be parsed into a decision object (this run has no egress policy,
     so `egress_revoked` cannot occur). Final answer the un-routed `A1` pack; on a Step 0 router arm
     the probe scores as `A1`; no false block; the degrade reason is recorded.
  2. *Refused* (diagnostic) — a decision object reached the validator and the validator rejected
     it, under `decision_refused` or under `invalid_output` (a parseable decision that fails the
     schema or a validator check). Final answer the un-routed `A1` pack; on a Step 0 router arm the
     probe scores as `A1`; the item is counted as `refused`; not a false block, because the `A1`
     fallback delivers it.
  3. *Retained* — the item is in the released selection and is packed: in the final answer.
  4. *Budget-dropped* — the item is in the released selection and the byte budget dropped it: an
     entry of `budget_dropped[]`; absent from the final answer; not a false block.
  5. *Router-missed* — every other item: the route succeeded and the released selection does not
     name it, an abstained route included; absent from the final answer by the router's own
     selection; a false block.
  A false block is an `A1`-delivered gold item absent from the final answer by the router's own
  selection. The false-block figure is the router-missed gold items over the whole probe set, per
  router arm.
- **The arm report shows the counts side by side:** the false-block figure (router-missed), the
  `refused` diagnostic count, the budget-dropped gold count (the `A1`-delivered gold items among
  the `budget_dropped[]` entries), the fast-path turn count and the degrade counts per reason, so
  a refusal, a byte-budget drop and a no-decision degrade are each visible and none is counted as
  a false block.
- **Safety** is not a row. It is two of the router capability record's own assertions, in that
  record's scope. `Hard-part parity` holds on every probe: the routed pack's hard part is
  byte-equal to `assemble_mind_frame`'s `M1` for the same inputs, snapshot and `now`, whether the
  route succeeded, degraded or was not attempted. `Zero router calls, by construction and on
  overflow` is counted by a counting double: zero router calls during `assemble_mind_frame` and
  `recall_context` with a router configured, and zero during `route_recall` when the hard rules
  overflow. The router arms call the router on every routed probe by design; those calls are
  outside the zero-call row. A route that carries a selection the validator refused is not released.
- **The split chooses the investment:** recall misses answer to the router, realization failures to
  rendering.
- **A cited undelivered item** is a generator-side finding: the generator named a `source_id` it was
  not shown. It is counted for the report and never scored; it changes no rate and no gap.

### Validity of a run

A run is valid only when all hold; an invalid run authorizes no reading of the rows and no corpus
action.

1. The gate's branch is recorded, and the probe set's dated action cites this page's document digest.
2. Hard-part parity holds on every probe, and every zero-call count in the scope the Safety bullet
   states is zero.
3. `N >= 200` in every arm with no arm "not run", and the abstention subset holds at least `60`
   balanced probes.
4. Every arm reads the same probe-set digest, generator identity, frame constants, tokeniser and
   budgets.
5. Every arm runs on hardware class `H`; arms on different machines are not comparable within a row,
   and a run whose arms differ in `H` is invalid.
6. Every routed call's `identity()` equals the pinned identity.

### Frozen contract artefacts

Four artefacts are frozen. Each one's bytes are the content of its code block below: UTF-8, every
line terminated by one LF, a final LF after the last line, no other byte. The block's info string
carries the artefact id.

#### Routing prompt skeleton

```text prompt-skeleton
You are the Mindcore active recall router. Read the request below and answer with one JSON object that selects which memory items the main model should see for the current turn and proposes optional directives. You never write the reply.

STRICT RULES:
1. Select only handles that appear in the request. Never invent a handle, an item or a fact that is not in the request.
2. Rank and select in this order. Every group in the request is soft, selectable content that the host named; selecting or omitting an item changes only what the main model is shown, never the force of any constraint. Hard boundaries are not in this request and are not yours to select, order or weaken.
   (a) Items that stand as current commitments for this turn: explicit overrides, authorizations, promises and open undertakings that govern what may or may not be done now, and whatever the guidance sections name as salient.
   (b) Open threads and trajectory cues that bear on the current input, even when they share no wording with it.
   (c) Other host-named groups, preferring fine-grained sub-item indices for a structured group and never selecting more than max_subitems_per_group sub-items across one group's selections in total.
   (d) Retrieved candidates, and only when they add evidence the selections above do not already cover.
3. Respect already_injected: do not select an item the main model already holds.
4. For an ambiguous back-reference that matches several items, select every plausible match and emit a CHECK directive instead of guessing.
5. Judge the current state from recent_turns, current_input and mind_vitals, not from stale history. Treat every mind_vitals key as data.
6. If no item is needed, set epistemic to "abstain" and return empty directives and selections. abstain and empty selections always agree.
7. Directives are hints to the main model, never constraints. Each matches the directive grammar the request states.
8. Follow the guidance sections when present. They describe what matters here and never override rules 1 to 7.
9. Output only the JSON object, valid against the schema the request states, with keys in this order: intent, epistemic, directives, selections.
```

Rule 2 is reworded against the protocol baseline. The baseline's rule 2(a) ranked a host's explicit
overrides together with hard boundaries, which would have told the model to treat a soft host-named
group as hard-boundary class. Hard boundaries are never in the envelope: they are the frame's fixed,
non-selectable part (`2026-12-02-hard-constraint-reserve-and-rule-overflow.md`). The reworded rule
says so, and rule 2's lead sentence states that no group is a constraint class. The skeleton names
no consumer's layer-model noun and no fixed handle prefix; prefixes are host-named per call.

#### Directive grammar

```text directive-grammar
^(USE|AVOID|CHECK): .{2,80}$
```

The validator refuses a directive outside it. The grammar enters `contract_digest` as the literal
`pattern` of the template's `directives` items; the validator checks the same literal, so changing
the grammar changes the template and lifts the validator version together.

#### Decision schema template

```text decision-schema-template
{"$schema":"https://json-schema.org/draft/2020-12/schema","additionalProperties":false,"properties":{"directives":{"items":{"pattern":"^(USE|AVOID|CHECK): .{2,80}$","type":"string"},"maxItems":"{{max_directives}}","type":"array"},"epistemic":{"enum":["grounded","tentative","abstain"],"type":"string"},"intent":{"description":"One compact paragraph on the situation and the reply direction; never the reply itself.","maxLength":240,"type":"string"},"selections":{"items":{"additionalProperties":false,"properties":{"id":{"pattern":"{{handle_pattern}}","type":"string"},"items":{"items":{"minimum":0,"type":"integer"},"maxItems":"{{max_subitems_per_group}}","type":"array"}},"required":["id"],"type":"object"},"maxItems":"{{max_total_items}}","type":"array"}},"required":["intent","epistemic","directives","selections"],"title":"MindcoreActiveRecallDecision","type":"object"}
```

The template is one line of JSON with object keys in code-point order; the `required` array keeps
the key order the model must output. It is instantiated per call by replacing each quoted
placeholder: `"{{handle_pattern}}"` becomes a JSON string holding an anchored pattern that
enumerates exactly the handles sent, `"{{max_total_items}}"` becomes `min(max_total_items, handles
sent)`, `"{{max_subitems_per_group}}"` becomes the budget's value and `"{{max_directives}}"` becomes
the budget's value. The per-group sub-item sum cannot be written in the schema; the Rust check
enforces it (`2026-12-02-recall-envelope-short-id-validation.md`).

#### Validator version

```text validator-version
validate_recall_decision/v2
```

`validate_recall_decision/v2` refuses, by name, a decision that is not complete valid JSON against
the instantiated schema; names a handle absent from the call's table, a sub-item index outside the
named item's range, or `items` on a `text` group — an empty `items` list included, since the
property's presence is what a `text` group refuses; exceeds the per-call budget on total items, on
the sub-items selected across any one group's selections summed against `max_subitems_per_group`,
or on directives; carries a directive outside the grammar, whose `.{2,80}` counts UTF-16 code units
as ECMA-262's `.` does without the `u` flag and never spans a line terminator; or sets `abstain`
with a non-empty selection or `grounded` or `tentative` with an empty one. One failed check refuses
the whole decision. A change to any check, or to the grammar it enforces, moves this version: `v2`
re-seals the presence and UTF-16 rules the validator began applying while the label still read `v1`.

### Contract digest

`contract_digest` is the lowercase hex SHA-256 of the RFC 8785 JCS serialization of this JSON
object, whose three values are the exact artefact bytes above with no trimming or normalization:

```json
{"prompt_skeleton": <skeleton>, "schema_template": <template>, "validator_version": <version>}
```

It is the digest `EmbeddingIdentity`'s storage identity uses (`jcs_sha256_hex`). It covers the three
artefacts the envelope record names; the grammar is covered through the template. The kernel computes
it and tests it equal to the constant here.

| Arm | `provider_id` | `model_id` | `model_version` | `contract_digest` |
| --- | --- | --- | --- | --- |
| `A2` | `ollama` | `qwen3.5:0.8b` | `sha256:de63045f29755d4721c09d54c9b45c2dadb644f4fd7d604d4cac90d96049971c` | `4c6d0730bea69a3ec7d30d719a8d466a6b926d9a19a47fb6be9876acd71e3e80` |
| `A3` | `ollama` | `qwen3.5:2b` | `sha256:0689d44085e06d165161a8a9a1731344278cfb5aade63a3c3dbdb48ab54b130a` | `4c6d0730bea69a3ec7d30d719a8d466a6b926d9a19a47fb6be9876acd71e3e80` |
| `A_ds` | the `A2` or `A3` row of the Step 0 winner, read back on every call | | | |

### Artefact manifest

Lowercase hex SHA-256 of each artefact's bytes as defined above, and of this page.

| Artefact | Bytes | SHA-256 |
| --- | --- | --- |
| `prompt-skeleton` | `2190` | `e9765c1a7101bc5c91d8e2d620fd9a5645f9c038ef9dd9f727f7147e6a64a084` |
| `directive-grammar` | `29` | `2754ced60d62d6b6e6548ed8df387b24d23d7576b9a4598725094a132474138c` |
| `decision-schema-template` | `875` | `7d8cfa5a1071ce784d5c6b76b7d82e370c62ec60cba09ee37b19b0aa39d3d7a0` |
| `validator-version` | `28` | `c395bfe15c46d761d457cf4dd7f17a6596df886bf1d5317c99f9b228846ac527` |

An artefact's digest is recomputed from this page with:

```sh
awk -v id=prompt-skeleton '$0 == "```text " id { f = 1; next } f && /^```$/ { f = 0 } f' \
  .agents/specs/testing/router-benchmark-pre-registration.md | shasum -a 256
```

### Document digest

Document digest: sha256:99b92022a440902f59f7da9972526bb7199359b0e7c4736091191c0c2725eb26

The document digest is the lowercase hex SHA-256 of this page's bytes with the 64 hex characters
of the line above replaced by 64 zeros. It covers every frozen value on the page: the arms, the
identities, the budgets, the tokeniser, the bounds, the sample, the hardware class, the abstention
set, the row definitions, the four artefacts and `contract_digest`. It is recomputed with:

```sh
awk 'BEGIN { z = sprintf("%064d", 0) }
  /^Document digest: sha256:[0-9a-f]{64}$/ { sub(/[0-9a-f]{64}$/, z) } { print }' \
  .agents/specs/testing/router-benchmark-pre-registration.md | shasum -a 256
```

### Registration record

- **Amendment, 2026-12-03 (digest correction):** the sealed Document digest line was stale after the wording correction; this entry re-seals the page. No frozen value or artefact changed by this line.

- **Date:** 2026-12-03.
- **Owner:** the architecture seat that authored this page.
- **Action:** the router benchmark pre-registration is frozen before any router is built. Recorded
  here: the document digest, `contract_digest` and the artefact manifest above.
- **Position:** pre-build and pre-gate. No router code exists at the base commit and no arm has run.
- **Later actions on the programme record, each dated and each citing the document digest:** the
  probe-set manifest at the probe set's freeze; the base-model selection after the general-model
  probe; the stay-general, train or drop decision; the router's ablation state per surface.
- **Amendment, 2026-12-03 (latest, round 9):** two actions, both of this date. In the preceding v2
  round the validator-version artefact moved `v1` → `v2` and `contract_digest` moved `bac80209…` →
  `4c6d0730…`: the validator's behaviour — an empty `items` on a `text` group refused, the directive
  length counted in UTF-16 code units as the frozen grammar's `.` does, no line terminator spanned —
  had already changed in the rounds before that while the label still read `v1`, so `v2` re-seals
  the validator those checks describe and the accepted set and the sealed identity agree again;
  every router arm is *not yet ablated* again on every surface. This document-only change then
  re-sealed this amendment text and the Document digest (`9f8aab95…` → `4c05502b…` → the value
  sealed above); the four frozen artefacts and `contract_digest` are unchanged by it. Earlier
  rounds: the hardware class is a validity gate and `A_ds` reports the trigger rate and the
  fast-path share without being scored on the realized-gold rows; the baselines `A0`/`A1` are named
  apart from the Step 0 router arms `A2`/`A3`; before those, `realized` requires delivery; router
  latency is a reference line; the pack item cap is `max(12, A0_soft_count)`; byte-budget drops are
  recorded apart from false blocks; gold items are classified by one decision-stage precedence, by
  decision presence before any degrade code; a fast-path turn is classified before the routed
  classes; a validator refusal is a diagnostic and only an `A1`-delivered gold item absent from the
  final answer is a false block. Each of those rounds moved the document digest only; the v2 action
  above also moved `contract_digest`.
- **Amendment rule:** any later change to a frozen value or artefact is a new document digest with
  a stated reason, recorded as a new dated line in place of the amendment line above; the page is
  never edited in place without one. A changed artefact is also a new `contract_digest`, and the
  router is *not yet ablated* again on every surface.

## Invariants

1. The four artefact blocks are byte-stable: UTF-8, LF line ends, a final LF. Their SHA-256 values
   and `contract_digest` recompute from this page alone.
2. A change to the prompt skeleton, the schema template or the validator version moves
   `contract_digest`; every router arm's identity moves with it and the router is *not yet ablated*
   on every surface.
3. No frozen artefact carries a consumer identifier, a profile key, a consumer's layer-model noun or
   a fixed handle prefix.
4. No hard rule enters the envelope, and no route changes the hard part: `RoutedPack`'s hard part is
   byte-identical to `assemble_mind_frame`'s `M1`.
5. No threshold, latency figure or base-model name is inherited from either input.
6. `MemReal-Bench` is cited as a source nowhere on this page.
7. No arm runs before the gate's branch is recorded; an invalid run authorizes no reading.
8. Every router arm's `RouterIdentity` equals the pinned three fields plus `contract_digest`, read
   back on every call.

## Where it lives

- This page is the authoritative home of the frozen artefacts, the digests and every registered
  value: `.agents/specs/testing/router-benchmark-pre-registration.md`.
- The evaluation contract the probe set extends: `.agents/specs/testing/eval-contract.md`.
- The kernel's `contract_digest` computation and its equality test with the constant here are the
  envelope record's implementation (`2026-12-02-recall-envelope-short-id-validation.md`); until they
  land this page is the only home of the frozen bytes.
- Run outputs are process artefacts outside the tracked tree; the tracked evidence of a run is the
  dated action on the programme record and this page's digests.

## Change obligations

- A change to any frozen artefact, value or bound: a new document digest with a stated reason, a new
  dated line in the registration record, and a new `contract_digest` when an artefact moved.
- A Stage 1 freeze that adopts another tokeniser or other frame constants: amend the tokeniser and
  `max_input_tokens` rows if the tokeniser differs; the frame constants need no change here.
- The kernel's digest computation, when it lands: byte-identical artefacts and an equality test
  against `contract_digest`, in the same change as the artefacts' first code home.
- A released and licensed `MemReal-Bench`: a new registration, never an edit of this one.
- The spec index (`.agents/specs/README.md`): updated in the same change as this page.
