# ADR: Mind Viewer consumes MindCore through the Native Shell module

Status: implemented — the application and production consumer prove the single-specifier boundary
Date: 2026-12-11

Related: `2026-12-08-mind-access-as-an-nshm.md`, `2026-12-08-base-runs-on-the-host-executor.md`, `2026-11-25-three-delivery-forms.md`, `2026-12-02-generic-core-and-consumer-boundary.md`, `2026-12-02-zero-mod-core-kernel-boundary.md`, `2026-12-02-host-profile-contract.md`, `2026-11-20-embedded-sqlite-storage.md`, `2026-11-21-principal-routing.md`, `2026-11-25-mind-is-one-memory-space.md`, `2026-11-25-one-surface-serves-many-minds.md`, `2026-11-27-machine-owned-knowledge-writes.md`, `2026-11-28-grants-list-admin-scope-and-cursor.md`, `2026-11-25-create-default-grant-set.md`, `2026-12-05-public-crate-release-boundary.md`
Amended-by: `2026-12-24-mind-viewer-agents-hub.md` (delegates harness discovery and execution to `agents-hub`), `2026-12-25-concurrent-sqlite-route-a-lite.md` (`mode: "auto"` with `shared_sqlite` support), `2026-12-27-mind-viewer-living-workbench.md` (evolves from import-and-read inspector into a living workbench)

## Problem

The Mind access surface needed a real TypeScript UI consumer. A headless fixture proved paging, refusal and handle independence, but not that a Native Shell application could complete a Mind through the delivered module. A viewer that opened SQLite or the journal directly, reimplemented admission, or requested ambient credentials would become a fourth divergent facade. A separate repository would also separate the application's toolchain and dependency pin from the workspace that owned them.

The first consumer must exercise the public surface without becoming its authority. Operations, cursor grammar, receipts and provenance keep their own contracts; the viewer is a driver and acceptance witness.

## Decision

Mind Viewer lives at `apps/mind-viewer` in this workspace. Its dependency direction is `mind-viewer -> mindcore (nshm) -> mindcore-runtime`. Its only MindCore import is the generated `mindcore` Native Shell specifier. It does not import runtime, SQLite, SPOKE, binding or SPI crates and links no second Mind native module.

The host owns the authority root and durable journal root. The nshm owns tenant, store and handle composition, including structured refusals. One physical authority database has one owning process; each open client or Mind handle has one fixed principal. A second principal requires a separately granted handle, never a caller switch. The application never opens the database itself or recreates a store the library refused.

The application uses generated Native Shell classes and types directly. There is no generic JSON-RPC request layer, string-routed operation dispatcher or parallel hand-written declaration. Refusals cross the boundary as named typed errors.

The delivered slice is local-first: create or choose a Mind, import local folder or ZIP material, inspect exclusions and Markdown, bind an explicit omp destination, run incremental production, and read memories, knowledge and cognition with evidence. The public module owns all Mind semantics. The application supplies host process and transport behavior without injecting a provider into the library.

One application-owned `folder-source` module provides the directory exception behind a selection-bound capability. It has no MindCore dependency. ZIP handling stays on the application's bounded TypeScript path. The import-boundary check enforces the one-specifier rule, and the independent consumer builds the application and module together.

## Alternatives considered

- **Separate repository.** Rejected because the module is unpublished and the workspace owns its pin, toolchain and CI. Monorepo isolation is weaker because a member can reach any crate by path; the import allowlist and consumer dependency check compensate. External-consumer proof remains separate.
- **Embed runtime or SQLite in the viewer.** Rejected because it bypasses the typed boundary, duplicates tenant/handle/grant composition and makes the UI responsible for store lifecycle and compatibility.
- **Use the sidecar daemon.** Rejected because a resident single-owner application would add a process, socket lifecycle and deployment unit without needing a peer. The daemon serves a different principal model.
- **Build a read-only inspector first.** Rejected because reads alone do not exercise idempotent writes, review or refusal-to-UI behavior. The product needs a complete local read/write journey.
- **Provider-first with local fallback.** Rejected because credentials, network timing and model variability would hide deterministic refusal behavior. The real omp host is used only with isolated synthetic evidence during development.
- **Place the viewer inside the nshm crate.** Rejected because application lifecycle, assets and packaging would enter the module's published surface and one registration entry would serve two lifecycles.

## Consequences

- The monorepo permits accidental direct crate imports; the executable boundary check and consumer dependency assertion are mandatory guards.
- The viewer can reveal missing module operations, but additions must satisfy the consumer-neutral core contract rather than become UI-specific verbs.
- Convenience wrappers must not rederive admission, defaults or retries. Structured refusals remain intact and no window cache replaces live authority.
- One owner per database is an application rule, not a cross-process lock. The viewer surfaces the store's refusal and offers no override.
- Module futures run on the Native Shell engine thread. Host reasoning uses the library's pulled step/answer continuation rather than a JavaScript callback crossing a worker thread.
- A newer or incompatible store schema produces a named refusal. The application never silently converts or recreates it.
- The first slice is single-window and local. Multwindow, mobile packaging and distribution require their own decision.
- The generated declaration remains the only typed source. UI work must wait for or deliberately extend that boundary.
- Dependency and toolchain values stay in machine manifests. This record carries no scalar version or release identity.
