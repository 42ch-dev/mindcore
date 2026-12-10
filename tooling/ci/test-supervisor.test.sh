#!/usr/bin/env bash
# Deterministic fixture tests for tooling/ci/test-supervisor.sh.
# Every fixture is a throwaway process tree; the whole run takes seconds.
#
# Usage: bash tooling/ci/test-supervisor.test.sh
set -uo pipefail

HERE=$(cd "$(dirname "$0")" && pwd)
SUPERVISOR=$HERE/test-supervisor.sh
BASH_BIN=$(command -v bash)
TMP=$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/test-supervisor.XXXXXX")
FAILED=0
SENTINEL=''
PLATFORM=$(uname -s)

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
contains() { grep -qF -- "$2" "$1"; }
lacks() { ! grep -qF -- "$2" "$1"; }

cleanup() {
  local pid
  [ -n "$SENTINEL" ] && kill "$SENTINEL" 2>/dev/null
  for pid in "$TMP"/*/*.pid; do
    [ -f "$pid" ] && kill -KILL "$(cat "$pid")" 2>/dev/null
  done
  if [ "$FAILED" -eq 0 ]; then rm -rf "$TMP"; fi
}
# Keep the failed run's fixtures for the CI artifact; successful runs clean up.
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

# --- normal completion keeps the command's own exit status and streams it ----
run_sup "$TMP/ok" /bin/sh -c 'echo hello-stdout; echo hello-stderr >&2' >"$TMP/ok.console" 2>&1
check "success: exit status 0 preserved" test "$?" -eq 0
check "success: stdout reaches the console before the reader stops" contains "$TMP/ok.console" hello-stdout
check "success: stderr reaches the console before the reader stops" contains "$TMP/ok.console" hello-stderr
check "success: stdout and stderr retained in the log" bash -c 'grep -q hello-stdout "$1" && grep -q hello-stderr "$1"' _ "$TMP/ok/command.log"
check "success: no diagnostics artifact" test ! -e "$TMP/ok/diagnostics.txt"

run_sup "$TMP/fail" /bin/sh -c 'echo boom-console; exit 7' >"$TMP/fail.console" 2>&1
check "failure: exit status 7 preserved" test "$?" -eq 7
check "failure: last line still reaches the console" contains "$TMP/fail.console" boom-console
check "failure: no diagnostics artifact" test ! -e "$TMP/fail/diagnostics.txt"

# --- one masking boundary for console, log and diagnostics ------------------
mask_dir=$TMP/mask
mkdir -p "$mask_dir"
run_sup "$mask_dir" /bin/sh -c '
  echo "db https://ci-user:s3cr3t-url-pass@db.example.test/x?token=s3cr3t-url-token"
  echo "raw https://s3cr3t-bare-token@host.example.test/path"
  printf "%s\n" "{\"token\": \"s3cr3t-json-value\"}"
  printf "%s\n" "{\"password\": \"quoted secret phrase\"}"
  sq=$(printf "\047")
  printf "%s\n" "token=${sq}single secret phrase${sq}"
  printf "%s\n" "{\"password\": \"alpha \\\" bravo-charlie\"}"
  printf "token=${sq}delta \\\\${sq} \\145cho-foxtrot${sq}\n"
  echo "postgres://user:pa/ss@host/db"
  echo "https://token@part@host/path"
  printf "%s\n" "{\"password\": \"alpha <SECRET-ANGLE> omega\"}"
  printf "%s\n" "{\"token\": \"truncated-double-secret"
  printf "%s\n" "token=${sq}truncated-single-secret"
  echo "kept https://example.com/plain/path"
  echo "AWS_SECRET_ACCESS_KEY=aws-secret-value"
  echo "SECRET_KEY_BASE=secret-key-base-value"
  echo "DB_PASSWORD=db-password-value"
  echo "tokenizer_salt=not-a-secret-here"
  echo "Authorization: Bearer s3cr3t-bearer-value"
  echo "token=s3cr3t-token-value"
  echo "kept db.example.test"' >"$mask_dir/console" 2>&1
check "masking: console hides URL userinfo" lacks "$mask_dir/console" s3cr3t-url-pass
check "masking: console hides bearer tokens" lacks "$mask_dir/console" s3cr3t-bearer-value
check "masking: console hides labelled token values" lacks "$mask_dir/console" s3cr3t-token-value
check "masking: console hides a URL userinfo without a password" lacks "$mask_dir/console" s3cr3t-bare-token
check "masking: console hides a quoted JSON token value" lacks "$mask_dir/console" s3cr3t-json-value
check "masking: log hides the same secrets" bash -c '! grep -q s3cr3t "$1"' _ "$mask_dir/command.log"
check "masking: log keeps the quoted key and masks only its value" contains "$mask_dir/command.log" '"token": "<redacted>"'
check "masking: a double-quoted multiword value is masked whole" lacks "$mask_dir/console" 'quoted secret phrase'
check "masking: a single-quoted multiword value is masked whole" lacks "$mask_dir/console" 'single secret phrase'
check "masking: log holds no multiword residue" bash -c '! grep -q "quoted secret phrase" "$1" && ! grep -q "single secret phrase" "$1"' _ "$mask_dir/command.log"
check "masking: single-quoted value keeps its quotes around the mask" contains "$mask_dir/command.log" "token='<redacted>'"
check "masking: an escaped quote inside a double-quoted value stays masked" bash -c '! grep -q "bravo-charlie" "$1" && grep -q "<redacted>" "$1"' _ "$mask_dir/command.log"
check "masking: an escaped quote inside a single-quoted value stays masked" bash -c '! grep -q "echo-foxtrot" "$1" && grep -q "<redacted>" "$1"' _ "$mask_dir/command.log"
check "masking: console holds no escaped-quote residue" bash -c '! grep -q "bravo-charlie" "$1" && ! grep -q "echo-foxtrot" "$1"' _ "$mask_dir/console"
check "masking: a slash inside a URL password is masked" bash -c '! grep -q "pa/ss" "$1" && grep -q "postgres://<redacted>@host/db" "$1"' _ "$mask_dir/command.log"
check "masking: an extra @ inside URL userinfo is masked" bash -c '! grep -q "token@part" "$1" && grep -q "https://<redacted>@host/path" "$1"' _ "$mask_dir/command.log"
check "masking: a URL without userinfo keeps its path" contains "$mask_dir/command.log" 'https://example.com/plain/path'
check "masking: a quoted value with angle brackets is masked whole" bash -c '! grep -q "SECRET-ANGLE" "$1" && ! grep -q "omega" "$1"' _ "$mask_dir/command.log"
check "masking: an unterminated quoted value is masked through line end" bash -c '! grep -q "truncated-double-secret" "$1" && ! grep -q "truncated-single-secret" "$1"' _ "$mask_dir/command.log"
check "masking: console holds no userinfo or angle-bracket residue" bash -c '! grep -q "pa/ss" "$1" && ! grep -q "token@part" "$1" && ! grep -q "SECRET-ANGLE" "$1" && ! grep -q "omega" "$1"' _ "$mask_dir/console"
check "masking: prefixed credential labels are masked" bash -c '! grep -q "aws-secret-value" "$1" && ! grep -q "secret-key-base-value" "$1" && ! grep -q "db-password-value" "$1" && grep -q "AWS_SECRET_ACCESS_KEY=<redacted>" "$1"' _ "$mask_dir/command.log"
check "masking: console hides prefixed credential values" bash -c '! grep -q "aws-secret-value" "$1" && ! grep -q "secret-key-base-value" "$1" && ! grep -q "db-password-value" "$1"' _ "$mask_dir/console"
check "masking: a non-credential label keeps its value" contains "$mask_dir/command.log" 'tokenizer_salt=not-a-secret-here'
check "masking: log masks a bare-token URL userinfo" contains "$mask_dir/command.log" 'https://<redacted>@host.example.test/path'
check "masking: log keeps the redaction marker and the non-secret part" bash -c 'grep -q "<redacted>" "$1" && grep -q db.example.test "$1"' _ "$mask_dir/command.log"

COLUMNS=80 CI_TEST_TIMEOUT_SECONDS=1 CI_TEST_KILL_GRACE_SECONDS=1 \
  run_sup "$TMP/narrow" /bin/sh -c '
  echo "{\"token\": \"truncated-narrow-terminal-secret"
  sleep 300' >"$TMP/narrow.console" 2>&1
check "masking: narrow terminal produces a diagnostic artifact" test -s "$TMP/narrow/diagnostics.txt"
check "masking: narrow terminal process args cannot leak a truncated quote" \
  bash -c '! grep -q truncated-narrow-terminal-secret "$1" && ! grep -q truncated-narrow-terminal-secret "$2" && ! grep -q truncated-narrow-terminal-secret "$3"' \
  _ "$TMP/narrow.console" "$TMP/narrow/command.log" "$TMP/narrow/diagnostics.txt"

# --- the last line of a short command survives consecutive runs ------------
# The drain must end on the reader's own end-of-stream marker, never on a
# process-liveness probe, or a trailing line can be lost.
lastline_fail=0
run=0
while [ "$run" -lt 20 ]; do
  dir=$TMP/lastline-$run
  run_sup "$dir" /bin/sh -c "echo first; echo LAST-LINE-$run" >"$TMP/lastline-$run.console" 2>&1
  grep -qF -- "LAST-LINE-$run" "$dir/command.log" || lastline_fail=$(( lastline_fail + 1 ))
  grep -qF -- "LAST-LINE-$run" "$TMP/lastline-$run.console" || lastline_fail=$(( lastline_fail + 1 ))
  run=$(( run + 1 ))
done
check "drain: last line kept in log and console across 20 consecutive runs" test "$lastline_fail" -eq 0

# --- deadline: diagnostics, candidate tests, terminated tree ---------------
timeout_dir=$TMP/timeout
timeout_pid=$timeout_dir/fixture.pid
mkdir -p "$timeout_dir"
CI_TEST_TIMEOUT_SECONDS=2 CI_TEST_KILL_GRACE_SECONDS=1 \
  run_sup "$timeout_dir" /bin/sh -c "
    echo \$\$ > '$timeout_pid'
    echo '     Running tests/fake.rs (target/debug/deps/fake-abc)'
    echo 'test slow_case ... ok'
    echo 'test waiting_on_worker ... '
    echo '    Starting 1 test across 1 binary'
    echo '        PASS [   0.123s] fake::fast_case'
    echo 'tail-only-marker-4891'
    echo 'url https://ci-user:s3cr3t-diag-pass@db.example.test/x'
    echo 'raw https://s3cr3t-diag-bare@host.example.test/path'
    printf '%s\n' '{\"token\": \"s3cr3t-diag-json\"}'
    printf '%s\n' '{\"password\": \"quoted secret phrase\"}'
    printf '%s\n' '{\"password\": \"alpha \\\" bravo-charlie\"}'
    printf 'token=\047single secret phrase\047\n'
    printf 'token=\047octal-secret-value\047\n'
    echo "postgres://user:pa/ss@host/db"
    echo "https://token@part@host/path"
    echo "AWS_SECRET_ACCESS_KEY=aws-secret-value"
    echo "SECRET_KEY_BASE=secret-key-base-value"
    echo "DB_PASSWORD=db-password-value"
    echo "tokenizer_salt=not-a-secret-here"
    printf '%s\n' '{\"password\": \"alpha <SECRET-ANGLE> omega\"}'
    sleep 300 & wait" >"$TMP/timeout.console" 2>&1
check "timeout: exit status 124" test "$?" -eq 124
fixture=$(cat "$timeout_pid" 2>/dev/null)
check "timeout: fixture recorded its pid" test -n "$fixture"
check "timeout: fixture process tree terminated" bash -c '! ps -o pid= -p "$1" >/dev/null 2>&1' _ "${fixture:-0}"
check "timeout: diagnostics artifact retained" test -s "$timeout_dir/diagnostics.txt"
check "timeout: diagnostic names the deadline" contains "$timeout_dir/diagnostics.txt" 'deadline 2s reached'
check "timeout: process tree lists the hung child with its group" \
  bash -c 'grep -Eq "^ *$1 +[0-9]+ +$1 +" "$2"' _ "${fixture:-0}" "$timeout_dir/diagnostics.txt"
check "timeout: candidate section lists the libtest test and binary" \
  bash -c 'awk "/## candidate tests/{found=1} found" "$1" | grep -q "test waiting_on_worker" && awk "/## candidate tests/{found=1} found" "$1" | grep -q "Running tests/fake.rs"' _ "$timeout_dir/diagnostics.txt"
check "timeout: candidate section lists the nextest summary" \
  bash -c 'awk "/## candidate tests/{found=1} found" "$1" | grep -q "Starting 1 test across 1 binary"' _ "$timeout_dir/diagnostics.txt"
check "timeout: candidate section lists the nextest result line" \
  bash -c 'awk "/## candidate tests/{found=1} found" "$1" | grep -q "PASS \[   0.123s\] fake::fast_case"' _ "$timeout_dir/diagnostics.txt"
check "timeout: tail section holds the last output" \
  bash -c 'sed -n "/## last .* lines of/,/## candidate tests/p" "$1" | grep -q tail-only-marker-4891' _ "$timeout_dir/diagnostics.txt"
check "timeout: candidate section excludes the tail" \
  bash -c '! awk "/## candidate tests/{found=1} found" "$1" | grep -q tail-only-marker-4891' _ "$timeout_dir/diagnostics.txt"
check "timeout: diagnostics hide secrets too" lacks "$timeout_dir/diagnostics.txt" s3cr3t-diag-pass
check "timeout: diagnostics hide a bare-token URL userinfo" lacks "$timeout_dir/diagnostics.txt" s3cr3t-diag-bare
check "timeout: diagnostics hide a quoted JSON token value" lacks "$timeout_dir/diagnostics.txt" s3cr3t-diag-json
check "timeout: diagnostics hide a double-quoted multiword value" lacks "$timeout_dir/diagnostics.txt" 'quoted secret phrase'
check "timeout: diagnostics hide a single-quoted multiword value" lacks "$timeout_dir/diagnostics.txt" 'single secret phrase'
check "timeout: diagnostics hide an octal-quoted single-line value" lacks "$timeout_dir/diagnostics.txt" 'octal-secret-value'
check "timeout: diagnostics hide an escaped quote inside a quoted value" lacks "$timeout_dir/diagnostics.txt" bravo-charlie
check "timeout: diagnostics hide a slash inside a URL password" lacks "$timeout_dir/diagnostics.txt" 'pa/ss'
check "timeout: diagnostics hide an extra @ inside URL userinfo" lacks "$timeout_dir/diagnostics.txt" 'token@part'
check "timeout: diagnostics hide an angle-bracket quoted value" lacks "$timeout_dir/diagnostics.txt" SECRET-ANGLE
check "timeout: diagnostics hide prefixed credential values" bash -c '! grep -q "aws-secret-value" "$1" && ! grep -q "secret-key-base-value" "$1" && ! grep -q "db-password-value" "$1"' _ "$timeout_dir/diagnostics.txt"
check "timeout: diagnostics keep a non-credential label" contains "$timeout_dir/diagnostics.txt" 'tokenizer_salt=not-a-secret-here'
check "timeout: backtrace availability recorded" contains "$timeout_dir/diagnostics.txt" gdb
if [ "$PLATFORM" = Linux ]; then
  check "timeout: per-thread state read from /proc" \
    bash -c 'grep -Eq "^[0-9]+/[0-9]+ comm=.* state=[A-Z]" "$1"' _ "$timeout_dir/diagnostics.txt"
else
  check "timeout: missing /proc disclosed on this platform" contains "$timeout_dir/diagnostics.txt" '(no /proc on this platform)'
fi

# --- per-thread comm, wchan, syscall and stack from a fake proc tree --------
# A fixture proc tree keyed by the fixture's own pid: no privileged CI needed,
# and a thread whose stack file is absent must not break the timeout path.
proc_root=$TMP/proc
proc_dir=$TMP/threads
mkdir -p "$proc_root" "$proc_dir"
cat >"$proc_dir/fixture.sh" <<'FIX'
me=$$
mkdir -p "$CI_TEST_PROC_ROOT/$me/task/$me" "$CI_TEST_PROC_ROOT/$me/task/999999"
printf 'mindcore-worker\n' >"$CI_TEST_PROC_ROOT/$me/task/$me/comm"
printf '%s (fake) S 0 1 1 0 -1\n' "$me" >"$CI_TEST_PROC_ROOT/$me/task/$me/stat"
printf 'futex_wait_queue_me\n' >"$CI_TEST_PROC_ROOT/$me/task/$me/wchan"
printf 'mindcore-worker\0--token=full-proc-secret\0' >"$CI_TEST_PROC_ROOT/$me/cmdline"
printf '202 0x1 0x2 0x3 0x4 0x5 0x6\n' >"$CI_TEST_PROC_ROOT/$me/task/$me/syscall"
printf '[<0>] __schedule+0x2d/0x120\n[<0>] futex_wait+0x11/0x80\n' >"$CI_TEST_PROC_ROOT/$me/task/$me/stack"
printf 'denied-thread\n' >"$CI_TEST_PROC_ROOT/$me/task/999999/comm"
sleep 300
FIX
CI_TEST_PROC_ROOT=$proc_root CI_TEST_TIMEOUT_SECONDS=2 CI_TEST_KILL_GRACE_SECONDS=1 \
  run_sup "$proc_dir" /bin/sh "$proc_dir/fixture.sh" >"$TMP/threads.console" 2>&1
check "threads: exit status 124" test "$?" -eq 124
threads_diag=$proc_dir/diagnostics.txt
check "threads: thread comm captured" contains "$threads_diag" 'comm=mindcore-worker'
check "threads: thread state captured" contains "$threads_diag" 'state=S'
check "threads: thread wchan captured" contains "$threads_diag" 'wchan=futex_wait_queue_me'
check "threads: full proc cmdline retained and masked" bash -c 'grep -q "mindcore-worker --token=<redacted>" "$1" && ! grep -q full-proc-secret "$1" && ! grep -q "mindcore-worker--token" "$1"' _ "$threads_diag"
check "threads: thread syscall captured" contains "$threads_diag" 'syscall=202'
check "threads: thread kernel stack captured" contains "$threads_diag" '__schedule+0x2d'
check "threads: a denied stack is disclosed, not fatal" contains "$threads_diag" 'stack: unavailable'

# --- kernel log capture: hung-task and block-IO lines keep their tail -------
dmesg_dir=$TMP/dmesg
mkdir -p "$dmesg_dir/fakebin"
cat >"$dmesg_dir/fakebin/sudo" <<'STUB'
#!/bin/sh
echo '[Fri Dec 11 00:00:00 2026] nvme0n1: I/O 4321 QID 3 timeout, aborting'
echo '[Fri Dec 11 00:00:01 2026] INFO: task fake:42 blocked for more than 120 seconds.'
echo '[Fri Dec 11 00:00:02 2026] harmless boot line'
echo '[Fri Dec 11 00:00:03 2026] audit: type=1400: comm="sh" name="x" exe="/bin/sh" terminal="pts/0" res=success" PID=1 comm="sh" exe="/bin/sh" key=(null) AUDIT-2401'
printf '%s\n' 'audit: argv="/bin/sh -c \x22printf \\\x22{\\\x22token\\\x22: \\\x22audit-secret-value\\\x22}\\\x22"'
printf '%s\n' 'audit: argv="token=\x22first-secret-line\x0asecond-secret-line\x22"'
printf '%s\n' 'audit: argv="password=\x27third-secret-line\x0d-fourth-secret-line\x27"'
printf '%s\n' 'audit: argv="token=\x22fifth-secret-line\x0Afifth-secret-continuation\x22"'
printf '%s\n' 'audit: argv="password=\x27sixth-secret-line\x0D-sixth-secret-continuation\x27"'
STUB
chmod +x "$dmesg_dir/fakebin/sudo"
printf '#!/bin/sh\nexit 0\n' >"$dmesg_dir/fakebin/dmesg"
chmod +x "$dmesg_dir/fakebin/dmesg"
CI_TEST_TIMEOUT_SECONDS=2 CI_TEST_KILL_GRACE_SECONDS=1 PATH=$dmesg_dir/fakebin:$PATH \
  run_sup "$dmesg_dir" /bin/sh -c 'sleep 300' >"$TMP/dmesg.console" 2>&1
check "kernel log: exit status 124" test "$?" -eq 124
check "kernel log: hung-task line retained" contains "$dmesg_dir/diagnostics.txt" 'blocked for more than 120 seconds'
check "kernel log: block-IO line retained" contains "$dmesg_dir/diagnostics.txt" 'QID 3 timeout'
check "kernel log: the full tail is kept" contains "$dmesg_dir/diagnostics.txt" 'harmless boot line'
check "kernel log: C-escaped argv credentials are masked" lacks "$dmesg_dir/diagnostics.txt" 'audit-secret-value'
check "kernel log: escaped line breaks cannot split a credential" \
  bash -c '! grep -qE "first-secret-line|second-secret-line|third-secret-line|fourth-secret-line|fifth-secret-line|fifth-secret-continuation|sixth-secret-line|sixth-secret-continuation" "$1" && ! grep -qE "^(first|second|third|fourth|fifth|sixth)-secret" "$2"' _ "$dmesg_dir/diagnostics.txt" "$TMP/dmesg.console"

# --- a child that leaves the process group is still terminated --------------
# setsid(1) when the platform has it, else sh job control: either way the child
# is in its own process group and is reparented once its parent dies.
if command -v setsid >/dev/null 2>&1; then
  escaped_child='setsid sleep 300'
  escape_note='setsid'
else
  escaped_child='set -m; sleep 300'
  escape_note='sh job control (no setsid on this platform)'
fi
printf '     escaped child fixture uses: %s\n' "$escape_note"
escape_dir=$TMP/escape
escape_pid=$escape_dir/escape.pid
escape_fixture=$escape_dir/fixture.pid
mkdir -p "$escape_dir"
CI_TEST_TIMEOUT_SECONDS=2 CI_TEST_KILL_GRACE_SECONDS=1 \
  run_sup "$escape_dir" /bin/sh -c "
    $escaped_child &
    echo \$! > '$escape_pid'
    echo \$\$ > '$escape_fixture'
    sleep 300" >"$TMP/escape.console" 2>&1
check "escaped child: exit status 124" test "$?" -eq 124
escaped=$(cat "$escape_pid" 2>/dev/null)
escaper=$(cat "$escape_fixture" 2>/dev/null)
check "escaped child: escaped pid recorded" test -n "$escaped"
check "escaped child: group leader terminated" bash -c '! ps -o pid= -p "$1" >/dev/null 2>&1' _ "${escaper:-0}"
check "escaped child: out-of-group descendant terminated from the pid snapshot" \
  bash -c '! ps -o pid= -p "$1" >/dev/null 2>&1' _ "${escaped:-0}"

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

# --- backtraces prefer cargo/test pids over the first pids of the tree ------
gdb_dir=$TMP/gdb
mkdir -p "$gdb_dir/fakebin"
cat >"$gdb_dir/fakebin/gdb" <<'STUB'
#!/bin/sh
# Stand-in for gdb: records the pid it was asked to attach to and fails the way
# a denied ptrace attach does.
while [ $# -gt 0 ]; do
  if [ "$1" = "-p" ]; then
    shift
    echo "$1" >>"$GDB_LOG"
  fi
  shift
done
echo "ptrace: Operation not permitted" >&2
exit 1
STUB
chmod +x "$gdb_dir/fakebin/gdb"
GDB_LOG=$gdb_dir/attached
CI_TEST_TIMEOUT_SECONDS=2 CI_TEST_KILL_GRACE_SECONDS=1 GDB_LOG=$GDB_LOG PATH=$gdb_dir/fakebin:$PATH \
  run_sup "$gdb_dir" /bin/sh -c "
    i=0
    while [ \$i -lt 6 ]; do sleep 300 & i=\$((i+1)); done
    /bin/sh -c 'sleep 300; true' $gdb_dir/cargo-test-binary &
    echo \$! > '$gdb_dir/cargo.pid'
    sleep 300" >"$TMP/gdb.console" 2>&1
check "backtraces: exit status 124" test "$?" -eq 124
cargo_pid=$(cat "$gdb_dir/cargo.pid" 2>/dev/null)
check "backtraces: cargo/test pid beyond the first five pids is attached" \
  bash -c 'grep -qx "$1" "$2"' _ "${cargo_pid:-0}" "$GDB_LOG"
check "backtraces: attach failure recorded instead of a stack" contains "$gdb_dir/diagnostics.txt" 'attach failed'
check "backtraces: helper truncation disclosed" contains "$gdb_dir/diagnostics.txt" 'cargo/test pids take priority'

# --- every relevant pid gets a backtrace attempt, not just the first pids ---
seven_dir=$TMP/seven
mkdir -p "$seven_dir"
CI_TEST_TIMEOUT_SECONDS=2 CI_TEST_KILL_GRACE_SECONDS=1 GDB_LOG=$GDB_LOG PATH=$gdb_dir/fakebin:$PATH \
  run_sup "$seven_dir" /bin/sh -c "
    i=0
    while [ \$i -lt 7 ]; do
      /bin/sh -c 'sleep 300; true' $seven_dir/cargo-relevant-\$i &
      echo \$! >>'$seven_dir/relevant.pids'
      i=\$((i+1))
    done
    sleep 300" >"$TMP/seven.console" 2>&1
check "backtraces: seven-relevant fixture exits 124" test "$?" -eq 124
seven_missing=0
while read -r pid; do
  grep -qx "$pid" "$GDB_LOG" || seven_missing=$(( seven_missing + 1 ))
done <"$seven_dir/relevant.pids"
check "backtraces: all seven cargo/test pids were attempted" test "$seven_missing" -eq 0
check "backtraces: seven-relevant fixture recorded seven attempts" \
  test "$(wc -l <"$GDB_LOG")" -ge 7

# --- a missing diagnostic tool is visible, the timeout still fails ---------
# Restricted PATH with the utilities the supervisor needs and no debugger.
BIN=$TMP/bin
mkdir -p "$BIN"
for tool in sh date sleep tail head tee ps awk tr sort sed grep cat mkdir mktemp mkfifo rm wc perl; do
  # type -P bypasses the shell's preloaded builtins and yields the real file.
  tool_path=$(type -P "$tool") && ln -s "$tool_path" "$BIN/$tool"
done
nodbg_dir=$TMP/nodbg
mkdir -p "$nodbg_dir"
PATH=$BIN CI_TEST_TIMEOUT_SECONDS=2 CI_TEST_KILL_GRACE_SECONDS=1 CI_TEST_DIAGNOSTICS_DIR="$nodbg_dir" \
  "$BASH_BIN" "$SUPERVISOR" /bin/sh -c 'sleep 300' >/dev/null 2>&1
check "missing gdb: deadline still fails the run" test "$?" -eq 124
check "missing gdb: absence recorded in diagnostics" contains "$nodbg_dir/diagnostics.txt" 'not installed'

# --- a missing decoder is a loud preflight failure, never a silent gap -------
rm "$BIN/perl"
PATH=$BIN CI_TEST_DIAGNOSTICS_DIR="$nodbg_dir" "$BASH_BIN" "$SUPERVISOR" /bin/true >"$TMP/no-perl.console" 2>&1
check "missing perl: preflight exits 2" test "$?" -eq 2
check "missing perl: required dependency named" contains "$TMP/no-perl.console" 'ps, awk and perl are required'

# --- default artifact directory follows RUNNER_TEMP ------------------------
RUNNER_TEMP=$TMP/runner-temp run_sup '' /bin/sh -c 'echo default-dir' >/dev/null 2>&1
check "default directory: artifacts under \$RUNNER_TEMP" \
  test -f "$TMP/runner-temp/mindcore-test-diagnostics/command.log"

printf 'supervisor fixtures retained at %s\n' "$TMP"
printf '\n%s\n' "$([ "$FAILED" -eq 0 ] && echo 'all supervisor tests passed' || echo 'supervisor tests failed')"
exit "$FAILED"
