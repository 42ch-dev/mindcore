#!/usr/bin/env bash
# Bounded supervisor for one long test command (the rust job's workspace test).
#
# - Runs the command in its own process group. Its output goes through one
#   stream filter to the console and to a retained log, so the log and every
#   diagnostic line share the same masking boundary and the command's own exit
#   status is preserved.
# - On the deadline: captures the process tree, per-thread comm/state/wchan/
#   syscall and, where permitted, the kernel stack, /proc/locks, the kernel log
#   (hung-task and block-IO lines included), bounded gdb backtraces and the
#   last output plus candidate test lines, then TERMs the verified group,
#   waits a grace period, KILLs what remains and exits 124.
# - On normal completion it exits with the command's own status; on a
#   cancellation signal it terminates the same group and exits 128+signal.
#
# Usage: tooling/ci/test-supervisor.sh cargo test --locked --workspace
#
# Environment:
#   CI_TEST_TIMEOUT_SECONDS     hard deadline, default 600 (below the job timeout)
#   CI_TEST_KILL_GRACE_SECONDS  TERM -> KILL grace period, default 10
#   CI_TEST_DRAIN_SECONDS       output drain bound after the command ends, default 10
#   CI_TEST_GDB_TIMEOUT_SECONDS per-process backtrace bound, default 20
#   CI_TEST_DMESG_TIMEOUT_SECONDS kernel-log bound, default 10
#   CI_TEST_DIAGNOSTICS_DIR     artifact directory, default ${RUNNER_TEMP:-/tmp}/mindcore-test-diagnostics
#   CI_TEST_PROC_ROOT           procfs root, default /proc (fixture seam: a fake tree)
#
# Masking boundary: the filter redacts URL userinfo with or without a password
# (everything between "://" and the last "@" of the authority component, so "/"
# and "@" inside a password are covered), "Bearer <token>" values, and the values
# of password/passwd/secret/token/api-key/api_key/authorization labels in
# "key=value", "key: value", "key": "value" and "key"="value" form. A quoted
# value (single or double quotes, also when backslash-escaped) is masked through
# its closing quote whatever it contains, spaces and angle brackets included; an
# unquoted value is masked up to the next delimiter. A URL whose path contains
# "@" is over-redacted (safe direction). It is NOT a general secret scanner:
# unlabelled, encoded or re-formatted secrets in test output are not detected.
#
# Limitation: a descendant that leaves the process group with setsid() and is
# reparented before the deadline is signalled from the pre-termination pid
# snapshot, but a process started after that snapshot is out of reach; no
# enclosing cgroup is available here to close that race.
set -uo pipefail

