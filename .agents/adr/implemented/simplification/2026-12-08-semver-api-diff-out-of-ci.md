# ADR: The public API diff runs only at the release gate; CI checks the SemVer manifests statically

Status: implemented — CI spent minutes per published crate building rustdoc JSON for a verdict it could not act on, while the one point where an incompatible version becomes permanent already blocks on the same diff
Date: 2026-12-08

## Problem

`tooling/semver/check.mjs` carries two unrelated costs. Its static manifest rules read five manifests and finish in milliseconds. Its API diff runs `cargo semver-checks check-release` per crate the baseline tag published, and each run builds rustdoc JSON for the current tree and for the baseline tree — minutes per crate on a cold cache, measured at 8m03s to 12m45s for the three crates that baseline tag shipped, against a `rust` job of about thirty minutes.

Nothing on the CI path could act on that verdict. Off a release tag commit the diff is a warning by design, so a breaking change lands on `main` and ships with the release pull request's version bump. Worse, on a version line that has already moved past the baseline's minor position the verdict is empty by construction: a prerelease on the next minor line against the prior stable release tag classifies as a major change, so every lint is skipped and the run reports `0 checks: 0 pass, 260 skip` after paying for both builds. A future contributor reading `docs/semver.md` and the workflow would reasonably restore the step, because a compatibility check that runs everywhere looks like a safety net rather than a cost.

## Decision

CI runs `node tooling/semver/check.mjs --static`: the static manifest rules, and nothing else. The `rust` job no longer installs `cargo-semver-checks`. `--static` returns after `checkManifests`, so the step reads no Git history, spawns no cargo and cannot fail for a reason outside the tree under review.

The API diff runs in one place, `release.yml`'s `semver-gate`, with `--blocking`, on the merged release commit before `bind` creates the tag. That is the last point at which an incompatible version is still reversible, and it is where the diff's verdict has always had to be binding.

`--static` and `--blocking` are mutually exclusive and passing both is a usage error. `--blocking` exists to let the diff decide the exit status, and `--static` never runs it; accepting the pair would let a copy of the CI invocation reach the release workflow and silently drop the gate.

## Alternatives considered

- **Keep the diff in CI as it was.** Rejected: this is the state the decision replaces. Minutes of rustdoc builds per cold-cache run bought a warning, and on a minor-bump line no lint at all.
- **Keep the diff but skip it when the version already declares a major-level bump over the baseline.** Rejected: it removes the cost only on lines where the diff was already empty, and keeps the tool install and the full build on every patch-line branch, where the verdict is still a warning. The gate that must block is not CI.
- **Move the diff to its own parallel job and let it fail without blocking the merge.** Rejected: it leaves the runner minutes and the baseline builds in place and puts the same unread warning behind a slower job. Parallelism buys wall clock on a check whose result cannot change the merge.
- **Run the diff only on pull requests that touch a publishable crate's source or manifest.** Rejected: still non-blocking, still minutes on exactly the pull requests that matter — the release pull request — and it adds a path filter whose own correctness becomes a maintenance duty.
- **Delete the SemVer check from CI entirely.** Rejected: the static rules cost milliseconds and catch a manifest that cannot be published at all — a publishable crate left at `publish = false`, a packaged `path` dependency without `version`, the `test-scoring` probe in a published feature set, a workspace version that is not SemVer. Only the diff leaves.

## Consequences

- **A public API break on a patch line is caught later.** CI no longer warns about it; `semver-gate` refuses the release instead. The cost moves from a warning annotation during review to one release-pull-request iteration, and the registry is still never asked to accept an incompatible version.
- **The release gate keeps paying for the diff.** Its rustdoc builds are unchanged; they simply stop being repeated on every push and pull request.
- **CI stops failing on API-diff tool failures.** A non-zero, non-100 exit from `cargo semver-checks` used to fail the `rust` job even though the diff was non-blocking there. That red source is gone.
- **A cold-cache `rust` job loses its largest step.** The saving is bimodal: about ten seconds when the rustdoc artifacts are cached, eight to thirteen minutes when they are not, which was roughly one run in four.
- **The gate cannot be weakened by copying the CI command.** `--static --blocking` is refused rather than quietly skipping the diff in `semver-gate`.
- **Revisit when the diff becomes cheap or must block earlier.** A workspace that can build the diff in seconds, or a branch-protection rule that requires compatibility to be proven before a merge, would put it back on the CI path — and then the gate would no longer be the only place it runs.
