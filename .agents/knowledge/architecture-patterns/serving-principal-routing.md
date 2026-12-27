---
module: mindcore-runtime
date: 2026-11-21
last_updated: 2026-12-27
problem_type: architecture_pattern
category: architecture-patterns
severity: medium
plan_id: principal-routing
applies_when:
  - One served surface must serve more than one admitted Mind
  - A workflow reads or writes data scoped to the requested Mind rather than global configuration
  - A test must prove that a call did not touch another Mind's collection
tags:
  - serving
  - routing
  - multi-mind
  - isolation
  - testing
---

# Route served calls by persisted Mind registry, never by wire collection

## Problem

Binding a single collection at surface assembly time forces one surface per tenant or Mind. The
tempting alternative, accepting a raw collection name from the wire, lets a caller select another
Mind's destination.

## Solution

Persist the route in the `minds` registry table and resolve it inside the admission boundary:

- The request names the Mind id (`space_id` on memory and workflow calls, `scope_id` on knowledge
  `Scope`), never a collection.
- `admitted_mind` (`crates/mindcore-runtime/src/spoke/workflows.rs`) checks the caller's live
  grants, the space row, and the `minds` registry row, returning one target-free `NOT_AUTHORIZED`
  when absent or unadmitted.
- `RoutedKnowledgeStore::admit` and `MemoryWorkflowBinding` resolve the Mind's registered
  collection on the transaction that serves the request; a route never substitutes for a live grant.
- `MindcoreServe` (`crates/mindcore-runtime/src/serving.rs`) composes the knowledge, history, and
  adoption faces over this shared admission path; a peer can never supply a collection or bypass
  grant re-derivation.

## What did not work: proving a read never happened

Asserting "neither invocation reads the other collection" without a statement probe is not
observable. Assert observable effect instead: snapshot the non-target collection's entry count,
cognition-row count, carrier revision, and `updated_at` before and after the call to prove zero
cross-collection write, disclosure, or revision bump.

## Consequences

- A Mind's collection binding is written once at creation; changing it requires a new Mind.
- Refusals stay target-free so a caller cannot probe whether another Mind exists.

## References

- `.agents/specs/architecture/serving-principal-routing.md`
- `.agents/specs/architecture/serving-seam.md`
- `crates/mindcore-runtime/src/spoke/workflows.rs`
- `crates/mindcore-runtime/src/serving.rs`
