#!/usr/bin/env bash
# Deterministic fixture tests for tooling/ci/test-supervisor.sh.
# Every fixture is a throwaway process tree; the whole run takes seconds.
#
# Usage: bash tooling/ci/test-supervisor.test.sh
set -uo pipefail

HERE=$(cd "$(dirname "$0")" && pwd)
SUPERVISOR=$HERE/test-supervisor.sh
BASH_BIN=$(command -v bash)
TMP=$(mktemp -d "${TMPDIR:-/tmp}/test-supervisor.XXXXXX")
FAILED=0
SENTINEL=''

ok() { printf 'ok   %s\n' "$*"; }
not_ok() {
  printf 'FAIL %s\n' "$*"
  FAILED=1
}
check() {
  local name=$1
  shift
  if "$@"; then ok "$name"; else not_ok "$name"; fi
}

cleanup() {
  local pid
  [ -n "$SENTINEL" ] && kill "$SENTINEL" 2>/dev/null
  for pid in "$TMP"/*/fixture.pid; do
    [ -f "$pid" ] && kill -KILL "$(cat "$pid")" 2>/dev/null
  done
  rm -rf "$TMP"
}
trap cleanup EXIT

# Run the supervisor for one fixture; $1 = diagnostics dir.
run_sup() {
  local dir=$1
  shift
  CI_TEST_DIAGNOSTICS_DIR="$dir" "$BASH_BIN" "$SUPERVISOR" "$@"
}

# Wait up to $2 seconds for a non-empty $1.
wait_for_file() {
  local i=0
  while [ "$i" -lt "$(( $2 * 10 ))" ]; do
    [ -s "$1" ] && return 0
    sleep 0.1
    i=$((i + 1))
  done
  return 1
}

alive() { [ -n "$(ps -o pid= -p "$1" 2>/dev/null)" ]; }

# --- normal completion keeps the command's own exit status -----------------
run_sup "$TMP/ok" /bin/sh -c 'echo hello-stdout; echo hello-stderr >&2' >/dev/null 2>&1
check "success: exit status 0 preserved" test "$?" -eq 0
check "success: stdout and stderr retained in the log" bash -c 'grep -q hello-stdout "$1" && grep -q hello-stderr "$1"' _ "$TMP/ok/command.log"
check "success: no diagnostics artifact" test ! -e "$TMP/ok/diagnostics.txt"

run_sup "$TMP/fail" /bin/sh -c 'exit 7' >/dev/null 2>&1
check "failure: exit status 7 preserved" test "$?" -eq 7

# --- deadline: diagnostics, candidate tests, terminated tree ---------------
timeout_dir=$TMP/timeout
timeout_pid=$timeout_dir/fixture.pid
mkdir -p "$timeout_dir"
CI_TEST_TIMEOUT_SECONDS=2 CI_TEST_KILL_GRACE_SECONDS=2 \
  run_sup "$timeout_dir" /bin/sh -c "
    echo \$\$ > '$timeout_pid'
    echo '     Running tests/fake.rs (target/debug/deps/fake-abc)'
    echo 'test slow_case ... ok'
    sleep 300" >"$TMP/timeout.out" 2>&1
check "timeout: exit status 124" test "$?" -eq 124
fixture=$(cat "$timeout_pid" 2>/dev/null)
check "timeout: fixture recorded its pid" test -n "$fixture"
check "timeout: fixture process tree terminated" bash -c '! ps -o pid= -p "$1" >/dev/null 2>&1' _ "${fixture:-0}"
check "timeout: diagnostics artifact retained" test -s "$timeout_dir/diagnostics.txt"
check "timeout: diagnostic names the deadline" grep -q 'deadline 2s reached' "$timeout_dir/diagnostics.txt"
check "timeout: process tree lists the hung child with its group" \
  bash -c 'grep -Eq "^ *$1 +[0-9]+ +$1 +" "$2"' _ "${fixture:-0}" "$timeout_dir/diagnostics.txt"
check "timeout: candidate tests extracted from libtest lines" \
  bash -c 'grep -q "test slow_case ... ok" "$1" && grep -q "Running tests/fake.rs" "$1"' _ "$timeout_dir/diagnostics.txt"
check "timeout: backtrace availability recorded" grep -q 'gdb' "$timeout_dir/diagnostics.txt"
check "timeout: command output retained in the log" grep -q 'test slow_case ... ok' "$timeout_dir/command.log"

# --- cancellation cleans up the tree, not the caller's processes -----------
cancel_dir=$TMP/cancel
cancel_pid=$cancel_dir/fixture.pid
mkdir -p "$cancel_dir"
sleep 60 &
SENTINEL=$!
CI_TEST_DIAGNOSTICS_DIR="$cancel_dir" "$BASH_BIN" "$SUPERVISOR" /bin/sh -c "
  echo \$\$ > '$cancel_pid'
  sleep 300" >/dev/null 2>&1 &
supervisor=$!
if wait_for_file "$cancel_pid" 5; then ok "cancellation: fixture started"; else not_ok "cancellation: fixture started"; fi
cancel_fixture=$(cat "$cancel_pid" 2>/dev/null)
kill -TERM "$supervisor" 2>/dev/null
wait "$supervisor" 2>/dev/null
check "cancellation: exit status 143" test "$?" -eq 143
check "cancellation: fixture terminated" bash -c '! ps -o pid= -p "$1" >/dev/null 2>&1' _ "${cancel_fixture:-0}"
check "cancellation: unrelated caller process untouched" alive "$SENTINEL"
kill "$SENTINEL" 2>/dev/null
SENTINEL=''

# --- a missing diagnostic tool is visible, the timeout still fails ---------
# Restricted PATH with the utilities the supervisor needs and no debugger.
BIN=$TMP/bin
mkdir -p "$BIN"
for tool in sh date sleep tail tee ps awk tr sort sed grep cat mkdir; do
  # type -P bypasses the shell's preloaded builtins and yields the real file.
  tool_path=$(type -P "$tool") && ln -s "$tool_path" "$BIN/$tool"
done
nodbg_dir=$TMP/nodbg
mkdir -p "$nodbg_dir"
PATH=$BIN CI_TEST_TIMEOUT_SECONDS=2 CI_TEST_KILL_GRACE_SECONDS=1 CI_TEST_DIAGNOSTICS_DIR="$nodbg_dir" \
  "$BASH_BIN" "$SUPERVISOR" /bin/sh -c 'sleep 300' >/dev/null 2>&1
check "missing gdb: deadline still fails the run" test "$?" -eq 124
check "missing gdb: absence recorded in diagnostics" grep -q 'not installed' "$nodbg_dir/diagnostics.txt"

# --- no environment-specific paths in the supervisor ----------------------
check "no hard-coded repository or user paths" bash -c '! grep -Eq "/(Users|home)/[^/]+" "$1"' _ "$SUPERVISOR"

printf '\n%s\n' "$([ "$FAILED" -eq 0 ] && echo 'all supervisor tests passed' || echo 'supervisor tests failed')"
exit "$FAILED"
