---
name: design-system
description: "Use before editing Mind Viewer UI styles, tokens, layout components, or DESIGN.md: read apps/mind-viewer/DESIGN.md tokens, single-light-theme contract, geometry, and surface patterns. Read-only; no Morning Star CLI required."
sync_commit: "2164d4048655f75fe377fc916c329443eb9a9a29"
kind: "design-system"
covered_paths:
  - "apps/mind-viewer/DESIGN.md"
source_refs: []
---

# design-system

Read-only guidance for Mind Viewer UI style, token, and layout changes. No Morning Star CLI, store, or plugin is required.

## 1. Authority

- `apps/mind-viewer/DESIGN.md` YAML frontmatter is the single source of truth for `colors`, `typography`, `spacing`, `rounded`, `components`, `geometry`, `surfacePatterns`, and `designSystem`.
- Parse the frontmatter before changing styles, dimensions, or surface composition; keep the prose below it aligned with the frontmatter contract.

## 2. Single-light-theme contract

- Mind Viewer has strictly one light theme. Do not create `apps/mind-viewer/DESIGN.dark.md` or add a dark variant.
- Do not introduce red, amber, blue, teal, purple, or pink palette drift. Conflicts, validation errors, and revocations stay neutral paper and ink.
- Reserve green for the six approved primary actions, active/focus rings, judgment and hard-constraint edges, and accent tags. Never carry state by color alone, and preserve AA contrast (`>= 4.5:1` for text).

## 3. Native Shell token reuse

- Reuse `tokens`, `focusRing`, `hoverWash`, and `headingStyle` from `apps/mind-viewer/src/ui/Window.tsx` rather than duplicating literal hex or font-stack values.
- Keep secondary and workbench actions always visible (no hover-only controls), keyboard-reachable with the two-layer focus ring, and free of raw IDs, scores, receipts, or error codes on the reading path.

## 4. Tier 1 enforcement note

- `designSystem.consumerRoots` covers `src/ui`.
- `primitiveGlobs` and `designSystem.fixture` are intentionally omitted because Native Shell TSX uses inline numeric style objects and upstream `design-md` fixture sync currently lacks a slot for `rounded.lg`.

## 5. Verification pointers (maintainers)

These checks are optional maintainer gates and are not required to read this skill:

- `mstar-harness lint apps/mind-viewer --type design-md`
- `bun tooling/ci/viewer-imports.mjs apps/mind-viewer`
