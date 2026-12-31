# Decision Precedents

This directory stores incremental boundary rulings that refine `../principles.md`, `../goals.md`, or `../autonomy.md` for future choices.

## Filing rules

- **One ruling per file**: name each file `yyyy-mm-dd-<slug>.md` with a kebab-case slug describing the settled boundary.
- **Files are the registry**: do not add an index table or README listing of precedent files; readers discover active rulings directly from frontmatter (`status: active`, `principles`, and `subsystems`).
- **Required frontmatter**: `status` (`active | superseded | archived`), `principles` (non-empty `P#` list), `subsystems` (string list), `reconsider_trigger` (non-empty condition that reopens the ruling), `source_type` (`owner-decision | override | adr | pr-disagreement`), and optional `sync_commit` and `covered_paths`.
- **Immutable history**: do not edit away a settled precedent. When a ruling changes, mark the old file `status: superseded` (or `archived`) and add a new dated file for the replacement ruling.
- **Corpus boundary**: keep process-only notes, temporary plans, and local harness paths out of this directory. Cite durable repository docs, ADR/spec paths, or Owner decision identifiers instead.