if [ $# -eq 0 ]; then
  echo "usage: $0 <command> [args...]" >&2
  exit 2
fi

DEADLINE=${CI_TEST_TIMEOUT_SECONDS:-600}
GRACE=${CI_TEST_KILL_GRACE_SECONDS:-10}
DRAIN=${CI_TEST_DRAIN_SECONDS:-10}
GDB_BOUND=${CI_TEST_GDB_TIMEOUT_SECONDS:-20}
DMESG_BOUND=${CI_TEST_DMESG_TIMEOUT_SECONDS:-10}
DIAG_DIR=${CI_TEST_DIAGNOSTICS_DIR:-${RUNNER_TEMP:-/tmp}/mindcore-test-diagnostics}
PROC_ROOT=${CI_TEST_PROC_ROOT:-/proc}
LOG=$DIAG_DIR/command.log
DIAG=$DIAG_DIR/diagnostics.txt
TAIL_LINES=40
GDB_HELPERS=2
GDB_BUDGET=$(( GDB_BOUND * 6 ))
DMESG_TAIL=60
STACK_LINES=16

mkdir -p "$DIAG_DIR" || { echo "supervisor: cannot create $DIAG_DIR" >&2; exit 2; }
if ! command -v ps >/dev/null 2>&1 || ! command -v awk >/dev/null 2>&1 || ! command -v perl >/dev/null 2>&1; then
  echo "supervisor: ps, awk and perl are required to supervise and mask the output" >&2
  exit 2
fi
: >"$LOG"

# Raw process output and gdb output stay outside the artifact directory so no
# unmasked copy is ever published next to the sanitized artifacts.
TMP_ROOT=$(mktemp -d "${TMPDIR:-/tmp}/test-supervisor.XXXXXX") || exit 2
FIFO=$TMP_ROOT/stream
GDB_RAW=$TMP_ROOT/gdb.out
DMESG_RAW=$TMP_ROOT/dmesg.out
# Written by the reader at its own EOF: the only proof that the last line was
# copied. Never derived from kill -0 or from the supervisor's own timing.
DRAINED=$TMP_ROOT/reader.done
mkfifo "$FIFO" || exit 2

# One masking boundary for every console line and artifact line. Each rule
# replaces in place and cannot re-match its own replacement, so the loops end.
SCRUB=$(cat <<'AWK'
function sensitive(label,   parts, n, k, w) {
  # A label is sensitive when one of its [_.-]-separated words is a credential
  # word (api + key counts as one), so AWS_SECRET_ACCESS_KEY and DB_PASSWORD
  # match while tokenizer_salt does not.
  n = split(label, parts, /[_.-]+/)
  for (k = 1; k <= n; k++) {
    w = parts[k]
    if (w == "password" || w == "passwd" || w == "secret" || w == "token" ||
        w == "authorization" || w == "authorisation") return 1
    if (w == "api" && k < n && parts[k + 1] == "key") return 1
  }
  return 0
}
function mask_key(s,   pos, n, seg, st, len, t, e1, e2, i, end, tail, lab) {
  # Scan forward only: a masked key is never revisited, so the value class may
  # accept any character (angle brackets included) without the replacement
  # re-matching itself.
  pos = 1
  n = 0
  while (n++ < 1000 && pos <= length(s)) {
    seg = substr(s, pos)
    if (!match(tolower(seg), /\\?"?[a-z0-9_.-]+\\?"?[[:space:]]*[=:][[:space:]]*(\\?"([^"\\]|\\.)*\\?"|\\?'([^'\\]|\\.)*\\?'|[^[:space:]"',;<>=]+)/) &&
        !match(tolower(seg), /\\?"?[a-z0-9_.-]+\\?"?[[:space:]]*[=:][[:space:]]*\\?"([^"\\]|\\.)*$/) &&
        !match(tolower(seg), /\\?"?[a-z0-9_.-]+\\?"?[[:space:]]*[=:][[:space:]]*\\?'([^'\\]|\\.)*$/)) break
    st = pos + RSTART - 1
    len = RLENGTH
    t = substr(tolower(seg), RSTART, len)
    lab = t
    sub(/[[:space:]]*[=:].*$/, "", lab)
    gsub(/["\\]/, "", lab)
    if (!sensitive(lab)) {
      pos = st + len
      continue
    }
    e1 = index(t, "=")
    e2 = index(t, ":")
    i = 0
    if (e1 > 0 && (e2 == 0 || e1 < e2)) i = e1
    else i = e2
    end = st + i - 1
    while (substr(s, end + 1, 1) == " " || substr(s, end + 1, 1) == "\t") end++
    if (substr(s, end + 1, 1) == "\\" && (substr(s, end + 2, 1) == "\"" || substr(s, end + 2, 1) == "'")) end += 2
    else if (substr(s, end + 1, 1) == "\"" || substr(s, end + 1, 1) == "'") end++
    tail = st + len
    if (substr(s, tail - 1, 1) == "\"" || substr(s, tail - 1, 1) == "'") {
      if (substr(s, tail - 2, 1) == "\\") tail -= 2
      else tail -= 1
    }
    s = substr(s, 1, end) "<redacted>" substr(s, tail)
    pos = end + 11
  }
  return s
}

function scrub(s,   n) {
  # Userinfo is everything between "://" and the last "@" of the authority
  # component; "/" and "@" inside a password are part of it.
  n = 0
  while (n++ < 1000 && match(s, /:\/\/[^[:space:]?#<>"',;]*@/))
    s = substr(s, 1, RSTART + 2) "<redacted>@" substr(s, RSTART + RLENGTH)
  n = 0
  while (n++ < 1000 && match(s, /[Bb][Ee][Aa][Rr][Ee][Rr][[:space:]]+[A-Za-z0-9._~+\/=-]+/))
    s = substr(s, 1, RSTART + 5) " <redacted>" substr(s, RSTART + RLENGTH)
  return mask_key(s)
}
{ l = scrub($0); print l >> out; print l; fflush(out); fflush() }
END { if (done != "") { print "" >> done; close(done) } }
AWK
)

# Copy stdin to the console and to $1, masked. One program, every writer.
scrub_out() { LC_ALL=C awk -v out="$1" "$SCRUB"; }
report() { printf '%s\n' "$*" | scrub_out /dev/null; }
say() { printf '%s\n' "$*" | scrub_out "$DIAG"; }

pgid_of() { ps -o pgid= -p "$1" 2>/dev/null | tr -d ' '; }

# Pids of $1's process group plus every descendant of a member, so a child that
# left the group is still reached while its parent is visible. Zombies are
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

# The still-running subset of an already captured pid list.
live_of() {
  local out='' p st
  for p in $*; do
    st=$(ps -o stat= -p "$p" 2>/dev/null | tr -d ' ')
    case $st in '' | Z*) ;; *) out="$out $p" ;; esac
  done
  echo $out
}

