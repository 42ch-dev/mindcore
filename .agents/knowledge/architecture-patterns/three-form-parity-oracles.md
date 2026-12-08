---
module: cross-form-parity
date: 2026-12-07
problem_type: architecture_pattern
category: architecture-patterns
severity: high
applies_when:
  - One behavior is reachable through in-process, network and native-binding forms.
  - A fixture contains minted identities, destructive steps or form-specific setup.
  - Generated types are shared across languages or one package is types-only.
plan_id: m25-s10-scoped-parity
tags:
  - parity
  - oracle
  - fixtures
  - seeding
  - native-binding
  - generated-types
  - canonical-json
related_components:
  - mindcore-runtime
  - mindcore-binding
  - mindcore-spoke
  - bindings-node
---

# Three-form parity oracles

**Proposed.** `2026-12-08-mind-access-as-an-nshm.md` would replace the native-binding form with an nshm; the three forms stand until that record is implemented.

## Context

A parity suite can pass while comparing different states, checking only selected
fields, or letting each form construct its own fixture. Those gaps are invisible
when the forms share a wrapper or a fixture helper. A parity oracle is the complete
canonical answer or refusal produced by one form and used as the expected result
for every other form.

## Guidance

1. **Let one form own the complete oracle.** Generate the reference through the
   production path and compare every success value or refusal `code` and
   `details`. Local fixture expectations are additional checks, not the oracle.
2. **Seed every form through production construction.** A test-only entrypoint may
   expose the production seeder to another language, but it must preserve the real
   admission, activation, write and projection order. Direct SQL or host-language
   seeding creates a second state machine.
3. **Normalize only minted identities.** Substitute an exact allowlist of
   per-fixture strings such as commits, reflection record ids and grant snapshots.
   Never normalize by key shape or silently drop unmatched values; the negative
   comparison must reject an unknown identity.
4. **Isolate state per vector.** Start each vector from a fresh fixture, run its
   transitive prerequisites first, and apply its prelude once before the forms.
   Destructive vectors need an independent fixture per form when each form must
   perform the fresh mutation.
5. **Check refusals before projection.** Assert the raw native envelope has
   `ok: false` and no `value` member. A JavaScript wrapper that drops the member
   cannot prove the producer omitted it.
6. **Separate type evidence from runtime evidence.** A types-only generated package
   can prove TypeScript mutual assignability. Runtime decode/re-encode belongs to
   the generated Rust types and committed wire vectors; do not invent a second
   runtime parser to make the evidence look symmetric.
7. **Prove setting-sensitive behavior on equivalent state.** When two settings are
   expected to produce the same bytes, seed the same reflection-bearing state and
   compare canonical answers. Prove each setting is active on that same pool rather
   than inferring activity from equal output.
8. **Keep fails-first controls.** Mutate the oracle, remove a required prelude, or
   attach a forbidden refusal member and require the relevant check to fail. A green
   suite without a negative control does not show that its comparator is load-bearing.

## Why This Matters

Partial expectations miss fields that later drift. Independent seeders can produce
different grant snapshots, revisions or activation order while both forms still
answer successfully. Broad normalization hides the divergence it is meant to
absorb. A complete oracle, production seeding and exact identity substitution make
cross-form disagreement observable without claiming that the forms share code.

## When to Apply

- Adding a native binding or network form for an existing in-process API.
- Building replay, refusal or frame fixtures that cross a language boundary.
- Comparing generated types or wire vectors across SDKs.
- Reviewing a parity harness whose forms prepare their own data.

## Examples

### Before

```text
seed_with_host_sql();
const answer = await binding.call(request);
assert.equal(answer.entry_id, expectedId);
assert.equal(answer.sections.length, 2);
normalize_by_key_shape(answer);
```

### After

```text
const fixture = rustProductionSeeder.openFreshRoot();
const reference = rustHarness.canonicalAnswer(fixture, vector);
const answer = await binding.call(fixture.request(vector));
assertReferenceAnswer(reference, answer, exactIdentityMap(fixture));
assertRawRefusalHasNoValue(answer);
```
