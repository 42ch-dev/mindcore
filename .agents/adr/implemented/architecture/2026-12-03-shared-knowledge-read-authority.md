# ADR: Authorize shared Knowledge through the caller's Mind scope

Status: implemented — served reads and frame release enforce explicit Mind scope, live grants and disclosure; release revalidation is optimistic rather than atomic with delivery
Date: 2026-12-03

## Problem

A shared collection is not owned by a single Mind. Inferring a Mind from a collection or treating possession of a section handle as authorization would disclose content across scopes.

## Decision

The host requires an explicit Mind scope and a live `knowledge_read` grant before discovery or a provider read. The admitted read set comprises the Mind's own collection and only shared collections explicitly available to that Mind under the caller's live authority. Each document and version is additionally subject to its disclosure rule. Shared entries remain in their original collection and keep collection-qualified identity. Hidden items answer like absent items. Every hydration rechecks the pinned version; a handle is not a capability. A missing scope has no default.

The host supplies the admission port; the provider remains trusted and does not make grant decisions. The served path invokes this boundary and revalidates live authorization at frame release. The SPI boundary alone does not provide that transaction. Release revalidation and admitted-read-set recomputation are separate reads: a revocation committed after the release check but before delivery remains outside this guarantee.

## Alternatives considered

- Infer the Mind from the shared collection: rejected because the same collection can be visible under different Mind scopes.
- Duplicate shared documents per Mind: rejected because it creates divergent authority and histories.
- Treat the handle as a grant: rejected because a handle can outlive access.

## Consequences

- The port is only as strong as the host's live-grant and disclosure implementation. Production safety depends on the served integration and its release check, not on a provider accepting a scope string.
- Release checking is optimistic, not an atomic compare-and-deliver operation. A caller that needs protection against revocation after the check must hold an additional host-owned synchronization contract.