# Signal the captured pid set and, first, the command's group when that group is
# verified to be the command's own (a shared group would take unrelated
# processes with it). Signalling the captured pids by number is what reaches a
# child that leaves the group and is reparented once its parent dies.
signal_pids() {
  local root=$1 sig=$2 pids=$3 pg p
  pg=$(pgid_of "$root")
  if [ -n "$pg" ] && [ "$pg" = "$root" ]; then
    kill -"$sig" -- "-$pg" 2>/dev/null
  fi
  for p in $pids; do
    [ "$p" -gt 1 ] && kill -"$sig" -- "$p" 2>/dev/null
  done
}

stop_tree() {
  local root=$1 pids end live
  pids=$(tree_pids "$root")
  signal_pids "$root" TERM "$pids"
  end=$(( $(date +%s) + GRACE ))
  while [ "$(date +%s)" -lt "$end" ]; do
    live=$(live_of $pids)
    [ -z "$live" ] && break
    sleep 1
  done
  live=$(live_of $pids)
  if [ -n "$live" ]; then
    signal_pids "$root" KILL "$live"
    sleep 1
    live=$(live_of $live)
  fi
  [ -z "$live" ] || report "supervisor: could not terminate pids:$live"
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

# One bounded backtrace. Attach failure is recorded as such, never as a stack.
backtrace() {
  local pid=$1 bound=${2:-$GDB_BOUND} gpid rc
  if ! command -v gdb >/dev/null 2>&1; then
    say "gdb: not installed; no backtrace attempted for pid $pid"
    return 0
  fi
  say "### gdb -p $pid (bounded ${bound}s)"
  set -m
  gdb -batch -ex 'set pagination off' -ex 'thread apply all bt' -p "$pid" >"$GDB_RAW" 2>&1 &
  gpid=$!
  set +m
  if wait_until "$gpid" $(( $(date +%s) + bound )); then
    wait "$gpid"
    rc=$?
    scrub_out "$DIAG" <"$GDB_RAW"
    say "gdb: exit $rc for pid $pid (a nonzero exit means attach failed; no stack claimed)"
  else
    kill -KILL -- "-$gpid" 2>/dev/null || kill -KILL "$gpid" 2>/dev/null
    wait "$gpid" 2>/dev/null
    say "gdb: bounded after ${bound}s for pid $pid; backtrace incomplete"
  fi
  : >"$GDB_RAW"
}

# Every cargo/test process gets one attempt, its per-attempt bound compressed to
# fit the phase budget; helpers come after, up to GDB_HELPERS, budget permitting.
backtraces() {
  local pids=$1 relevant= helpers= p args end skipped total bound remaining
  for p in $pids; do
    args=$(proc_cmdline "$p")
    case $args in
      *cargo* | */deps/* | *target/debug* | *target/release* | *libtest*)
        relevant="$relevant $p" ;;
      *) helpers="$helpers $p" ;;
    esac
  done
  end=$(( $(date +%s) + GDB_BUDGET ))
  say "## backtraces"
  total=$(echo $relevant | wc -w)
  for p in $relevant; do
    bound=$GDB_BOUND
    if [ "$total" -gt 0 ]; then
      remaining=$(( end - $(date +%s) ))
      if [ "$remaining" -lt $(( GDB_BOUND * total )) ]; then
        bound=$(( remaining / total ))
        [ "$bound" -ge 1 ] || bound=1
      fi
      total=$(( total - 1 ))
    fi
    backtrace "$p" "$bound"
  done
  skipped=0
  total=$(echo $helpers | wc -w)
  for p in $helpers; do
    [ "$skipped" -lt "$GDB_HELPERS" ] || break
    if [ "$(date +%s)" -ge "$end" ]; then
      say "gdb: ${GDB_BUDGET}s backtrace budget exhausted; remaining pids have no backtrace"
      break
    fi
    skipped=$(( skipped + 1 ))
    backtrace "$p"
  done
  [ "$total" -le "$GDB_HELPERS" ] ||
    say "gdb: ${total} helper pids, backtraces for the first ${GDB_HELPERS} (cargo/test pids take priority)"
}

# One bounded proc file read folded onto one line. A denied or absent file
# yields an empty value: diagnostics must never fail on a permission error.
proc_text() {
  local path=$1 limit=${2:-256}
  head -c "$limit" -- "$path" 2>/dev/null | tr '\0' ' ' | tr '\n' ' ' | sed 's/ *$//'
}

# ps truncates args to terminal width and can cut a quoted credential before
# its closing quote. Prefer Linux's complete NUL-delimited command line.
proc_cmdline() {
  local pid=$1
  if [ -r "$PROC_ROOT/$pid/cmdline" ]; then
    proc_text "$PROC_ROOT/$pid/cmdline" 32768
  else
    ps -o args= -p "$pid" 2>/dev/null
  fi
}

# Kernel-side evidence: whether a thread sat in uninterruptible sleep (D) or
# the kernel announced a hung task or a block-IO error. Passwordless sudo is
# expected on hosted runners; a refusal is recorded and the capture continues.
kernel_log() {
  local pid rc
  say "### sudo dmesg -T (bounded ${DMESG_BOUND}s)"
  if ! command -v sudo >/dev/null 2>&1 || ! command -v dmesg >/dev/null 2>&1; then
    say "dmesg: not available on this image; kernel IO evidence missing"
    return 0
  fi
  set -m
  sudo -n dmesg -T >"$DMESG_RAW" 2>&1 &
  pid=$!
  set +m
  if ! wait_until "$pid" $(( $(date +%s) + DMESG_BOUND )); then
    kill -KILL -- "-$pid" 2>/dev/null || kill -KILL "$pid" 2>/dev/null
    wait "$pid" 2>/dev/null
    say "dmesg: bounded after ${DMESG_BOUND}s; kernel log incomplete"
  else
    wait "$pid"
    rc=$?
    if [ "$rc" -eq 0 ]; then
      echo "## kernel log tail (last ${DMESG_TAIL} lines)" | scrub_out "$DIAG"
      tail -n "$DMESG_TAIL" "$DMESG_RAW" | audit_unescape | scrub_out "$DIAG"
      echo "## kernel log: hung-task and block-IO lines (last 40)" | scrub_out "$DIAG"
      grep -aiE 'blocked for more than|hung task|info: task|i/o error|blk_update_request|uninterruptible' "$DMESG_RAW" 2>/dev/null |
        tail -n 40 | audit_unescape | scrub_out "$DIAG"
    else
      say "dmesg: unavailable, sudo/dmesg exited $rc; kernel IO evidence missing"
      scrub_out "$DIAG" <"$DMESG_RAW"
    fi
  fi
  : >"$DMESG_RAW"
}

# The Linux audit log prints argv bytes as C escapes. Decode before masking so
# a quoted credential is recognizable, but keep every kernel record on one line:
# a decoded newline would split a credential away from its label before masking.
audit_unescape() {
  perl -pe 's/\\(x([0-9A-Fa-f]{2})|.)/defined $2 ? (hex($2) == 10 || hex($2) == 13 ? " " : chr(hex($2))) : $1 eq "n" || $1 eq "r" ? " " : $1 eq "t" ? "\t" : $1/ge'
}

# Everything the log cannot show by itself, captured before any signal is sent.
capture_diagnostics() {
  local root=$1 pids p t
  pids=$(tree_pids "$root")
  say "supervisor: deadline ${DEADLINE}s reached; capturing diagnostics before termination"
  say "time: $(date -u +%Y-%m-%dT%H:%M:%SZ)  leader: $root  pgid: $(pgid_of "$root")"

  {
    echo
    echo "## processes (pid ppid pgid stat etime args)"
    if [ -n "$pids" ]; then
      for p in $pids; do
        printf '%s %s %s %s %s %s\n' "$p" "$(ps -o ppid= -p "$p" 2>/dev/null)" \
          "$(ps -o pgid= -p "$p" 2>/dev/null)" "$(ps -o stat= -p "$p" 2>/dev/null)" \
          "$(ps -o etime= -p "$p" 2>/dev/null)" "$(proc_cmdline "$p")"
      done
    fi
  } | scrub_out "$DIAG"

  {
    echo
    echo "## threads (${PROC_ROOT}/<pid>/task/<tid>: comm, state stat-field-3, wchan, syscall, kernel stack)"
    if [ -d "$PROC_ROOT" ]; then
      for p in $pids; do
        for t in "$PROC_ROOT/$p"/task/*; do
          [ -d "$t" ] || continue
          printf '%s/%s comm=%s state=%s wchan=%s syscall=%s\n' "$p" "${t##*/}" \
            "$(proc_text "$t/comm" 64)" \
            "$(awk '{ print $3 }' "$t/stat" 2>/dev/null)" \
            "$(proc_text "$t/wchan" 64)" \
            "$(proc_text "$t/syscall" 200)"
          if stack=$(head -n "$STACK_LINES" -- "$t/stack" 2>/dev/null) && [ -n "$stack" ]; then
            printf '%s\n' "$stack" | sed 's/^/    /'
          else
            printf '  stack: unavailable (kernel denied or task running)\n'
          fi
        done
      done
    else
      echo "(no ${PROC_ROOT} on this platform)"
    fi
    echo
    echo "## ${PROC_ROOT}/locks"
    cat "$PROC_ROOT/locks" 2>/dev/null || echo "(unavailable)"
  } | scrub_out "$DIAG"

  kernel_log
  backtraces "$pids"
}

