#!/usr/bin/env bash
# Bounded supervisor for one long test command (the rust job's workspace test).
#
# - Runs the command in its own process group, streams its output to the
#   console and keeps a copy in CI_TEST_DIAGNOSTICS_DIR/command.log.
# - On the deadline: captures the process tree, per-thread wait state,
#   /proc/locks, bounded gdb backtraces and the last output plus candidate
#   test lines, then TERMs the verified group, waits a grace period, KILLs
#   what remains and exits 124.
# - On normal completion it exits with the command's own status; on a
#   cancellation signal it terminates the same group and exits 128+signal.
#
# Usage: tooling/ci/test-supervisor.sh cargo test --locked --workspace
#
# Environment:
#   CI_TEST_TIMEOUT_SECONDS     hard deadline, default 600 (below the job timeout)
#   CI_TEST_KILL_GRACE_SECONDS  TERM -> KILL grace period, default 10
#   CI_TEST_GDB_TIMEOUT_SECONDS per-process backtrace bound, default 20
#   CI_TEST_DIAGNOSTICS_DIR     artifact directory, default ${RUNNER_TEMP:-/tmp}/mindcore-test-diagnostics
#
# Limitation: a descendant that leaves the process group with setsid() and is
# reparented before the deadline escapes both the group signal and the
# ppid-based enumeration; no enclosing cgroup is available here to close it.
set -uo pipefail

if [ $# -eq 0 ]; then
  echo "usage: $0 <command> [args...]" >&2
  exit 2
fi

DEADLINE=${CI_TEST_TIMEOUT_SECONDS:-600}
GRACE=${CI_TEST_KILL_GRACE_SECONDS:-10}
GDB_BOUND=${CI_TEST_GDB_TIMEOUT_SECONDS:-20}
DIAG_DIR=${CI_TEST_DIAGNOSTICS_DIR:-${RUNNER_TEMP:-/tmp}/mindcore-test-diagnostics}
LOG=$DIAG_DIR/command.log
DIAG=$DIAG_DIR/diagnostics.txt
TAIL_LINES=40
GDB_CAP=5

mkdir -p "$DIAG_DIR" || { echo "supervisor: cannot create $DIAG_DIR" >&2; exit 2; }
if ! command -v ps >/dev/null 2>&1; then
  echo "supervisor: ps is required to supervise the process tree" >&2
  exit 2
fi
: >"$LOG"

report() { printf '%s\n' "$*" >&2; }
# Diagnostics stay off the command log: that file is the command's own output.
say() { printf '%s\n' "$*" | tee -a "$DIAG" >&2; }
say_block() { tee -a "$DIAG" >&2; }
# Redact URL userinfo; the supervisor never echoes its own environment.
sanitize() { sed -E 's#(://)[^/@[:space:]]+:[^/@[:space:]]*@#\1<redacted>@#g'; }

pgid_of() { ps -o pgid= -p "$1" 2>/dev/null | tr -d ' '; }

# Pids of $1's process group plus every descendant of a member, so a
# setsid()ed escapee is still reached while its parent is visible. Zombies are
# excluded: they are already dead, only waiting to be reaped.
tree_pids() {
  ps -A -o pid=,ppid=,pgid=,stat= 2>/dev/null | awk -v root="$1" -v self="$$" '
    { n++; pid[n] = $1; ppid[n] = $2; pgid[n] = $3; stat[n] = $4 }
    END {
      for (i = 1; i <= n; i++)
        if (pid[i] == root || pgid[i] == root) live[pid[i]] = 1
      do {
        changed = 0
        for (i = 1; i <= n; i++)
          if (!(pid[i] in live) && (ppid[i] in live)) { live[pid[i]] = 1; changed = 1 }
      } while (changed)
      for (i = 1; i <= n; i++)
        if ((pid[i] in live) && stat[i] !~ /^Z/ && pid[i] != self) print pid[i]
    }' | sort -n
}

# Signal the command's processes: the group, only once it is verified to be the
# command's own (a shared group would take unrelated processes with it), plus
# every enumerated descendant by pid.
signal_tree() {
  local root=$1 sig=$2 pg p
  pg=$(pgid_of "$root")
  if [ -n "$pg" ] && [ "$pg" = "$root" ]; then
    kill -"$sig" -- "-$pg" 2>/dev/null
  fi
  for p in $(tree_pids "$root"); do
    [ "$p" -gt 1 ] && kill -"$sig" -- "$p" 2>/dev/null
  done
}

stop_tree() {
  local root=$1 end left
  signal_tree "$root" TERM
  end=$(( $(date +%s) + GRACE ))
  while [ -n "$(tree_pids "$root")" ] && [ "$(date +%s)" -lt "$end" ]; do
    sleep 1
  done
  left=$(tree_pids "$root")
  if [ -n "$left" ]; then
    signal_tree "$root" KILL
    sleep 1
    left=$(tree_pids "$root")
  fi
  [ -z "$left" ] || report "supervisor: could not terminate pids: $(echo $left)"
}

# Block until pid $1 exits or epoch $2 passes: 0 = exited, 124 = deadline.
wait_until() {
  local pid=$1 end=$2 st
  while kill -0 "$pid" 2>/dev/null; do
    st=$(ps -o stat= -p "$pid" 2>/dev/null | tr -d ' ')
    case $st in Z*) break ;; esac
    [ "$(date +%s)" -lt "$end" ] || return 124
    sleep 1
  done
  return 0
}

