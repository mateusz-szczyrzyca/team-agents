#!/usr/bin/env bash
# tools/test-lock.sh label command [args...] — runs a test command when no other test run on this machine holds the
# test lock, and holds it meanwhile. Every Makefile target that runs tests goes through it: agents ran make gate at the
# same time in their worktrees, and their runs raced — one passed, another failed on the other's load or files.
#
# - The lock: TEST_LOCK_FILE (/tmp/.make.command.lck), held with flock; the holder is written into it (label,
#   directory, pid, process group, PID namespace, start). The file stays: removing it while another run waits on it
#   would let two runs hold "the" lock at once.
# - Busy: refuses at once with the message every agent knows, and who holds it; exit 75. TEST_LOCK_WAIT=1 (or
#   GATE_WAIT=1) waits instead.
# - TEST_LOCK_MARK, when set, is where the wait in line is marked: `waiting <unix seconds>` before the wait and `held
#   <unix seconds>` once the lock is taken, each written whole. The daemon's gate reads it to pause its timeout while
#   the gate waits; a mark that cannot be written is told and never stops the run.
# - A holder that died frees the lock at once: the kernel releases a flock with the last process holding it, and only
#   this script holds it (the command does not inherit its descriptor).
# - A holder is taken for hung, its test run (process group) stopped and the lock taken over, when it is alive past
#   TEST_LOCK_STALE_MIN (10) minutes and its process group has used no CPU for TEST_LOCK_IDLE_SEC (60) seconds — a test
#   run takes some 5 minutes, but under the load of other runs a busy one takes longer and is left alone — or when it is
#   past TEST_LOCK_MAX_MIN (30) minutes, whatever it does. The CPU is sampled by whoever asks for the lock, into
#   TEST_LOCK_FILE.progress. A holder that runs in another PID namespace — a gate inside the daemon's container — is
#   never signalled: its process-group number means nothing here. It is only reported, and the caller waits for it.
# - A run inside a run (make gate's steps, the tests of the gate) does not lock again: TEST_LOCK_HELD is set.
# - Waiters keep a line, so the lock goes in turn, not to whoever retries when it is let go: a waiter's place is a file
#   in TEST_LOCK_FILE.queue ([<rank>]<start in ns>-<pidns inode>-<pid>), the lock goes only to the first in line, and a
#   run that does not wait refuses while someone waits, even with the lock free. TEST_LOCK_PRIORITY=merge|member adds a
#   leading rank digit (0 for merge, 1 for member, none for ordinary) so higher-priority waiters sort first while older
#   copies of the script keep the same order and still judge the place by its flock. A waiter is alive while it holds an
#   flock on its own place file — the kernel releases it when the waiter dies, and it works across PID namespaces, where
#   a PID is not a name; a place of the old format (<start in ns>-<pid>) has no flock and is judged by its PID, as
#   before. A dead waiter's place is removed.
# - The gate in an agent's worktree runs through agent gate, which records its result (agent gate-status): an agent's
#   make gate, from habit, is otherwise a run nobody can check. agent gate marks its own run (AGENT_GATE_RUN): the gate
#   inside it runs here as before.
set -uo pipefail

LOCK_FILE=${TEST_LOCK_FILE:-/tmp/.make.command.lck}   # the machine's test lock
STALE_MIN=${TEST_LOCK_STALE_MIN:-10}                  # a holder older than this many minutes is taken for hung when idle
IDLE_SEC=${TEST_LOCK_IDLE_SEC:-60}                    # a holder past STALE_MIN is idle after this many seconds without CPU
MAX_MIN=${TEST_LOCK_MAX_MIN:-30}                      # a holder older than this many minutes is taken for hung, busy or not
WAIT=${TEST_LOCK_WAIT:-${GATE_WAIT:-}}                # non-empty: wait for the lock instead of refusing
MARK=${TEST_LOCK_MARK:-}                              # when set: the file the wait in line is marked in, `waiting`/`held`
PRIORITY=${TEST_LOCK_PRIORITY:-}                      # merge or member: an earlier place in the line; empty: the ordinary place
EXIT_BUSY=75                                          # EX_TEMPFAIL: try again later
QUEUE=$LOCK_FILE.queue                                # the waiters' line: a file each, [<rank>]<start in ns>-<pidns inode>-<pid>
PROGRESS=$LOCK_FILE.progress                          # the last sample of the holder's CPU: pgid=, cpu=, at= (epoch seconds)
MESSAGE="another tests are running now - please wait before you try again"

