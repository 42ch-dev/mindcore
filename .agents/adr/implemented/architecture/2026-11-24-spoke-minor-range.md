# ADR: SPOKE crates declared at one minor line

Status: implemented — exact patch pins blocked downstream patch resolution, and a wider range would admit unreviewed breaking changes; the line is now one minor cohort range declared in `Cargo.toml` and resolved in `Cargo.lock`, moved with each cohort the served protocol requires
Date: 2026-11-24

## Problem

`spoke-schemas`, `spoke-operations` and `spoke-connect` were pinned with exact `=x.y.z` requirements. Under the pre-1.0 SemVer convention every spoke patch is potentially breaking for a resolver, but the exact pins went further: a downstream consumer that also depended on the spoke crates could never resolve a newer SPOKE patch against mindcore's exact patch pin, so every spoke patch — including fixes — forced a mindcore release just to move the pin. The pins made `Cargo.lock` redundant as the compatibility gate and turned a patch-level fix into a coordinated release of two repositories.

## Decision

The three spoke dependencies are declared at one minor line in the workspace `Cargo.toml`, never at an exact version: the current lower and next-minor upper bounds live in `Cargo.toml` and the resolved build pin in `Cargo.lock`. The line moved from the earlier cohort to the one required by `2026-11-25-create-default-grant-set.md`'s protocol entry point, and then to the cohort recorded in `2026-12-05-spoke-020-serving-cohort.md` (the present requirement is in `Cargo.toml`). `Cargo.lock` remains the build pin: it fixes the exact `x.y.z` version every checkout, CI run and publish verification builds against, and it moves only when someone deliberately updates it. The dependency-follow rule is unchanged: a spoke minor bump forces a mindcore minor bump; a spoke patch bump may ship as a mindcore patch.

## Alternatives considered

- **Keep the exact `=x.y.z` pin.** Rejected: it is the state this decision replaces. Downstream lockfiles cannot satisfy two different exact requirements on the same crate, so every spoke patch — however safe — was unresolvable until mindcore re-released with a matching pin.
- **Declare a wider range with no minor upper bound.** Rejected: a spoke jump to the next minor line is a minor bump and therefore breaking under the pre-1.0 convention; an open range would let `cargo update` pull it in without a mindcore minor bump and without review.
- **Vendored or `git` dependency on a spoke commit.** Rejected: crates.io refuses a publishable manifest whose dependency has no registry version, and a git edge ties releases to commits the registry cannot resolve.

## Consequences

- `cargo update -p spoke-schemas` can now move the lockfile to a new patch within the declared minor line without a Cargo.toml edit; that update is what ships as a mindcore patch. A new minor line still requires editing the requirement and is therefore always a mindcore minor.
- Because the manifest admits a range, the lockfile is the only record of which patch in the minor line a build used; `--locked` builds and the committed `Cargo.lock` carry the pinning duty the manifest gave up.
- Published crates resolve the range at install time: a consumer building `mindcore-sqlite` gets the newest patch of that minor line the registry offers, never below the range's lower bound — the cohort whose required `HistoryPort` methods and `SourceAnchor` members this cohort implements — and not necessarily the version CI tested, which is the accepted cost of letting patch fixes reach downstream without a mindcore release.