# One bounded backtrace. An attach failure is recorded as such, never as a stack.
backtrace() {
  local pid=$1 gpid rc
  if ! command -v gdb >/dev/null 2>&1; then
    say "gdb: not installed; no backtrace attempted for pid $pid"
    return 0
  fi
  say "### gdb -p $pid (bounded ${GDB_BOUND}s)"
  set -m
  gdb -batch -ex 'set pagination off' -ex 'thread apply all bt' -p "$pid" >>"$DIAG" 2>&1 &
  gpid=$!
  set +m
  if wait_until "$gpid" $(( $(date +%s) + GDB_BOUND )); then
    wait "$gpid"
    rc=$?
    say "gdb: exit $rc for pid $pid (a nonzero exit means attach failed; no stack claimed)"
  else
    kill -KILL -- "-$gpid" 2>/dev/null || kill -KILL "$gpid" 2>/dev/null
    wait "$gpid" 2>/dev/null
    say "gdb: bounded after ${GDB_BOUND}s for pid $pid; backtrace incomplete"
  fi
}

# Everything the log cannot show by itself, captured before any signal is sent.
capture_diagnostics() {
  local root=$1 pids p t seen=0
  pids=$(tree_pids "$root")
  say "supervisor: deadline ${DEADLINE}s reached; capturing diagnostics before termination"
  say "time: $(date -u +%Y-%m-%dT%H:%M:%SZ)  leader: $root  pgid: $(pgid_of "$root")"

  {
    echo
    echo "## processes (pid ppid pgid stat etime args)"
    if [ -n "$pids" ]; then
      for p in $pids; do
        ps -o pid=,ppid=,pgid=,stat=,etime=,args= -p "$p" 2>/dev/null
      done
    fi
  } | sanitize | say_block

  {
    echo
    echo "## thread state (/proc/<pid>/task/<tid> wchan syscall state)"
    if [ -d /proc ]; then
      for p in $pids; do
        for t in /proc/"$p"/task/*; do
          [ -d "$t" ] || continue
          printf '%s/%s wchan=%s syscall=%s state=%s\n' "$p" "${t##*/}" \
            "$(cat "$t/wchan" 2>/dev/null)" \
            "$(cat "$t/syscall" 2>/dev/null)" \
            "$(cat "$t/state" 2>/dev/null)"
        done
      done
    else
      echo "(no /proc on this platform)"
    fi
    echo
    echo "## /proc/locks"
    cat /proc/locks 2>/dev/null || echo "(unavailable)"
  } | say_block

  {
    echo
    echo "## last ${TAIL_LINES} lines of ${LOG}"
    tail -n "$TAIL_LINES" "$LOG" 2>/dev/null
    echo
    echo "## candidate tests: recent libtest lines (candidates only, NOT proof of the blocked thread)"
    grep -a -E '^ *Running ' "$LOG" 2>/dev/null | tail -n 1
    grep -a -E '^test .* \.\.\.' "$LOG" 2>/dev/null | tail -n 10
  } | sanitize | say_block

  say "## backtraces"
  for p in $pids; do
    seen=$((seen + 1))
    if [ "$seen" -gt "$GDB_CAP" ]; then
      say "gdb: skipped the remaining pids (cap ${GDB_CAP})"
      break
    fi
    backtrace "$p"
  done
}