if (($# < 2)); then
  echo "usage: tools/test-lock.sh label command [args...]" >&2
  exit 2
fi
label=$1
shift

if [[ -n ${TEST_LOCK_HELD:-} ]]; then   # a run inside a run that holds the lock
  exec "$@"
fi

# the gate in a task's worktree, not inside agent gate: through agent gate, which records its result
if [[ $label == gate && -z ${AGENT_GATE_RUN:-} ]] && command -v agent > /dev/null; then
  task=$(agent _task_of_dir "$PWD" 2> /dev/null) || task=""
  if [[ -n $task ]]; then
    echo "test-lock: in the worktree of task $task the gate runs through agent gate, which records its result" >&2
    exec agent gate "$task" ${WAIT:+--wait}
  fi
fi

# pid_namespace — the inode of this shell's PID namespace (`pid:[<inode>]`), the number that names it; "unknown" when
# it cannot be read, reported on stderr. "unknown" is never taken for a namespace: a holder or a caller that is
# unknown is never signalled by another one (take_over)
pid_namespace() {
  local ns
  ns=$(readlink /proc/self/ns/pid 2> /dev/null) || ns=""
  if [[ $ns == *'['*']' ]]; then
    ns=${ns##*[}
    ns=${ns%]}
    if [[ $ns =~ ^[0-9]+$ ]]; then
      printf '%s' "$ns"
      return 0
    fi
  fi
  echo "test-lock: cannot read the PID namespace of this shell (/proc/self/ns/pid); it is taken as unknown" >&2
  printf 'unknown'
}

# place_alive file — whether the waiter that took this place still runs. A place of the new format
# (<start in ns>-<pidns inode>-<pid>) is alive while its flock is held: a non-blocking flock that succeeds means
# nobody holds it, so the waiter is gone. A place of the old format (<start in ns>-<pid>) has no flock and is
# judged by its PID, as before.
place_alive() {
  local place=$1 name=${1##*/} pid
  if [[ $name =~ ^[0-9]+-([0-9]+|unknown)-[0-9]+$ ]]; then
    if flock -n "$place" -c true 2> /dev/null; then
      return 1
    fi
    return 0
  fi
  pid=${name##*-}
  [[ $pid =~ ^[0-9]+$ ]] && kill -0 "$pid" 2> /dev/null
}

# waiters — the live waiters' places in line, oldest first; a dead waiter's place is removed
waiters() {
  local f
  for f in "$QUEUE"/*; do
    [[ -e $f ]] || continue
    if place_alive "$f"; then
      printf '%s\n' "${f##*/}"
    else
      rm -f "$f"
    fi
  done
}

# holder_field name — a field of the holder written into the lock file
holder_field() { sed -n "s/^$1=//p" "$LOCK_FILE" 2> /dev/null | head -n 1; }

# holder — who holds the lock, in one line
holder() {
  printf '%s in %s (pid %s), for %s min' "$(holder_field label)" "$(holder_field dir)" "$(holder_field pid)" \
    "$(( ($(date +%s) - $(holder_start)) / 60 ))"
}

# holder_start — when the holder took the lock (epoch seconds); the file's time when it does not say
holder_start() {
  local s
  s=$(holder_field start)
  [[ $s =~ ^[0-9]+$ ]] || s=$(stat -c %Y "$LOCK_FILE" 2> /dev/null || date +%s)
  printf '%s' "$s"
}

if ! exec 9>> "$LOCK_FILE"; then
  echo "test-lock: cannot open $LOCK_FILE" >&2
  exit 1
fi

# group_cpu pgid — the CPU time (clock ticks: utime + stime + cutime + cstime) of every process of the process group
group_cpu() {
  local stat line rest total=0
  local -a f
  for stat in /proc/[0-9]*/stat; do
    # a process that ends during the read has no stat file any more: it is skipped, its CPU is in its parent's cutime
    read -r line 2> /dev/null < "$stat" || continue
    rest=${line##*) }   # after "pid (comm) ": comm may hold spaces and parentheses, so cut at the last one
    read -r -a f <<< "$rest"
    [[ ${f[2]:-} == "$1" ]] || continue   # fields: state ppid pgrp ... utime(11) stime(12) cutime(13) cstime(14)
    total=$((total + ${f[11]:-0} + ${f[12]:-0} + ${f[13]:-0} + ${f[14]:-0}))
  done
  printf '%s' "$total"
}

# idle_seconds pgid start — how long the group has used no CPU (stdout, status 0); status 1 and a new sample in
# TEST_LOCK_FILE.progress when there is no sample of this holder or the CPU changed since it
idle_seconds() {
  local pg=$1 start=$2 cpu now s_pg="" s_cpu="" s_at=""
  cpu=$(group_cpu "$pg")
  now=$(date +%s)
  if [[ -r $PROGRESS ]]; then
    s_pg=$(sed -n 's/^pgid=//p' "$PROGRESS" | head -n 1)
    s_cpu=$(sed -n 's/^cpu=//p' "$PROGRESS" | head -n 1)
    s_at=$(sed -n 's/^at=//p' "$PROGRESS" | head -n 1)
  fi
  # a sample older than the holder is a sample of an earlier one whose group number came round again
  if [[ $s_pg == "$pg" && $s_cpu == "$cpu" && $s_at =~ ^[0-9]+$ ]] && ((s_at >= start)); then
    printf '%s' "$((now - s_at))"
    return 0
  fi
  # written in place, never renamed: the file is a bind mount in the daemon's container, and a rename onto a mount
  # point fails there, while on the host it would detach the inode the container still holds
  printf 'pgid=%s\ncpu=%s\nat=%s\n' "$pg" "$cpu" "$now" > "$PROGRESS" || return 1
  return 1
}

# take_over — stops a hung holder that runs in this PID namespace and takes the lock (status 0). 1: the holder
# is not taken for hung. 2: the holder is hung (past TEST_LOCK_MAX_MIN) but runs in another PID namespace, whose
# process-group numbers mean nothing here: it is never signalled, only reported by the caller. A holder of the
# old format (no pidns) is signalled by the old rule. Hung: past TEST_LOCK_MAX_MIN, or past TEST_LOCK_STALE_MIN
# with no CPU for TEST_LOCK_IDLE_SEC seconds.
take_over() {
  local pg start age why idle hns own_ns
  start=$(holder_start)
  age=$(($(date +%s) - start))
  pg=$(holder_field pgid)
  hns=$(holder_field pidns)
  if [[ -n $hns ]]; then
    # a holder that names a namespace is signalled only when both sides name the same one; an unknown namespace
    # on either side (not readable, or written as "unknown") is never taken for ours. The holder's process group
    # and CPU are invisible from another namespace, so only the hard ceiling applies there
    own_ns=$(pid_namespace)
    if [[ $hns == unknown || $own_ns == unknown || $hns != "$own_ns" ]]; then
      ((age >= MAX_MIN * 60)) || return 1
      return 2
    fi
  fi
  if ((age >= MAX_MIN * 60)); then
    why="past ${MAX_MIN} min"
  else
    ((age >= STALE_MIN * 60)) || return 1
    [[ $pg =~ ^[0-9]+$ ]] || return 1
    idle=$(idle_seconds "$pg" "$start") || return 1
    ((idle >= IDLE_SEC)) || return 1
    why="no CPU for ${idle} s"
  fi
  echo "test-lock: $(holder) — $why, taken for hung: its test run is stopped" >&2
  if [[ $pg =~ ^[0-9]+$ ]] && ((pg > 1)); then
    kill -TERM -- "-$pg" 2> /dev/null || echo "test-lock: its process group $pg is gone already" >&2
    flock -w 10 9 && return 0
    kill -KILL -- "-$pg" 2> /dev/null || echo "test-lock: its process group $pg is gone already" >&2
  fi
  flock -w 10 9 && return 0
  echo "test-lock: the hung test run did not let go of the lock; see: cat $LOCK_FILE" >&2
  exit 1
}

# mark — writes `<state> <unix seconds>` whole into the wait mark $MARK: `waiting` before the wait in line, `held` once
# the lock is taken. A write that fails is told on one stderr line and never stops the run. Argument: the state.
mark() {
  local state="$1" tmp err
  [[ -n $MARK ]] || return 0
  tmp="$MARK.$$"
  if ! err=$({ printf '%s %s\n' "$state" "$(date +%s)" > "$tmp"; } 2>&1); then
    echo "test-lock: cannot write the wait mark $tmp: $err" >&2
    return 0
  fi
  if ! err=$(mv -f "$tmp" "$MARK" 2>&1); then
    echo "test-lock: cannot replace the wait mark $MARK: $err" >&2
    if ! err=$(rm -f "$tmp" 2>&1); then
      echo "test-lock: cannot remove the failed mark $tmp: $err" >&2
    fi
  fi
}

# rank — leading digit for a waiter's place name from $PRIORITY (0 merge, 1 member, empty ordinary; unknown warns)
rank() {
  case "$PRIORITY" in
    merge) printf '0' ;;
    member) printf '1' ;;
    '') ;;
    *) echo "test-lock: unknown TEST_LOCK_PRIORITY $PRIORITY: waiting at the ordinary place" >&2 ;;
  esac
}

