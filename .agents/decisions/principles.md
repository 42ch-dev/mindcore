---
kind: "principles"
sync_commit: "6208d6618bc3ec52b30c9d3611409e27730d68c0"
covered_paths:
  - "CONCEPTS.md"
  - "docs/semver.md"
  - "docs/storage-compatibility.md"
---

# Decision Principles

Priority-ordered tie-breakers for MindCore. When two valid options conflict, the lower-numbered principle wins unless an active precedent under `precedents/` refines the boundary.

## P1 — ACL-First & Live Admission

- **Scope**: Every read, write, recall, workflow step, CLI/MCP call, and viewer query across tenants, Minds, spaces, and subjects.
- **Tradeoff order**: Live authorization and tenant/Mind isolation outrank convenience, caching, latency, and autonomous throughput.
- **Counter-example**: Reusing a cached verifier result across Minds or skipping a live grant, subject-fence, or space-freeze check during batch settlement.

## P2 — Single Write Boundary & Honest Receipts

- **Scope**: All durable state mutations, promotion actions, citations, and idempotent workflow commits.
- **Tradeoff order**: Verified single-boundary integrity (`WriteLint`, typed provenance, CAS citation revalidation, idempotent keys) and honest failure receipts outrank silent retries or optimistic success.
- **Counter-example**: Bypassing `WriteLint` or CAS checks for faster settlement, or reporting `OUTCOME_UNCERTAIN` as a committed success.

## P3 — Read Purity & Deterministic Frame Assembly

- **Scope**: `recall`, `recall_context`, `search`, `assemble_mind_frame`, and `cognition_read` paths.
- **Tradeoff order**: Zero side effects, zero LLM calls, and deterministic snapshot-bound outputs outrank opportunistic enrichment or lazy repair on read.
- **Counter-example**: Mutating promotion state, triggering background embedding writes, or invoking a `Reasoner` inside `recall` or `assemble_mind_frame`.

## P4 — Consumer-Neutral Zero-Mod Core & Zero-Network Default Crates

- **Scope**: Core library crates (`Cargo.toml`) and default feature sets across MindCore.
- **Tradeoff order**: Domain neutrality (injecting preferences via `DomainLens`, modular prompt layers, or host policy) and zero HTTP/TLS/network dependencies in default core crates outrank baked-in vertical defaults or embedded provider clients.
- **Counter-example**: Adding an HTTP or TLS client dependency to a core crate or hardcoding a single product's memory taxonomy into core settlement logic.

## P5 — Capability-Graded Autonomy with Explicit Escape Hatches

- **Scope**: Memory intake, promotion, and workflow settlement when an external `Reasoner` is installed versus absent.
- **Tradeoff order**: Safe in-scope autonomy with explicit `escalate` and opt-in `HumanReviewPolicy` escape hatches outranks both blind auto-promotion and unnecessary manual holding queues; scope isolation always outranks autonomy.
- **Counter-example**: Auto-escalating a record across visibility scopes (`promote_record`), dropping novel facts without `escalate`, or defaulting to blocking review when a bounded `Reasoner` policy applies.

## P6 — Append-Only Storage & Machine-Owned Compatibility

- **Scope**: SQLite schemas, migrations, public API/wire compatibility, and version/feature documentation.
- **Tradeoff order**: Append-only SQLite migrations and machine-manifest authority (`Cargo.toml`, `Cargo.lock`, `.github/workflows/ci.yml`, `docs/semver.md`, `docs/storage-compatibility.md`) outrank destructive in-place schema edits or duplicated prose pins.
- **Counter-example**: Editing an existing migration in place or copying scalar dependency, toolchain, or release versions into tracked Markdown instead of citing the owning manifest.
