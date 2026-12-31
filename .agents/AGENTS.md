# AGENTS.md — .agents/ (harness layer)

- Path symbols. The values below are the **bootstrap default** layout — the paths
  this scaffold creates when the repository declares nothing; a `.mstarc` declaration
  overrides them (resolve the live values with `mstar harness paths`):
  {HARNESS_DIR} = .mstar/; {PLAN_DIR} = .mstar/plans/; {SDD_DIR} = .mstar/sdd/<plan-id>/;
  {ITERATION_DIR} = .mstar/iterations/; {KNOWLEDGE_DIR} = .agents/knowledge/;
  {SPECS_DIR} = .agents/specs/; {ADR_DIR} = .agents/adr/; {DECISIONS_DIR} = .agents/decisions/;
  {WORKFLOW_DIR} = .mstar/workflows/;
  {NOTES_DIR} = .mstar/notes/ (SSOT: skills/mstar-conventions; .mstarc declares the layout).
- Process vs results: process artifacts (plans/, iterations/, sdd/, status.json, workflows/,
  notes/) stay under {HARNESS_DIR} and are gitignored; results (this file, {KNOWLEDGE_DIR},
  {SPECS_DIR}, {ADR_DIR}, {DECISIONS_DIR}) are tracked and shared across clones.
- Project-local skills: `.agents/skills/` holds four regular-directory skills committed with the
  repository — `project-decision`, `design-system`, `corpus-discovery`, and `mindcore` (zero
  plugin skills).
- Decision OS & Design System governance:
  - `mstar-harness lint --type decisions`, `mstar-harness lint --type repo-skills`, and
    `mstar-harness lint apps/mind-viewer --type design-md` are enforced in the `corpus` lane of
    `.github/workflows/ci.yml`, which owns the pinned CLI version.
  - Self-regulating maintenance workflow: `mstar-harness audit health`,
    `mstar-harness audit drift --include-decisions`, and
    `mstar-harness audit decision-eval init|lint|score`.
  - `apps/mind-viewer/DESIGN.md` keeps a single light theme (no `DESIGN.dark.md`), and
    `.agents/skills/project-decision/SKILL.md` is a fixed zero-CLI static router.
- Done: only @project-manager may set Done; implementers set InReview.
- Upstream changes are the owner's decision: when a task requires modifying or improving an
  upstream project or dependency, state the reason and a concrete proposal, then defer to the
  owner. Never change upstream code, or narrow/alter a contract to avoid such a change, without
  explicit owner approval.
- User docs are bilingual: `README.md` (English) and `README.zh-CN.md` (Chinese) mirror each
  other, links and badges included, and change in the same commit. The Chinese README is the only
  translated user entry; `docs/`, specs, ADR and knowledge files stay English.
- `docs/` follows Diátaxis (tutorial / how-to / reference / explanation) and links to
  `{SPECS_DIR}` instead of restating it. `docs/assets/architecture.svg` is generated from
  `docs/assets/architecture.archify.json`: run Archify `finalize` to an untracked
  `docs/assets/architecture.html`, then export the light/dark SVG from the viewer. Only the source
  JSON and the SVG are tracked. The remaining tracked files under `docs/assets/` are the README
  visual assets `hero-{en,zh}-{light,dark}.svg` and `mind-concept.png`; no other asset belongs
  there.
- The root `llms.txt` is the machine-readable navigation index for AI agents and links to the
  Diátaxis `docs/` pages, the specs/ADRs and `CONTRIBUTING.md`; it is not a second authority for
  facts those documents own.
- Documentation-only CI admits exact paths: `README*.md` and `llms.txt` at the root, Markdown
  under `docs/` or `.agents/`, `LICENSE`, the reviewed `docs/assets/` visual assets listed above,
  `docs/assets/architecture.archify.json`, and `docs/assets/architecture.svg`, plus `.gitkeep`
  under `docs/` or `.agents/`. Any other path, including other files under `docs/assets/`, keeps
  the change non-documentation; the allowlist lives in `tooling/ci/docs-only.mjs` and the
  workflow fallbacks.
- Version authority: machine configuration is the only source of dependency, host, toolchain
  and release versions — `Cargo.toml`, `Cargo.lock`, workflow/toolchain files and release tags.
  README, `docs/`, specs, ADR, knowledge and decisions MUST NOT copy scalar version pins,
  version-derived counts, copied membership lists or version-pinned source line numbers. Name the
  symbol or behavior and link the owning machine file. Historical release identity belongs to the
  repository's tags/releases, not a restated number. The `corpus` lane in
  `.github/workflows/ci.yml` runs `mstar-harness lint` for `specs`, `adr`, `decisions`,
  `repo-skills` and `design-md`; upstream `mstar lint` also provides markdown version-pin checks
  (`lint.markdown.version-pin`), and where markdown lint is not wired into CI, authors and
  reviewers enforce it manually so no documentation comparison check becomes a second authority.
- Do not restate `CONTRIBUTING.md` or `CHANGELOG.md` in either README; link to them.
- SemVer & storage-compatibility policy → `docs/semver.md` (machine-checked by
  `tooling/semver/check.mjs` in CI).
- Releases are cut only by dispatching `.github/workflows/new-release.yml`
  (`workflow_dispatch`). Never create a release branch, release pull request, tag or GitHub Release
  by hand.
- crates.io and release tags are the released-version authority; the workspace version is
  preparation state, not a stable release. Agent-prepared releases stop at a prerelease; stable
  releases stay owner-manual through the same dispatch.
