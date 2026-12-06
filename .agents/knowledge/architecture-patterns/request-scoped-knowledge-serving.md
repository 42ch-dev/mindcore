---
module: knowledge-serving
date: 2026-12-06
problem_type: architecture_pattern
category: architecture-patterns
severity: high
applies_when:
  - A serve path prepares transient document catalogs or issues handles.
  - One session multiplexes knowledge invokes or reverse traffic.
  - Wire conformance is proved with signed payloads or generated DTOs.
plan_id: m25-s10-standard-cohort
tags:
  - request-scoped
  - catalogs
  - compact-handles
  - session-gate
  - spoke
  - hydration
  - wire-conformance
related_components:
  - mindcore-runtime
  - mindcore-spoke
  - mindcore-daemon
---

# Request-scoped knowledge serving

## Context

A standard view/hydration path combines three lifetimes: a request-scoped prepared
catalog, long-lived compact issuance records, and a session that may carry
overlapping invokes. Treating them as one cache, or proving ordering only at the
transport read, hides bugs that cross requests or strand a session. The domain
terms are defined in `CONCEPTS.md`.

## Guidance

Keep preparation, issuance and invoke serialization separate.

1. **Prepare before publishing.** Build and project the complete answer before
   inserting compact handles. A failed projection or budget check publishes
   nothing. Consume the triggering catalog after projection; keep deferred
   documents active until their turn. Model the catalog as
   `Deferred -> Ready -> Consumed` rather than clearing the whole map on every
   response.
2. **Retain compact records only.** Long-lived state keeps identity, revision,
   issuing scope and exact coordinates. It does not keep section text. Request
   completion clears transient catalogs, not previously issued pins.
3. **Serialize the whole invoke, not the store call.** Acquire the session permit
   before dispatch and hold it through admission, projection and the signed
   response/refusal. Finish request state before releasing the permit. Mark the
   gate terminal before closing on an unanswerable frame or failed response, and
   refuse any already-read request parked behind it.
4. **Prove overlap at the provider boundary.** Hold the first provider call,
   submit the second request, consume distinct numbered transport reads, and
   assert the second cannot enter the provider until the first is released. A
   gate-bypass control must use the same test body and synchronization; adding a
   probe-only wait proves nothing about the committed test.
5. **Prove wire bytes directly.** Capture the signed answer payload as raw bytes
   and compare committed fixtures. Decode and re-encode those bytes with the
   generated types. A typed-value serde round trip does not establish wire
   compatibility.

## Why This Matters

Catalog lifetime and permit ordering are correctness boundaries. A premature clear
drops or leaks request state; a missing terminal state dispatches work after close;
a transport-read signal does not prove provider ordering. Raw-byte and
generated-type evidence catches schema drift that typed assertions miss.

## When to Apply

- Adding request-scoped preparation or handle issuance to a serve path.
- Multiplexing invokes, reverse calls or events on one session.
- Adding standard wire vectors or generated DTO round trips.
- Reviewing a concurrency regression that coordinates only at `recv`/`send`.

## Examples

### Before

```text
catalogs.clear();
let second = transport.recv().await?; // assumed to mean "dispatched"
let value = serde_json::from_value(serde_json::to_value(&typed)?)?;
```

### After

```text
let permit = session_gate.acquire().await?;      // before dispatch, preparation and projection
let answer = project_and_sign(request).await?;    // the signed answer or refusal
catalogs.take_ready().consume_after_projection(); // consumed only after the projection
pins.publish_only_after_success();                // handles published only after success
transport.send(&answer).await?;                   // the wire send, not implied by the projection
session.finish_request();                         // request state finished before release
drop(permit);                                     // last: the answer is already on the wire
```
