#!/usr/bin/env bash
# Trusted pure-documentation gate for a pull request.
#
#   tooling/ci/docs-only-gate.sh BASE_SHA HEAD_SHA
#
# Runs the classifier that BASE_SHA carries, never the one at HEAD: a pull
# request can edit tooling/ci/docs-only.mjs, so judging it with its own copy
# would let the judged change judge itself. The head commit is only input data
# to the classifier's `git merge-base`/`git diff`.
#
# Prints `true` or `false` on stdout after a successful classification. Every
# failure — missing commit, missing or failing base classifier, unexpected
# output — exits nonzero and prints nothing on stdout.
set -uo pipefail

die() {
  printf 'docs-only-gate: %s\n' "$*" >&2
  exit 1
}

[ "$#" -eq 2 ] || die "usage: $0 BASE_SHA HEAD_SHA"
base=$1
head=$2

git cat-file -e "${base}^{commit}" 2>/dev/null ||
  die "base commit $base is not in this clone (checkout the base with fetch-depth: 0)"
# With fetch-depth: 0 the clone also has every branch of the base repository, so
# a same-repository head is already present. A fork's head is not: fetch that
# commit if the remote serves it, and fail closed rather than guess.
if ! git cat-file -e "${head}^{commit}" 2>/dev/null; then
  git fetch --quiet --no-tags origin "$head" >/dev/null 2>&1 || true
  git cat-file -e "${head}^{commit}" 2>/dev/null ||
    die "head commit $head is not in this clone and could not be fetched"
fi

# A directory, not a bare temp file: the classifier is an ES module, and only a
# `.mjs` path (or a package type) makes node parse it as one.
work=$(mktemp -d) || die "cannot create a temporary directory"
trap 'rm -rf "$work"' EXIT
classifier=$work/docs-only.mjs
git show "${base}:tooling/ci/docs-only.mjs" >"$classifier" 2>/dev/null ||
  die "base commit $base has no tooling/ci/docs-only.mjs"

verdict=$(node "$classifier" "$base" "$head")
status=$?
[ "$status" -eq 0 ] || die "the base classifier exited $status"

case "$verdict" in
  true | false) printf '%s\n' "$verdict" ;;
  *) die "the base classifier printed an unexpected result: $verdict" ;;
esac
