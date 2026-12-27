---
module: mindcore-nshm
date: 2026-11-27
last_updated: 2026-12-27
problem_type: architecture_pattern
category: architecture-patterns
severity: medium
applies_when:
  - A Rust Native Shell module exposes asynchronous methods to TypeScript through `mindcore-nshm`.
  - Generated TypeScript declarations describe values and refusals that cross the native boundary.
  - A caller turns native rejections into typed structured refusals.
tags:
  - nshm
  - typescript-declarations
  - error-handling
  - refusals
related_components:
  - mindcore-nshm
---

# A native module needs one failure channel and generated declarations

## Problem

Two things decide whether a TypeScript caller can use a Rust Native Shell module safely: how
refusals cross the boundary, and whether the `.d.ts` declarations describe the objects that actually
arrive.

## Pattern

1. **One failure channel.** `mindcore-nshm` returns `Result<T, JsError>` from exported async
   methods and encodes structured refusals (`code`, `message`, and optional `details`) in the
   error payload. Callers decode refusals through `MindcoreClient.parseRefusal`, so there is one
   rejection path and no parallel `{ ok, value }` envelope for callers to juggle.
2. **Generate declarations from Rust.** `crates/mindcore-nshm/nsh-api/types/mindcore.d.ts` is
   generated from the Rust `#[native_module("mindcore")]` exports and guarded by
   `crates/mindcore-nshm/tests/declarations.rs` plus `nsh compat check`. Do not hand-maintain a
   second `.d.ts` beside it, and never alias wire shapes to bare `object`.
3. **Factory-only handles.** `MindcoreClient.open` opens an owning client and `openMind` /
   `openMindAs` open independent `MindHandle` instances. Constructors stay private/unexposed so
   TypeScript cannot advertise an uninitialized handle.
4. **Feature-complete API recording.** When Cargo features gate exported items or behavior, record
   and check `nsh-api/` across all relevant features so no feature-gated export drifts silently.

## References

- `crates/mindcore-nshm/src/lib.rs`, `crates/mindcore-nshm/src/error.rs`
- `crates/mindcore-nshm/nsh-api/types/mindcore.d.ts`
- `crates/mindcore-nshm/tests/declarations.rs`
- `.agents/specs/architecture/native-shell-module.md`
