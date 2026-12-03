# ADR: Authorize shared Knowledge through the caller's Mind scope

Status: proposed — the contract is defined; served integration and release revalidation are implemented in M19 wp2. Release revalidation is optimistic (not atomic); a revocation after the release check but before delivery remains outside the bound.
Date: 2026-12-03

## Problem

A shared collection is not owned by a single Mind. Inferring a Mind from a collection or treating possession of a section handle as authorization would disclose content across scopes.

## Proposal

The host will require an explicit Mind scope and a live `knowledge_read` grant before discovery or a provider read. The admitted read set comprises the Mind's own collection and only shared collections explicitly available to that Mind under the caller's live authority. Each document and version is additionally subject to its disclosure rule. Shared entries remain in their original collection and keep collection-qualified identity. Hidden items answer like absent items. Every hydration rechecks the pinned version; a handle is not a capability. A missing scope has no default.

The host supplies the admission port; the provider remains trusted and does not make grant decisions. The served path must invoke this boundary and perform release-time revalidation in the frame's release transaction. The SPI boundary alone does not provide that transaction.

## Alternatives considered

- Infer the Mind from the shared collection: rejected because the same collection can be visible under different Mind scopes.
- Duplicate shared documents per Mind: rejected because it creates divergent authority and histories.
- Treat the handle as a grant: rejected because a handle can outlive access.

## Acceptance criteria

- A missing scope or a caller without `knowledge_read` reaches no read provider.
- Two Mind scopes see only their admitted subsets of the same shared collection.
- A revoked grant prevents release when revoked before the release check.
- Qualified versions hydrate only when currently visible, without revealing hidden existence.

## Risks

The port is only as strong as the host's live-grant and disclosure implementation. Production safety depends on the served integration and its release transaction, not on a provider accepting a scope string.