# The command's own output and the candidate test lines, read after the stream
# was drained: before that the reader may still be behind the writer.
capture_output() {
  {
    echo
    echo "## last ${TAIL_LINES} lines of ${LOG}"
    tail -n "$TAIL_LINES" "$LOG" 2>/dev/null
    echo
    echo "## candidate tests: recent libtest or nextest lines (candidates only, NOT proof of the blocked thread)"
    grep -a -E '^ *Running ' "$LOG" 2>/dev/null | tail -n 1
    grep -a -E '^test .* \.\.\.' "$LOG" 2>/dev/null | tail -n 10
    grep -a -E '^ *Starting .* tests? across' "$LOG" 2>/dev/null | tail -n 1
    grep -a -E '^ *(PASS|FAIL|SLOW|TIMEOUT|TERMINATING) \[' "$LOG" 2>/dev/null | tail -n 10
  } | scrub_out "$DIAG"
}

# Wait for the reader's own end-of-stream marker, written only after it consumed
# EOF and flushed every line. kill -0 cannot serve here: it reports "gone" for
# pids this platform cannot resolve, which ends the drain before the last line
# reached the log. Bounded in case a leaked descendant keeps the pipe open.
drain_stream() {
  local end
  [ -n "$READER" ] || return 0
  end=$(( $(date +%s) + DRAIN ))
  while [ ! -f "$DRAINED" ] && [ "$(date +%s)" -lt "$end" ]; do
    sleep 0.1
  done
  if [ -f "$DRAINED" ]; then
    wait "$READER" 2>/dev/null
  else
    report "supervisor: the reader did not reach end of stream within ${DRAIN}s; last lines may be missing"
    kill "$READER" 2>/dev/null
    wait "$READER" 2>/dev/null
  fi
  READER=''
}

RUNNER=''
READER=''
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
  drain_stream
  rm -rf "$TMP_ROOT"
  exit "$status"
}
trap cleanup EXIT
trap 'report "supervisor: cancelled (SIGINT)"; exit 130' INT
trap 'report "supervisor: cancelled (SIGTERM)"; exit 143' TERM
trap 'report "supervisor: cancelled (SIGHUP)"; exit 129' HUP

report "supervisor: deadline ${DEADLINE}s, diagnostics in ${DIAG_DIR}"
report "supervisor: command: $*"

# The command writes into the pipe; the reader masks every line once, for the
# console and the artifact, and ends at EOF when the last writer closes.
LC_ALL=C awk -v out="$LOG" -v done="$DRAINED" "$SCRUB" <"$FIFO" &
READER=$!

set -m
"$@" >"$FIFO" 2>&1 &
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

drain_stream

if [ "$TIMEOUT" = 1 ]; then
  capture_output
  report "supervisor: TIMEOUT after ${DEADLINE}s, supervised process tree terminated; diagnostics: $DIAG"
  exit 124
fi
[ "$STATUS" -eq 0 ] || report "supervisor: command failed with status $STATUS (output: $LOG)"
exit "$STATUS"