RUNNER=''
STREAMER=''
STOPPED=0

cleanup() {
  local status=$?
  trap - EXIT INT TERM HUP
  if [ -n "$RUNNER" ] && [ "$STOPPED" = 0 ] && [ -n "$(tree_pids "$RUNNER")" ]; then
    STOPPED=1
    report "supervisor: cleaning up the supervised process group"
    stop_tree "$RUNNER"
    wait "$RUNNER" 2>/dev/null
  fi
  if [ -n "$STREAMER" ]; then
    kill "$STREAMER" 2>/dev/null
    wait "$STREAMER" 2>/dev/null
  fi
  exit "$status"
}
trap cleanup EXIT
trap 'report "supervisor: cancelled (SIGINT)"; exit 130' INT
trap 'report "supervisor: cancelled (SIGTERM)"; exit 143' TERM
trap 'report "supervisor: cancelled (SIGHUP)"; exit 129' HUP

report "supervisor: deadline ${DEADLINE}s, diagnostics in ${DIAG_DIR}"
report "supervisor: command: $*"

# The command appends to the log and tail mirrors it, so output stays live
# without piping the command through tee (which would hide its exit status and
# put the pipeline, not the command, in the supervised slot).
tail -n +1 -f "$LOG" &
STREAMER=$!

set -m
"$@" >>"$LOG" 2>&1 &
RUNNER=$!
set +m

RUNNER_PGID=$(pgid_of "$RUNNER")
if [ -n "$RUNNER_PGID" ] && [ "$RUNNER_PGID" != "$RUNNER" ]; then
  report "supervisor: warning: supervised command is not its own process-group leader (pgid ${RUNNER_PGID:-unknown}); only enumerated descendants will be terminated"
fi

TIMEOUT=0
RC=0
wait_until "$RUNNER" $(( $(date +%s) + DEADLINE )) || RC=$?
if [ "$RC" -ne 0 ]; then
  if [ -z "$(ps -o pid= -p "$RUNNER" 2>/dev/null)" ] && kill -0 "$RUNNER" 2>/dev/null; then
    report "supervisor: ps cannot observe pid $RUNNER, so its process tree cannot be enumerated or verified; refusing to signal it"
    exit 124
  fi
  TIMEOUT=1
  : >"$DIAG"
  capture_diagnostics "$RUNNER"
  STOPPED=1
  stop_tree "$RUNNER"
fi
wait "$RUNNER"
STATUS=$?

kill "$STREAMER" 2>/dev/null
wait "$STREAMER" 2>/dev/null
STREAMER=''

if [ "$TIMEOUT" = 1 ]; then
  report "supervisor: TIMEOUT after ${DEADLINE}s, supervised process tree terminated; diagnostics: $DIAG"
  exit 124
fi
[ "$STATUS" -eq 0 ] || report "supervisor: command failed with status $STATUS (output: $LOG)"
exit "$STATUS"