# acquire — takes the lock in turn: at once when free and nobody waits; busy or someone waiting: refuses (exit 75), or
# with TEST_LOCK_WAIT takes a place in line and waits for its turn; the first in line stops a stale holder of its own
# PID namespace, and only reports a holder of another one
acquire() {
  local mine="" tmp_place first n taken reported=""
  if [[ -n $WAIT ]]; then
    mkdir -p "$QUEUE" || { echo "test-lock: cannot create $QUEUE" >&2; exit 1; }
    mine="$(rank)$(date +%s%N)-$(pid_namespace)-$$"
    # the place file's flock is what says this waiter is alive: the kernel drops it when this shell dies
    # created under a dot-name (the waiters' glob skips it), locked, then moved to its name: a caller never sees the
    # place unlocked, so it is never dropped as the place of a dead waiter
    tmp_place="$QUEUE/.$mine"
    exec 8>> "$tmp_place" || { echo "test-lock: cannot take a place in $QUEUE" >&2; exit 1; }
    flock -n 8 || { echo "test-lock: cannot hold the place $tmp_place" >&2; exit 1; }
    mv -f "$tmp_place" "$QUEUE/$mine" || { echo "test-lock: cannot name the place $QUEUE/$mine" >&2; exit 1; }
    mark waiting
  fi
  while :; do
    first=$(waiters | head -n 1)
    if [[ -z $first || $first == "$mine" ]]; then
      flock -n 9 && break
      take_over
      taken=$?
      ((taken == 0)) && break
      if ((taken == 2)); then
        # a hung holder in another PID namespace: it is reported and waited for, never signalled
        if [[ -z $WAIT ]]; then
          n=$(waiters | wc -l)
          printf '%s\n  holder: %s; it runs in PID namespace %s, not in this one: it is waited for, not stopped\n' \
            "$MESSAGE" "$(holder)" "$(holder_field pidns)" >&2
          if ((n > 0)); then
            printf '  %s waiting in line for it\n' "$n" >&2
          fi
          exit "$EXIT_BUSY"
        fi
        if [[ -z $reported ]]; then
          printf 'test-lock: %s; it runs in PID namespace %s, not in this one: waiting for it, not stopping it\n' \
            "$(holder)" "$(holder_field pidns)" >&2
          reported=1
        fi
      fi
    fi
    if [[ -z $WAIT ]]; then
      n=$(waiters | wc -l)
      printf '%s\n  holder: %s; taken for hung after %s min without CPU for %s s, or after %s min\n' \
        "$MESSAGE" "$(holder)" "$STALE_MIN" "$IDLE_SEC" "$MAX_MIN" >&2
      if ((n > 0)); then
        printf '  %s waiting in line for it\n' "$n" >&2
      fi
      exit "$EXIT_BUSY"
    fi
    if [[ $first == "$mine" ]]; then
      # a short wait: the holder's CPU is sampled again between two waits; re-check first in case a higher-priority
      # waiter moved ahead while we waited on flock
      if flock -w 5 9; then
        first=$(waiters | head -n 1)
        if [[ -z $first || $first == "$mine" ]]; then
          break
        fi
        flock -u 9 || { echo "test-lock: cannot release $LOCK_FILE" >&2; exit 1; }
        sleep 1
      fi
    else
      sleep 1
    fi
  done
  if [[ -n $mine ]]; then
    rm -f "$QUEUE/$mine"
    exec 8>&-
  fi
}

acquire
mark held
export TEST_LOCK_HELD=$$

# the command in its own process group: a hung run is stopped as a whole, the agent's shell around it is not. Job
# control leaves a background command the caller's stdin: from an interactive terminal, a test that read it would be
# stopped (SIGTTIN) and hang the run, so the tests read /dev/null. The command does not inherit the lock's descriptor:
# only this script holds the lock, so a process a test leaves behind in a group of its own cannot keep it
set -m
"$@" < /dev/null 9>&- &
child=$!
set +m
# the holder's fields, written whole: `pidns` names the PID namespace this holder runs in, so a caller
# in another one — the host, for a gate in the daemon's container — never signals the group named here
{
  printf 'label=%s\ndir=%s\npid=%s\npgid=%s\npidns=%s\nstart=%s\nstarted=%s\n' \
    "$label" "$PWD" "$$" "$child" "$(pid_namespace)" "$(date +%s)" "$(date -Is)"
} > "$LOCK_FILE"

# stop — an interrupted test run stops its commands: nothing of it keeps the lock
stop() {
  kill -TERM -- "-$child" 2> /dev/null || echo "test-lock: the test run had ended" >&2
  wait "$child" 2> /dev/null
  exit 143
}
trap stop INT TERM HUP

wait "$child"
