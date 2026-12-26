#!/usr/bin/env bash
# A stand-in for the `claude` CLI, run by the tests of the daemon's teams. Its configuration says what it does:
# the agent's `args` hold `--scenario LIST`, a comma-separated list of actions; the n-th run of the task takes the n-th
# action, and the last one stays for the runs after it. The slow actions let the other agents of a test finish first.
#
#   deepinfra-overload  as an opencode run on a DeepInfra model: the provider refuses it (an error record naming 429 and
#                   engine_overloaded), and the run fails without a STATUS line
#   done            ends with STATUS: DONE
#   opencode-verdict:V  as an OpenCode reviewer (its JSON records): ends with the line VERDICT: V, SUMMARY and STATUS: DONE
#   done:TEXT       ends with TEXT, a line break and STATUS: DONE
#   sleep           ends with STATUS: SLEEPING
#   gate-sleep      records `.fake-gate-asked-N` for the gate the test asks the daemon to run for this task, then ends
#                   with STATUS: SLEEPING before the gate is answered
#   plan-sleep:NAME  copies `$home/fake-plans/NAME.md` to `.agent/plan.md`, then ends with STATUS: SLEEPING
#   plan-done:NAME  copies `$home/fake-plans/NAME.md` to `.agent/plan.md`, then ends with STATUS: DONE
#   env-sleep:N1+N2  writes each variable N1, N2 and its value (`<unset>` for one the run does not have), one `NAME=value` line each,
#                   to the file `env-seen-AGENT.txt` of the home the configuration names (AGENT is the agent's name), then
#                   ends with STATUS: SLEEPING: what the environment of the run of that agent held
#   bus-sleep       reads its messages as the `--agent` its MCP configuration names, then ends with STATUS: SLEEPING
#   fail            ends with STATUS: FAILED
#   changed-session-fail  as a run whose CLI changed mid-task: reports a changed session identity and ends with
#                   STATUS: FAILED without calling a tool, as the first run of the changed CLI that cannot work
#   nostatus        ends without a STATUS line
#   serena-hold     reads forty-two files of code with `Read`, holds until `.fake-continue` exists, then ends with STATUS: DONE
#   questions       ends with STATUS: QUESTIONS and writes no questions file
#   share-answer:ID  writes the answer file of share ID (1.1#1 writes share-1.1-1.md) in the task directory, then ends with the
#                   line SHARE: ID and STATUS: SLEEPING
#   share-line:ID  ends with the line SHARE: ID and STATUS: SLEEPING, and writes no answer file
#   fail-first:TEXT  the first task of the home to run this action ends with STATUS: FAILED; every other one ends with
#                   TEXT, a line break and STATUS: DONE: of two reviewers, exactly one cannot work
#   fail-first-tool:TEXT  like fail-first, and the run that fails records a tool call (a streamed bus tool_use line)
#                   before it ends: of two reviewers, exactly one fails after real work, so nobody is retried for it
#   fail-tool       records a tool call (a streamed bus tool_use line) in every run, then ends with STATUS: FAILED:
#                   a declared failure after real work that a new session does not change
#   fail-tool-dirty  like fail-tool, and leaves the file draft.txt uncommitted; its second run waits for `.fake-continue`
#                   in the worktree first, so a test can stop the daemon while that run goes on
#   fail-tool-then-hold  like fail-tool; its second run records the same tool call, then waits for `.fake-continue` in the worktree
#                   (hidden like the fake's own files) instead of reporting FAILED, so that a test can stop a resumed run while it goes
#   fail-tool-committed-dirty  like fail-tool, after it committed a file (`work-N.txt`) and left draft.txt uncommitted: a
#                   member that fails with real work done, part of it on its branch and part of it not
#   fail-tool-committed  like fail-tool, after it committed a file (`work-N.txt`) and left nothing uncommitted: a member that
#                   fails with real work done, all of it on its branch
#   fail-tool-committed-dirty-named  like fail-tool-committed-dirty, with a committed file named after the task, so that the
#                   branches of two members merge without a conflict
#   integrate-after-changing-drafts  like `integrate`, after it appended a line to the draft.txt of every other worktree
#   take-gone-members-work  as the lead of a member that is gone: reads the text the harness gave it on the bus, takes the
#                   worktree it names, commits the files left uncommitted there as they are (no question to the human),
#                   merges the member's branch into its own, records the gate and ends with STATUS: DONE; it fails when the
#                   text does not name a worktree
#   security-verdict:V  as the security checker of a pull request: ends with the line SECURITY VERDICT: V and STATUS: DONE,
#                   and appends its run number to `security-runs.txt` of the home; as a reviewer (a review prompt) it approves
#   security-block-once  like security-verdict:V, but the first checker run of the home blocks with one finding and later
#                   checker runs pass; as a reviewer it approves
#   slowdone        waits a second, then ends with STATUS: DONE
#   slowfail        waits a second, then ends with STATUS: FAILED
#   gated           commits a file in the worktree, excludes its own `.fake-*` files from git, creates `.fake-committed-N` and waits
#                   for `.fake-gate-done-N` (N is the number of the run; the test creates it once the daemon ran the gate), then
#                   ends with STATUS: DONE: the gate that gates the commit is the daemon's own
#   integrate-step:STEP  integrates like `integrate`, and gives each merge the line `Step: STEP` of the plan's steps
#   integrate-gated  integrates like `integrate` and waits for the daemon's gate like `gated`
#   merge-base       as the lead of a merge conflict: waits until the test says the base moved (`.fake-base-ready`), merges
#                   `origin/main` into the branch and ends with STATUS: DONE
#   merge-base-other  like `merge-base`, and then commits a file of its own, `resolved.txt`, which the task does not allow
#   lead-gated      integrates like `integrate`, or commits a fix when the prompt is a fix pass; waits for the daemon's gate
#   late:TEXT       waits until the other reviewer of the pass has its verdict in `state.json`, then ends with TEXT and STATUS: DONE
#   inv-add:QUESTION  adds the investigation of QUESTION to the bus and ends with STATUS: SLEEPING
#   inv-add-mod:QUESTION  modifies src/lib.rs in the worktree, adds the investigation of QUESTION, and ends with STATUS: SLEEPING
#   hold-done:TEXT  waits until the file `fake-continue` exists in the home the configuration names, then ends with TEXT,
#                   a line break and STATUS: DONE: an investigator that is still at work while the test looks at the team
#   worker-investigation-integrate:NAME:QUESTION  integrates like `integrate`, asks for the workers of `ask-worker:NAME`, adds the
#                   investigation of QUESTION as `inv-add:QUESTION` does, and ends with STATUS: DONE: both are going when the round goes to review
#   work            commits a file in the worktree, records that the repository's gate passed at the new head (the file
#                   `gate.json` in the task's directory in the home the configuration names) and ends with STATUS: DONE
#   work-pushed     like `work`, and pushes the branch to origin itself before it ends
#   commit-clean    commits a file in the worktree, keeps its own `.fake-*` files out of git's sight, records no gate and
#                   ends with STATUS: DONE: the tree is clean and nobody ran the gate
#   break           like `commit-clean`, and what it commits is the file `gate-fails`, with which the gate of the tests'
#                   repository fails
#   mend            removes the file `gate-fails`, commits and ends with STATUS: DONE, without a gate
#   commit          commits a file in the worktree, records no gate and ends with STATUS: DONE: the gate that was recorded
#                   is of an older commit
#   ask-here        writes questions-1.md in this task's directory, including on a resumed assignment
#   ask-or-hold     asks like `ask-here` when the prompt says `Asks the human.`, and holds like `hold` for every other run
#   hold-hidden     like `hold`, after it hid its own `.fake-*` files from git and created `.fake-hidden`
#   work-or-hold    holds when the prompt says `Holds the agent`, otherwise does `work`
#   sleep-or-hold   holds when the prompt says `Holds the agent`, otherwise ends with STATUS: SLEEPING
#   ask             writes a questions file to the path the prompt names (the first `.../questions-N.md` in it) and ends
#                   with STATUS: QUESTIONS
#   script:NAME     runs the bash script `fake-scripts/NAME.sh` of the home the configuration names, in the worktree, then
#                   records the gate as `work` does and ends with STATUS: DONE: a test writes the script, which commits
#                   whatever the run is to have done
#   script-done:NAME  hides own `.fake-*` files, runs `fake-scripts/NAME.sh` in the worktree, and ends with STATUS: DONE
#                   without writing a fake `gate.json` (for scripts that run `agent gate` themselves)
#   script-nostatus:NAME  runs the script of `script:NAME`, and ends without a STATUS line, as a session that went bad after
#                   its work
#   script-failed-tool:NAME  runs the script of `script:NAME`, records a tool call as `fail-tool` does and ends with
#                   STATUS: FAILED: a declared failure after real work
#   work-stream:NAME  like `work`, and prints the lines of `fake-scripts/NAME.jsonl` (a stream of Claude Code's JSON, which a
#                   test writes, e.g. the usage of a model call) before it ends with STATUS: DONE
#   work-if-briefed:N1|N2|...  like `work`, when the prompt holds each needle N1, N2, ... (each a line of text the test names); else ends
#                   with STATUS: FAILED, so that a briefing without one of its parts cannot finish the item
#   nostatus-stream:NAME  like `stream:NAME`, and ends without a STATUS line
#   sleep-stream:NAME  like `stream:NAME`, and ends with STATUS: SLEEPING
#   ask-stream:NAME  like `ask-here` after the stream of `stream:NAME`: asks in questions-1.md, leaves the file `draft.txt`
#                   uncommitted, and ends with STATUS: QUESTIONS
#   leave-stream:NAME  like `stream:NAME`, and leaves the file `draft.txt` uncommitted in the worktree (hidden from the
#                   fake's own files) and ends with STATUS: DONE, so that a briefing of the next session can name the file
#   stream:NAME     prints the lines of the file `fake-scripts/NAME.jsonl` of the home the configuration names — events of Claude
#                   Code's stream JSON, which a test writes — and ends with STATUS: DONE: the steps the history is to record
#   fix-held:K      like `fix-work:K`, but first creates `.fake-started-N` and waits for the test to create `.fake-release-N` (N is
#                   the number of the run): a message can reach the agent while its run works
#   fix-reword-pushed  amends the commit the harness pushed with a new message only (same tree), commits once more on top,
#                   records the gate and ends with the findings answered (as `fix-work`) and STATUS: DONE
#   fix-reword-changed  like `fix-reword-pushed`, but the amend also adds a file, so the pushed commit's tree changes
#   held-write      re-publishes the record of the run's own prompt (`.fake-prompt-N`) through a held write window
#                   (`.fake-held-N` until the test creates `.fake-release-N`): a reader that reads the record while the
#                   window is open must see the whole record or no file, never a torn one
#   answer:K        ends with FINDING K: FIXED and STATUS: DONE, and changes nothing in the worktree
#   fix-explain     ends with `FINDING 1: EXPLAINED — <why>` and STATUS: DONE, and changes nothing in the worktree: a lead that
#                   corrects an answer of FIXED it could not commit
#   clean-sleep     hides own files and ends with STATUS: SLEEPING without changing the worktree
#   clean-done:TEXT hides own files and ends with TEXT and STATUS: DONE without changing the worktree
#   clean-held-done:TEXT does the same after the test creates .fake-release-N for this run
#   proposal-for:I:NAME  writes the proposal fake-proposals/NAME.json for item I and ends with `SPLIT: I` and
#                   STATUS: SLEEPING: a coordinator that proposes to split an item other than 1.1
#   split-line:L@S  ends with the line `SPLIT: L` and `STATUS: S` (and, for QUESTIONS, writes questions-1.md in this task's
#                   directory): a coordinator whose submission the harness may refuse, with the status it ends with
#   deaf-ACTION     does ACTION without reading its messages first, like an agent that ignores the wake-up text
#   checks-lead     what a coordinator does under the checks before a review: puts the question the prompt says the harness wrote
#                   (ends with STATUS: QUESTIONS and writes no file), ends at once when the prompt says the human answered, and
#                   otherwise integrates like `integrate`
#   checks-lead-answers  like `checks-lead`, and when the prompt says the round waits for the human's word, the run answers the
#                   questions itself: it streams a `Write` of the questions file the prompt names, puts `allow` into the file
#                   and marks it **ANSWERED**, then ends with STATUS: QUESTIONS
#   checks-lead-holds  like `checks-lead`, and when the prompt says the round waits for the human's word, the run holds until
#                   `.fake-continue` exists, writes nothing and ends with STATUS: QUESTIONS: the test saves the answer meanwhile
#   checks-lead-answers-holds  like `checks-lead-answers`, but after it saved the answers it holds until `.fake-continue`
#                   exists: the test works on the daemon while the run's write is recorded and the run is live
#   checks-lead-greps  like `checks-lead-holds`, and after `.fake-continue` appears it streams a `Bash` tool_use that
#                   greps the questions file and ends with STATUS: QUESTIONS
#   answer-path:RELPATH  waits for .fake-continue, streams a Write for RELPATH under the home, waits for .fake-write, writes
#                   `**Verdict:** a` + **ANSWERED** into it, and sleeps
#   answer-other-questions-held  waits for `.fake-continue`, streams a `Write` for every unanswered questions-<digits>.md
#                   of another task, waits for `.fake-write`, answers it `a` with **ANSWERED**, and ends STATUS: SLEEPING
#   ask-answered    writes questions-1.md in this task's directory with its own verdict and the marker **ANSWERED**, as an agent
#                   that answers its own questions does, and ends with STATUS: QUESTIONS
#   return:M:TEXT   as a lead that sends the work of its member M back: tells M TEXT on the bus (TEXT has no quotes), then ends
#                   with the line `RETURNED: 1.1` and STATUS: SLEEPING
#   return-silent   as a lead that sends the work back with the line `RETURNED: 1.1` and no message to the member
#   say:M:TEXT      as a lead that only answers its member M: tells M TEXT on the bus and ends with STATUS: SLEEPING, with no
#                   RETURNED line
#   exclude:M       as a coordinator that excludes its member M on the bus (team_exclude), then ends with STATUS: SLEEPING
#   report-excluded as a member that reports STATUS: EXCLUDED at once, without any bus call
#   held-excluded  as a member that reports STATUS: EXCLUDED after the test creates .fake-release-1 in its worktree
#   ready-excluded as held-excluded, and creates .fake-ready-N first, after its bus calls, so a test can change the bus
#                   knowing that the run makes no more
#   integrate       merges every other local branch of the form agents/*/task-*-N.N into the worktree's branch, records
#                   the gate as `work` does and ends with STATUS: DONE
#
# Like an agent that does what its prompt says, every run of a team's task first reads its messages through the
# agentbus MCP server (`read_messages` moves the agent's cursor past them; without it the bus would wake the agent again
# and again for the message of the team's creation). The configuration gives the way there: `--as NAME`, `--bus-bin
# PATH`, `--bus-dir DIR` and `--home DIR`; the team and the task come from the prompt.
#
# Every run counts itself in `.fake-runs` and keeps the prompt it was given in `.fake-prompt-N`, in its working
# directory (the task's worktree), and the line `N <session> <branch>` in `.fake-log`, with the branch the worktree has
# out. A committed script, never written by a test, so that no test races an `exec` of a file that is still open.
set -eu

# Writes the values, one a line, into the file whole: staged in a same-directory temporary and renamed over the file,
# so a reader that looks at the record while the run is still writing it sees the whole record or no file, never a
# torn one.
whole() {
  local file temporary
  file=$1
  shift
  temporary=$(mktemp "$file.XXXXXXXXXX")
  {
    if [[ ${held_record:-} == "$file" ]]; then
      : > ".fake-held-$n"
      for _ in $(seq 1 3600); do
        [[ -f ".fake-release-$n" ]] && break
        sleep 0.05
      done
      [[ -f ".fake-release-$n" ]] || { echo "the test never released run $n" >&2; exit 65; }
    fi
    printf '%s\n' "$@"
  } > "$temporary"
  mv -- "$temporary" "$file"
}

scenario=""
session=""
name=""
bus_bin=""
bus_dir=""
home=""
mcp_config=""
args=("$@")
while (($#)); do
  case $1 in
    --scenario) scenario=$2; shift ;;
    --as) name=$2; shift ;;
    --bus-bin) bus_bin=$2; shift ;;
    --bus-dir) bus_dir=$2; shift ;;
    --home) home=$2; shift ;;
    --mcp-config) mcp_config=$2; shift ;;
    --session-id | --resume) session=$2; shift ;;
  esac
  shift
done
prompt=${args[${#args[@]}-1]}

n=1
if [[ -f .fake-runs ]]; then n=$(( $(< .fake-runs) + 1 )); fi
whole .fake-runs "$n"
# Args first, prompt last: the rig's prompt() waits on the prompt file, so a reader that waits on the prompt must see
# the whole record of the same run's arguments already — not a window in which the prompt exists and the args do not.
whole ".fake-args-$n" "${args[@]}"
whole ".fake-prompt-$n" "$prompt"
branch=$(git rev-parse --abbrev-ref HEAD 2>&1) || branch="git failed: $branch"
echo "$n $session $branch" >> .fake-log

# Keep evidence used after a merged round removes its worktrees.
records_dir="$(git rev-parse --git-common-dir)/fake-records/$(basename "$PWD")"
mkdir -p "$records_dir"
whole "$records_dir/.fake-runs" "$n"
whole "$records_dir/.fake-prompt-$n" "$prompt"

IFS=, read -r -a actions <<< "$scenario"
action=${actions[$((n - 1))]:-${actions[${#actions[@]}-1]}}
# Busy-exclusion scenarios choose existing actions so their behavior stays consistent with the original fixtures.
if [[ $action == work-or-hold ]]; then
  if grep -q 'Holds the agent' <<< "$prompt"; then action=hold; else action=work; fi
fi
if [[ $action == ask-or-hold ]]; then
  if grep -q 'Asks the human' <<< "$prompt"; then action=ask-here; else action=hold; fi
fi
if [[ $action == sleep-or-hold ]]; then
  if grep -q 'Holds the agent' <<< "$prompt"; then action=hold; else action=sleep; fi
fi

init() {
  printf '{"type":"system","subtype":"init","session_id":"%s","model":"fake-model"}\n' "$session"
}

# result TEXT — TEXT is JSON text: `\n` is a line break.
result() {
  printf '{"type":"result","subtype":"success","is_error":false,"result":"%s","session_id":"%s"}\n' "$1" "$session"
}

# Reads the messages of the agent: what a well-behaved agent of a team does first.
read_messages() {
  local team task
  [[ $deaf == true ]] && return 0
  team=$(grep -o 'team-[0-9]\{8\}-[0-9]\{6\}-[a-z0-9]\{4\}' <<< "$prompt" | head -n 1)
  task=$(grep -o 'task-[0-9]\{8\}-[0-9]\{6\}-[a-z0-9]\{4\}' <<< "$prompt" | head -n 1)
  [[ -n $bus_bin && -n $team ]] || return 0
  echo '{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"read_messages","arguments":{}}}' |
    "$bus_bin" serve --agent "$name" --task "$task" --team "$team" --dir "$bus_dir" --home "$home" > /dev/null
}

# Tells the agent $1 on the bus of the team, as the agent of this run: `send_message` through the agentbus MCP server.
send_to() {
  local team task
  team=$(grep -o 'team-[0-9]\{8\}-[0-9]\{6\}-[a-z0-9]\{4\}' <<< "$prompt" | head -n 1)
  task=$(grep -o 'task-[0-9]\{8\}-[0-9]\{6\}-[a-z0-9]\{4\}' <<< "$prompt" | head -n 1)
  printf '{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"send_message","arguments":{"to":"%s","text":"%s"}}}\n' "$1" "$2" |
    "$bus_bin" serve --agent "$name" --task "$task" --team "$team" --dir "$bus_dir" --home "$home" > /dev/null
}

# Excludes the member NAME from the team on the bus, as the coordinator does with team_exclude.
exclude_member() {
  local team task
  team=$(grep -o 'team-[0-9]\{8\}-[0-9]\{6\}-[a-z0-9]\{4\}' <<< "$prompt" | head -n 1)
  task=$(grep -o 'task-[0-9]\{8\}-[0-9]\{6\}-[a-z0-9]\{4\}' <<< "$prompt" | head -n 1)
  printf '{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"team_exclude","arguments":{"agent":"%s","reason":"excluded by the test"}}}\n' "$1" |
    "$bus_bin" serve --agent "$name" --task "$task" --team "$team" --dir "$bus_dir" --home "$home" > /dev/null
}

# Arguments that give git an identity and no signing: the harness sets neither in the environment of a run.
GIT_FIXTURE=(-c user.name=Fake -c user.email=fake@example.com -c commit.gpgsign=false)

# Commits a new file in the worktree: what a run of an agent that did its item leaves.
commit_work() {
  echo "run $n of $name" > "work-$n.txt"
  git add "work-$n.txt"
  git "${GIT_FIXTURE[@]}" commit -q -m "Work of run $n of $name"
}

# Keeps the stand-in's own files out of git's sight, so that a gate the daemon runs sees a clean tree.
hide_own_files() {
  local exclude
  exclude=$(git rev-parse --git-path info/exclude)
  grep -qxF '.fake-*' "$exclude" 2> /dev/null || printf '%s\n' '.fake-*' >> "$exclude"
}

# Records that the repository's gate passed on a clean tree at the head, where the daemon looks for it: the task is the
# name of the worktree's directory.
record_gate() {
  local task head dir temporary
  task=$(basename "$PWD")
  head=$(git rev-parse HEAD)
  dir="$home/records/$task"
  mkdir -p "$dir"
  temporary=$(mktemp "$dir/.gate.XXXXXXXXXX")
  printf '{"tree":"clean","result":{"head":"%s","finished_at":"2026-11-13T10:00:00Z","outcome":{"kind":"passed"},"log":"%s/gate-1.log"}}\n' \
    "$head" "$home/tasks/$task" > "$temporary"
  mv -- "$temporary" "$dir/gate.json"
}

# Keeps the stand-in's own files out of git's sight, says that the run has committed and waits for the test to say that the
# daemon ran the gate (`.fake-committed-N`, then `.fake-gate-done-N`).
wait_for_gate() {
  printf '%s\n' '.fake-*' >> "$(git rev-parse --git-path info/exclude)"
  mkfifo ".fake-gate-done-$n"
  : > ".fake-committed-$n"
  read -r -t 30 _ < ".fake-gate-done-$n"
  rm -f ".fake-gate-done-$n"
}

# Waits until the other reviewer of this review pass (`n`-th run of the reviewer task, so `2 * n - 1` submitted verdicts in
# `state.json`) has had its verdict recorded by the daemon.
wait_for_peer_review() {
  local submitted fifo pid
  fifo="$home/.fake-peer-wait-$$"
  mkfifo "$fifo"
  tail -F -n +1 "$home/state.json" > "$fifo" 2>&1 &
  pid=$!
  while IFS= read -r _; do
    if [[ -f "$home/state.json" ]]; then
      # `grep -c` exits with 1 when no review is submitted yet.
      submitted=$(grep -c '"submitted"' "$home/state.json" || test $? -eq 1)
      (( submitted >= 2 * n - 1 )) && break
    fi
  done < "$fifo"
  kill "$pid" || test $? -eq 1
  wait "$pid" || test $? -gt 128
  rm -f "$fifo"
}

# Calls `delegate` once for every line of `$home/fake-requests/$1.jsonl` (the arguments of one call, as JSON) through
# the agentbus server of the run's MCP configuration (`--mcp-config`, the file the daemon wrote), after copying
# `$home/fake-plans/$1.md`, when there is one, to the plan of the worktree. Each answer is a line of `.fake-delegate-N`.
ask_worker() {
  local command line
  local -a bus_args
  if [[ -f $home/fake-plans/$1.md ]]; then
    mkdir -p .agent
    cp "$home/fake-plans/$1.md" .agent/plan.md
  fi
  command=$(sed -n '/"agentbus": {/,/]/s/^ *"command": "\(.*\)",$/\1/p' "$mcp_config")
  mapfile -t bus_args < <(sed -n '/"agentbus": {/,/]/p' "$mcp_config" | sed -n '/"args": \[/,/]/s/^ *"\(.*\)",\{0,1\}$/\1/p')
  : > ".fake-delegate-$n"
  while IFS= read -r line; do
    printf '{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"delegate","arguments":%s}}\n' "$line" |
      "$command" "${bus_args[@]}" >> ".fake-delegate-$n"
  done < "$home/fake-requests/$1.jsonl"
}

# Asks for workers as `ask_worker` does, from a bus server started without the plan and the command that checks a
# request against it: the daemon of a unit test has no `agent` to run that check. $1: the name of the requests file.
ask_worker_unplanned() {
  local command line index
  local -a bus_args kept
  command=$(sed -n '/"agentbus": {/,/]/s/^ *"command": "\(.*\)",$/\1/p' "$mcp_config")
  mapfile -t bus_args < <(sed -n '/"agentbus": {/,/]/p' "$mcp_config" | sed -n '/"args": \[/,/]/s/^ *"\(.*\)",\{0,1\}$/\1/p')
  kept=()
  for ((index = 0; index < ${#bus_args[@]}; index++)); do
    if [[ ${bus_args[index]} == --plan || ${bus_args[index]} == --agent-cmd ]]; then
      index=$((index + 1))
    else
      kept+=("${bus_args[index]}")
    fi
  done
  : > ".fake-delegate-$n"
  while IFS= read -r line; do
    printf '{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"delegate","arguments":%s}}\n' "$line" |
      "$command" "${kept[@]}" >> ".fake-delegate-$n"
  done < "$home/fake-requests/$1.jsonl"
}

deaf=false
if [[ $action == deaf-* ]]; then
  deaf=true
  action=${action#deaf-}
fi
# A run that holds without naming a session: the daemon stops it before the CLI starts.
if [[ $action == hold-unnamed ]]; then
  while [[ ! -f .fake-continue ]]; do
    sleep 0.05
  done
  exit 0
fi
init
read_messages
# Conflict investigations start in a new task, so choose their answer by role rather than run number.
if [[ $action == conflict-investigator:* ]]; then
  if [[ $prompt == *'# Investigate the conflict for item '* ]]; then
    action=${action#conflict-investigator:}
  else
    action='verify:VERDICT: APPROVE\nSUMMARY: fine'
  fi
fi
case $action in
  inv-conflict)
    while [[ ! -f .fake-conflict-ready ]]; do
      sleep 0.05
    done
    team=$(grep -o 'team-[0-9]\{8\}-[0-9]\{6\}-[a-z0-9]\{4\}' .fake-prompt-1 | head -n 1)
    task=$(basename "$PWD")
    branch=$(git symbolic-ref --short HEAD)
    printf '%s\n' '{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"request_investigation","arguments":{"kind":"conflict","item":"1.1","question":"Resolve this merge conflict"}}}' |
      "$bus_bin" serve --agent "$name" --task "$task" --team "$team" --dir "$bus_dir" --home "$home" --repo example --branch "$branch" --worktree "$PWD" > .fake-conflict-reply
    result 'Asked conflict.\nSTATUS: SLEEPING'
    ;;
  inv-split)
    team=$(grep -o 'team-[0-9]\{8\}-[0-9]\{6\}-[a-z0-9]\{4\}' <<< "$prompt" | head -n 1)
    task=$(basename "$PWD")
    branch=$(git symbolic-ref --short HEAD)
    printf '%s\n' '{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"request_investigation","arguments":{"kind":"split","item":"1.1","question":"Propose a complete split"}}}' |
      "$bus_bin" serve --agent "$name" --task "$task" --team "$team" --dir "$bus_dir" --home "$home" --repo example --branch "$branch" --worktree "$PWD" > .fake-split-reply
    result 'Asked split.\nSTATUS: SLEEPING'
    ;;
  inv-add:*)
    branch=$(git symbolic-ref --short HEAD)
    "$bus_bin" inv-add --dir "$bus_dir" --from-agent "$name" --from-task "$(basename "$PWD")" --repo example --branch "$branch" --tasks-dir "$home/tasks" --question "${action#inv-add:}" --kind "" > /dev/null
    result 'Asked investigation.\nSTATUS: SLEEPING'
    ;;
  inv-add-mod:*)
    echo "modified" >> src/lib.rs
    branch=$(git symbolic-ref --short HEAD)
    "$bus_bin" inv-add --dir "$bus_dir" --from-agent "$name" --from-task "$(basename "$PWD")" --repo example --branch "$branch" --tasks-dir "$home/tasks" --question "${action#inv-add-mod:}" --kind "" > /dev/null
    result 'Asked investigation.\nSTATUS: SLEEPING'
    ;;
  inv-review-hold)
    # Complete a held review with a verdict before accepting an investigation.
    while [[ ! -f .fake-continue ]]; do
      sleep 0.05
    done
    head=$(git rev-parse HEAD)
    result "VERDICT: APPROVE\nSUMMARY: commit \`$head\`\nSTATUS: DONE"
    ;;
  inv-retry:*)
    # Only the first investigator fails; its replacement supplies a complete answer.
    if mkdir "$home/.fake-investigation-attempt"; then
      case ${action#inv-retry:} in
        failed) result 'Private résumé\nSTATUS: FAILED' ;;
        sleeping) result 'Private résumé\nSTATUS: SLEEPING' ;;
        nostatus) result 'Private résumé' ;;
        quota) printf '%s\n' 'quota exhausted' >&2; exit 1 ;;
        rate) printf '%s\n' 'rate limit exceeded' >&2; exit 1 ;;
        turn) printf '{"type":"result","subtype":"error_max_turns","is_error":true,"session_id":"%s"}\n' "$session" ;;
        hung) while :; do sleep 1; done ;;
        *) exit 64 ;;
      esac
    else
      result 'Complete commands\nSTATUS: DONE'
    fi
    ;;
  inv-retry-notes)
    # Only the first investigator fails, after it left a note in its worktree; its replacement supplies a complete answer.
    if mkdir "$home/.fake-investigation-notes"; then
      printf 'what the first investigator found\n' > notes.md
      result 'Private résumé\nSTATUS: FAILED'
    else
      result 'Complete commands\nSTATUS: DONE'
    fi
    ;;
  inv-fail) result 'Private résumé\nSTATUS: FAILED' ;;
  inv-done:*) result "${action#inv-done:}"'\nSTATUS: DONE' ;;
  hold-done:*)
    # Answers like `inv-done:TEXT`, once the test created `fake-continue` in the home.
    while [[ ! -f "$home/fake-continue" ]]; do
      sleep 0.05
    done
    result "${action#hold-done:}"'\nSTATUS: DONE'
    ;;
  opencode-startup)
    # OpenCode's first launch after the configuration switch fails without tools; the next session works.
    if [[ $n == 2 ]]; then status=FAILED; else status=SLEEPING; fi
    printf '{"type":"text","sessionID":"ses_fixture_%s","part":{"type":"text","text":"STATUS: %s"}}\n' "$n" "$status"
    ;;
  opencode-declared:*)
    fake_script="$home/fake-scripts/${action#opencode-declared:}.sh"
    [[ -f "$fake_script" ]] || { echo "script $fake_script does not exist" >&2; exit 64; }
    bash "$fake_script"
    printf '{"type":"text","sessionID":"ses_fixture_%s","part":{"type":"text","text":"STATUS: FAILED"}}\n' "$n"
    ;;
  opencode-script:*)
    fake_script="$home/fake-scripts/${action#opencode-script:}.sh"
    [[ -f "$fake_script" ]] || { echo "script $fake_script does not exist" >&2; exit 64; }
    bash "$fake_script"
    record_gate
    printf '{"type":"text","sessionID":"ses_fixture_%s","part":{"type":"text","text":"STATUS: DONE"}}\n' "$n"
    ;;
  opencode-sleep)
    printf '{"type":"text","sessionID":"ses_fixture_%s","part":{"type":"text","text":"STATUS: SLEEPING"}}\n' "$n"
    ;;
  opencode-hold)
    while [[ ! -f .fake-continue ]]; do
      sleep 0.05
    done
    printf '{"type":"text","sessionID":"ses_fixture_%s","part":{"type":"text","text":"STATUS: SLEEPING"}}\n' "$n"
    ;;
  opencode-done)
    printf '{"type":"text","sessionID":"ses_fixture_%s","part":{"type":"text","text":"STATUS: DONE"}}\n' "$n"
    ;;
  opencode-done:*)
    # As an OpenCode pool worker: its report is the text the action names, then STATUS: DONE.
    printf '{"type":"text","sessionID":"ses_fixture_%s","part":{"type":"text","text":"%s\\nSTATUS: DONE"}}\n' "$n" "${action#opencode-done:}"
    ;;
  deepinfra-overload)
    # The provider of the DeepInfra model refuses the request: the error record of the stream, then the run fails.
    printf '%s\n' '{"type":"error","timestamp":1793851468252,"sessionID":"ses_fixture_'"$n"'","error":{"type":"provider.rate-limit","message":"Model busy, retry later","status":429,"response":{"body":"{\"error\":{\"message\":\"Model busy, retry later\",\"type\":\"invalid_request_error\",\"param\":null,\"code\":\"engine_overloaded\"}}"}}}'
    exit 1
    ;;
  opencode-verdict:*)
    # As an OpenCode reviewer: its report is the verdict the action names, then STATUS: DONE (the `\\n` is a JSON line break).
    printf '{"type":"text","sessionID":"ses_fixture_%s","part":{"type":"text","text":"VERDICT: %s\\nSUMMARY: fine\\nSTATUS: DONE"}}\n' "$n" "${action#opencode-verdict:}"
    ;;
  proposal-for:*)
    spec=${action#proposal-for:}
    task=$(grep -o 'task-[0-9]\{8\}-[0-9]\{6\}-[a-z0-9]\{4\}' <<< "$prompt" | head -n 1)
    cp "$home/fake-proposals/${spec#*:}.json" "$home/tasks/$task/split-proposal-${spec%%:*}.json"
    result "SPLIT: ${spec%%:*}\nSTATUS: SLEEPING"
    ;;
  proposal:*)
    task=$(grep -o 'task-[0-9]\{8\}-[0-9]\{6\}-[a-z0-9]\{4\}' <<< "$prompt" | head -n 1)
    cp "$home/fake-proposals/${action#proposal:}.json" "$home/tasks/$task/split-proposal-1.1.json"
    result 'SPLIT: 1.1\nSTATUS: SLEEPING'
    ;;
  held-review)
    # A test releases each report explicitly, without depending on which reviewer finishes first.
    mkfifo ".fake-review-result-$n"
    : > ".fake-review-ready-$n"
    IFS= read -r -t 30 report < ".fake-review-result-$n"
    rm ".fake-review-result-$n"
    result "$report\nSTATUS: DONE"
    ;;
  turn-limit-quota)
    printf '%s\n' 'quota exhausted' >&2
    printf '{"type":"result","subtype":"error_max_turns","is_error":true,"session_id":"%s"}\n' "$session"
    ;;
  findings-quota)
    # A reviewer that writes two findings to the file its prompt names, and is then refused by its provider.
    findings=$(grep -o '`[^`]*review-pr[0-9]*-pass[0-9]*-findings\.md`' ".fake-prompt-$n" | head -n 1 | tr -d '`')
    printf '%s\n' '1. [MAJOR] ERR-3 a.rs:4 — a panic' '2. [MINOR] DOC-1 b.rs:9 — no docs' >> "$findings"
    printf '%s\n' 'quota exhausted' >&2
    printf '{"type":"result","subtype":"error_max_turns","is_error":true,"session_id":"%s"}\n' "$session"
    ;;
  turn-limit)
    printf '{"type":"result","subtype":"error_max_turns","is_error":true,"session_id":"%s"}\n' "$session"
    ;;
  done) result 'Finished the work.\nSTATUS: DONE' ;;
  security-verdict:*)
    # As the security checker of a pull request: its report is the verdict the action names, then STATUS: DONE. Each run
    # appends its number to `security-runs.txt` of the home, so that a test can tell whether a checker ran at all. An
    # investigator that is also a reviewer of the pass gets a review prompt, which it answers as an approving reviewer.
    if [[ $prompt == *"SECURITY VERDICT"* ]]; then
      printf '%s\n' "$n" >> "$home/security-runs.txt"
      result "SECURITY VERDICT: ${action#*:}\nSTATUS: DONE"
    else
      head=$(git rev-parse HEAD)
      result "VERDICT: APPROVE\nSUMMARY: commit \`$head\`\nSTATUS: DONE"
    fi
    ;;
  security-block-once)
    # As a security checker, the first checker run of the home blocks with one finding; every later checker run passes.
    # A reviewer prompt gets an approving verdict, and a verification prompt resolves every open finding.
    if [[ $prompt == *"SECURITY VERDICT"* ]]; then
      printf '%s\n' "$n" >> "$home/security-runs.txt"
      if mkdir "$home/.fake-security-blocked" 2> /dev/null; then
        result "SECURITY VERDICT: BLOCK\n\nFINDING S1 [T2] crates/agent/src/x.rs:12\nthe token is logged\n\nSTATUS: DONE"
      else
        result "SECURITY VERDICT: PASS\nSTATUS: DONE"
      fi
    elif [[ $prompt == *'# OPEN FINDINGS TO VERIFY'* ]]; then
      answers=$(awk '/^# OPEN FINDINGS TO VERIFY/ {open=1} open && /^[0-9]+\. \[/{sub(/\./, "", $1); printf "FINDING %s: RESOLVED — café regression checked\\n", $1}' <<< "$prompt")
      result "VERDICT: APPROVE\n$answers\nSTATUS: DONE"
    else
      head=$(git rev-parse HEAD)
      result "VERDICT: APPROVE\nSUMMARY: commit \`$head\`\nSTATUS: DONE"
    fi
    ;;
  review-commit:*|late-commit:*)
    # These new actions quote the commit actually checked out by the reviewer.
    if [[ $action == late-commit:* ]]; then
      wait_for_peer_review
    fi
    head=$(git rev-parse HEAD)
    result "VERDICT: ${action#*:}\nSUMMARY: commit \`$head\`\nSTATUS: DONE"
    ;;
  structured-commit-once)
    # The first investigator run of the home requests changes; every later review, including the verification of a fix
    # pass, approves and still answers the structured findings protocol.
    head=$(git rev-parse HEAD)
    verdict=APPROVE
    if mkdir "$home/structured-request-once" 2>/dev/null; then verdict=REQUEST_CHANGES; fi
    report="VERDICT: $verdict\nSUMMARY: commit \`$head\`"
    verifying=false
    while IFS= read -r line; do
      if [[ $line == '# OPEN FINDINGS TO VERIFY' ]]; then verifying=true; fi
      if [[ $verifying == true && $line =~ ^([0-9]+)\.\ \[ ]]; then
        report+="\nFINDING ${BASH_REMATCH[1]}: RESOLVED"
      fi
    done <<< "$prompt"
    if [[ $verdict == REQUEST_CHANGES ]]; then
      report+='\nFINDINGS\n1. [MAJOR] TDD-2 work-1.txt:1 — the case is untested → add coverage\n   CHECK: read work-1.txt'
    fi
    result "$report"'\nSTATUS: DONE'
    ;;
  structured-commit:*|late-structured-commit:*)
    # Commit-link scenarios also answer the structured findings protocol.
    if [[ $action == late-structured-commit:* ]]; then
      wait_for_peer_review
    fi
    head=$(git rev-parse HEAD)
    verdict=${action#*:}
    report="VERDICT: $verdict\nSUMMARY: commit \`$head\`"
    verifying=false
    while IFS= read -r line; do
      if [[ $line == '# OPEN FINDINGS TO VERIFY' ]]; then verifying=true; fi
      if [[ $verifying == true && $line =~ ^([0-9]+)\.\ \[ ]]; then
        report+="\nFINDING ${BASH_REMATCH[1]}: RESOLVED"
      fi
    done <<< "$prompt"
    if [[ $verdict == REQUEST_CHANGES ]]; then
      report+='\nFINDINGS\n1. [MAJOR] TDD-2 work-1.txt:1 — the case is untested → add coverage\n   CHECK: read work-1.txt'
    fi
    result "$report"'\nSTATUS: DONE'
    ;;
  opinion-retry:*)
    if [[ $prompt == *'# SECOND OPINION REQUEST'* || $prompt == *'# CORRECT YOUR SECOND OPINION'* ]]; then
      if [[ $prompt == *'# SECOND OPINION REQUEST'* ]]; then
        number=$(awk '/^[0-9]+\. \[/{sub(/\./, "", $1); print $1; exit}' <<< "$prompt")
        printf '%s' "$number" > .opinion-number
      else
        number=$(cat .opinion-number)
      fi
      marker="$home/opinion-first-$number"
      if mkdir "$marker"; then printf '%s' "$PWD" > "$marker/owner"; fi
      owner=$(cat "$marker/owner")
      if [[ $owner == "$PWD" ]]; then
        case ${action#opinion-retry:} in
          RATE)
            printf '%s\n' 'Rate limit reached for requests' >&2
            printf '{"type":"result","subtype":"error","is_error":true,"session_id":"%s"}\n' "$session"
            exit 1
            ;;
          FAILED) result 'Cannot inspect commit.\nSTATUS: FAILED' ;;
          EMPTY) result 'Cannot inspect commit.' ;;
          INVALID) result 'No opinion line.\nSTATUS: DONE' ;;
        esac
      else
        result 'OPINION: NOT CONFIRMED\nRead café path; replacement established it is unreachable.\nSTATUS: DONE'
      fi
    else
      result 'VERDICT: REQUEST_CHANGES\nFINDINGS\n1. [BLOCKER] COR src/lib.rs:7 — café defect → fix it\n   CHECK: read src/lib.rs:7\nSTATUS: DONE'
    fi
    ;;
  opinion-failure:*)
    if [[ $prompt == *'# SECOND OPINION REQUEST'* || $prompt == *'# CORRECT YOUR SECOND OPINION'* ]]; then
      case ${action#opinion-failure:} in
        FAILED) result 'Cannot inspect commit.\nSTATUS: FAILED' ;;
        EMPTY) result 'Cannot inspect commit.' ;;
        INVALID) result 'No opinion line.\nSTATUS: DONE' ;;
        HOLD) while :; do sleep 0.02; done ;;
      esac
    else
      result 'VERDICT: REQUEST_CHANGES\nFINDINGS\n1. [BLOCKER] COR src/lib.rs:7 — café defect → fix it\n   CHECK: read src/lib.rs:7\nSTATUS: DONE'
    fi
    ;;
  opinion-fix-pushed)
    commit_work
    record_gate
    git "${GIT_FIXTURE[@]}" push -q origin HEAD
    result 'FINDING 1: FIXED\nFINDING 2: FIXED\nSTATUS: DONE'
    ;;
  opinion-release)
    if [[ $prompt == *'# SECOND OPINION REQUEST'* ]]; then
      while [[ ! -f $home/opinion-release ]]; do sleep 0.02; done
      result 'OPINION: NOT CONFIRMED\nRead src/lib.rs:7; café path is unreachable.\nSTATUS: DONE'
    else
      result 'VERDICT: REQUEST_CHANGES\nFINDINGS\n1. [BLOCKER] COR src/lib.rs:7 — café defect → fix it\n   CHECK: read src/lib.rs:7\nSTATUS: DONE'
    fi
    ;;
  opinion-probe:*)
    if [[ $prompt == *'# SECOND OPINION REQUEST'* || $prompt == *'# CORRECT YOUR SECOND OPINION'* ]]; then
      outcome=${action#opinion-probe:}
      if [[ $outcome == BAD ]]; then
        if [[ ! -f .opinion-corrected ]]; then
          touch .opinion-corrected
          result 'Read src/lib.rs:7; no defect.\nSTATUS: DONE'
        else
          result 'OPINION: NOT CONFIRMED\nRead src/lib.rs:7; café path is unreachable.\nSTATUS: DONE'
        fi
      else
        result "OPINION: $outcome\nRead src/lib.rs:7; café path examined.\nSTATUS: DONE"
      fi
    elif [[ $prompt == *'# OPEN FINDINGS TO VERIFY'* ]]; then
      answers=$(awk '/^# OPEN FINDINGS TO VERIFY/ {open=1} open && /^[0-9]+\. \[/{sub(/\./, "", $1); printf "FINDING %s: RESOLVED\\n", $1}' <<< "$prompt")
      result "VERDICT: APPROVE\n$answers\nSTATUS: DONE"
    else
      result 'VERDICT: REQUEST_CHANGES\nFINDINGS\n1. [BLOCKER] COR src/lib.rs:7 — café defect → fix it\n   CHECK: read src/lib.rs:7\nSTATUS: DONE'
    fi
    ;;
  opinion-probe-hold-verify:*)
    # Like opinion-probe, but the verification of the open findings waits until the test writes verify-release, so
    # the round stays open while the opinions are reported.
    if [[ $prompt == *'# SECOND OPINION REQUEST'* || $prompt == *'# CORRECT YOUR SECOND OPINION'* ]]; then
      outcome=${action#opinion-probe-hold-verify:}
      if [[ $outcome == BAD ]]; then
        if [[ ! -f .opinion-corrected ]]; then
          touch .opinion-corrected
          result 'Read src/lib.rs:7; no defect.\nSTATUS: DONE'
        else
          result 'OPINION: NOT CONFIRMED\nRead src/lib.rs:7; café path is unreachable.\nSTATUS: DONE'
        fi
      else
        result "OPINION: $outcome\nRead src/lib.rs:7; café path examined.\nSTATUS: DONE"
      fi
    elif [[ $prompt == *'# OPEN FINDINGS TO VERIFY'* ]]; then
      while [[ ! -f $home/verify-release ]]; do sleep 0.02; done
      answers=$(awk '/^# OPEN FINDINGS TO VERIFY/ {open=1} open && /^[0-9]+\. \[/{sub(/\./, "", $1); printf "FINDING %s: RESOLVED\\n", $1}' <<< "$prompt")
      result "VERDICT: APPROVE\n$answers\nSTATUS: DONE"
    else
      result 'VERDICT: REQUEST_CHANGES\nFINDINGS\n1. [BLOCKER] COR src/lib.rs:7 — café defect → fix it\n   CHECK: read src/lib.rs:7\nSTATUS: DONE'
    fi
    ;;
  opinion-mixed)
    result 'FINDING 1: FIXED\nFINDING 2: SECOND OPINION — café path is unreachable\nSTATUS: DONE'
    ;;
  opinion-ask|opinion-ask-changed)
    if [[ $action == opinion-ask-changed ]]; then commit_work; record_gate; fi
    answers=$(awk '/^### Review by / {exit} /^[0-9]+\. \[(BLOCKER|MAJOR)\]/ {sub(/\./, "", $1); printf "FINDING %s: SECOND OPINION — café path is unreachable\\n", $1}' <<< "$prompt")
    result "$answers"'STATUS: DONE'
    ;;
  rotating-verify)
    # Each verification resolves the supplied findings and adds a regression in pass two.
    answers=''
    verifying=false
    while IFS= read -r line; do
      if [[ $line == '# OPEN FINDINGS TO VERIFY' ]]; then verifying=true; fi
      if [[ $verifying == true && $line =~ ^([0-9]+)\.\ \[ ]]; then
        answers+="FINDING ${BASH_REMATCH[1]}: RESOLVED\n"
      fi
    done <<< "$prompt"
    if [[ $prompt == *'pass 3'* ]]; then
      result "VERDICT: APPROVE\n$answers\nSUMMARY: verified\nSTATUS: DONE"
    else
      result "VERDICT: REQUEST_CHANGES\n$answers\nFINDINGS\n1. [MAJOR] TDD-2 src/lib.rs:7 — missing regression → add it\n   CHECK: read src/lib.rs:7\nSTATUS: DONE"
    fi
    ;;
  held-verify:*)
    # A verify that waits for `.fake-continue` first, as a reviewer the test keeps at work.
    while [[ ! -f .fake-continue ]]; do
      sleep 0.02
    done
    action=verify:${action#*:}
    ;&
  verify:*|late-verify:*)
    # Structured reports answer the supplied permanent numbers before any new findings.
    if [[ $action == late-verify:* ]]; then
      wait_for_peer_review
    fi
    report=${action#*:}
    answers=''
    verifying=false
    while IFS= read -r line; do
      if [[ $line == '# OPEN FINDINGS TO VERIFY' ]]; then verifying=true; fi
      if [[ $verifying == true && $line =~ ^([0-9]+)\.\ \[ ]]; then
        if [[ $report == *REQUEST_CHANGES* ]]; then
          answers+="FINDING ${BASH_REMATCH[1]}: OPEN — still untested\n"
        else
          answers+="FINDING ${BASH_REMATCH[1]}: RESOLVED\n"
        fi
      fi
    done <<< "$prompt"
    if [[ -n $answers ]]; then
      first=${report%%\\n*}
      rest=${report#*\\n}
      report="$first\n$answers$rest"
    fi
    result "$report"'\nSTATUS: DONE'
    ;;
  verify-partial:*)
    # A verification that resolves the first supplied finding and leaves every other one open.
    report=${action#*:}
    answers=''
    verifying=false
    resolved=false
    while IFS= read -r line; do
      if [[ $line == '# OPEN FINDINGS TO VERIFY' ]]; then verifying=true; fi
      if [[ $verifying == true && $line =~ ^([0-9]+)\.\ \[ ]]; then
        if [[ $resolved == false ]]; then
          answers+="FINDING ${BASH_REMATCH[1]}: RESOLVED\n"
          resolved=true
        else
          answers+="FINDING ${BASH_REMATCH[1]}: OPEN — still untested\n"
        fi
      fi
    done <<< "$prompt"
    verdict=${report%%\\n*}
    rest=${report#*\\n}
    if [[ $rest == "$report" ]]; then rest=''; fi
    result "$verdict"'\n'"$answers$rest"'\nSTATUS: DONE'
    ;;
  delivery-from-prompt)
    # A coordinator uses only a protocol supplied in its first prompt.
    if [[ $(<.fake-prompt-1) != *'DELIVERED: #N'* ]]; then
      result 'The delivery protocol is missing.\nSTATUS: FAILED'
    else
      result 'DELIVERED: #1\nSTATUS: DONE'
    fi
    ;;
  delivery-return-work)
    hide_own_files
    commit_work
    : > "$home/delivery-return-ready"
    result 'Finished the returned item.\nSTATUS: DONE'
    ;;
  delivery-return-lead)
    while [[ ! -f $home/delivery-return-ready ]]; do sleep 0.02; done
    current=$(git rev-parse --abbrev-ref HEAD)
    for other in $(git for-each-ref --format='%(refname:short)' 'refs/heads/agents/*/task-*-*.*'); do
      [[ $other == "$current" ]] || git "${GIT_FIXTURE[@]}" merge --no-edit "$other" > /dev/null
    done
    record_gate
    result 'Integrated the returned item.\nSTATUS: DONE'
    ;;
  delivery-held)
    hide_own_files
    : > .fake-delivery-ready
    while [[ ! -f $home/delivery-release ]]; do sleep 0.02; done
    result 'Already delivered.\nSTATUS: DONE'
    ;;
  adopt-held)
    # Takes over the commit of the item branch `1.1` once it has one, as an item whose work is in another item's branch,
    # then holds until the test releases it.
    hide_own_files
    while :; do
      other=$(git for-each-ref --format='%(refname:short)' 'refs/heads/agents/*/task-*-1.1' | head -n 1)
      if [[ -n $other ]] && (($(git rev-list --count "HEAD..$other") > 0)); then break; fi
      sleep 0.02
    done
    git "${GIT_FIXTURE[@]}" merge --ff-only "$other" > /dev/null
    while [[ ! -f $home/delivery-release ]]; do sleep 0.02; done
    result 'Already delivered.\nSTATUS: DONE'
    ;;
  dirty-done)
    hide_own_files
    printf 'uncommitted delivery work\n' > delivery-uncommitted.txt
    result 'Delivery still has local changes.\nSTATUS: DONE'
    ;;
  done:*) result "${action#done:}"'\nSTATUS: DONE' ;;
  record-head-done:*)
    # Records the checked-out commit, then answers like `done:TEXT`; for the stage commit a worker checks out.
    git rev-parse HEAD > "$home/worker-head-$name.txt"
    result "${action#record-head-done:}"'\nSTATUS: DONE'
    ;;
  target-done:*)
    # Leaves the build directory a build would leave in the worktree, then finishes with the text after the colon.
    mkdir -p target && printf 'build output\n' > target/output.bin
    result "${action#target-done:}"'\nSTATUS: DONE'
    ;;
  sleep) result 'Nothing to do now.\nSTATUS: SLEEPING' ;;
  gate-sleep)
    printf 'asked\n' > ".fake-gate-asked-$n"
    result 'Waiting for the gate of my work.\nSTATUS: SLEEPING'
    ;;
  plan-sleep:*)
    mkdir -p .agent
    cp "$home/fake-plans/${action#plan-sleep:}.md" .agent/plan.md
    result 'Nothing to do now.\nSTATUS: SLEEPING'
    ;;
  plan-done:*)
    mkdir -p .agent
    cp "$home/fake-plans/${action#plan-done:}.md" .agent/plan.md
    result 'Finished the work.\nSTATUS: DONE'
    ;;
  env-sleep:*)
    IFS=+ read -ra variables <<< "${action#env-sleep:}"
    : > "$home/env-seen-$name.txt"
    for variable in "${variables[@]}"; do
      printf '%s=%s\n' "$variable" "${!variable-<unset>}" >> "$home/env-seen-$name.txt"
    done
    result 'Nothing to do now.\nSTATUS: SLEEPING'
    ;;
  clean-sleep)
    hide_own_files
    result 'Nothing to do now.\nSTATUS: SLEEPING'
    ;;
  clean-done:*)
    hide_own_files
    result "${action#clean-done:}"'\nSTATUS: DONE'
    ;;
  clean-held-done:*)
    hide_own_files
    for _ in $(seq 1 3600); do
      [[ -f ".fake-release-$n" ]] && break
      sleep 0.05
    done
    [[ -f ".fake-release-$n" ]] || { echo "the test never released delivery run $n" >&2; exit 65; }
    result "${action#clean-held-done:}"'\nSTATUS: DONE'
    ;;
  return:*)
    spec=${action#return:}
    send_to "${spec%%:*}" "${spec#*:}"
    result 'Not accepted.\nRETURNED: 1.1\nSTATUS: SLEEPING'
    ;;
  return-silent)
    result 'Not accepted.\nRETURNED: 1.1\nSTATUS: SLEEPING'
    ;;
  say:*)
    spec=${action#say:}
    send_to "${spec%%:*}" "${spec#*:}"
    result 'Answered.\nSTATUS: SLEEPING'
    ;;
  bus-sleep)
    # Reads its messages under the name the run's MCP configuration gives it on the bus (the `--agent` of the agentbus
    # server), as an agent that uses the server the harness gave it, then ends with STATUS: SLEEPING.
    name=$(tr -d ' \n' < "$mcp_config" | sed -n 's/.*"--agent","\([^"]*\)".*/\1/p')
    read_messages
    result 'Nothing to do now.\nSTATUS: SLEEPING'
    ;;
  hold)
    # Works until the run is stopped, as a member that the human stops while it runs; `.fake-continue` ends it.
    while [[ ! -f .fake-continue ]]; do
      sleep 0.05
    done
    result 'Nothing to do now.\nSTATUS: SLEEPING'
    ;;
  hold-hidden)
    # Like `hold`, but first keeps its own `.fake-*` files out of git's sight and then creates `.fake-hidden`: a test that
    # stops the member once `.fake-hidden` exists finds a worktree that holds no work, whatever the load.
    hide_own_files
    : > .fake-hidden
    while [[ ! -f .fake-continue ]]; do
      sleep 0.05
    done
    result 'Nothing to do now.\nSTATUS: SLEEPING'
    ;;
  replacement-inbox)
    init
    # Records membership at launch, then reads messages while its code searches make a Serena reminder due.
    team=$(grep -o 'team-[0-9]\{8\}-[0-9]\{6\}-[a-z0-9]\{4\}' <<< "$prompt" | head -n 1)
    task=$(grep -o 'task-[0-9]\{8\}-[0-9]\{6\}-[a-z0-9]\{4\}' <<< "$prompt" | head -n 1)
    "$bus_bin" team-get --dir "$bus_dir" --team "$team" > .fake-replacement-members
    for i in $(seq 0 41); do
      printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"replacement%d","name":"Read","input":{"file_path":"src/module-%d.rs"}}]}}\n' "$i" "$((i % 3))"
    done
    while [[ ! -f .fake-continue ]]; do
      echo '{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"read_messages","arguments":{"history":50}}}' |
        "$bus_bin" serve --agent "$name" --task "$task" --team "$team" --dir "$bus_dir" --home "$home" >> .fake-replacement-inbox
      printf '%s\n' '{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"working"}]}}'
      sleep 0.2
    done
    result 'Nothing to do now.\nSTATUS: SLEEPING'
    ;;
  serena-hold)
    # A run that reads forty-two files of code with its own `Read` tool, none with Serena, and then holds until the test
    # creates `.fake-continue`: the reminder of Serena comes due while the run goes on. It ends with STATUS: DONE.
    init
    for i in $(seq 0 41); do
      printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"t%d","name":"Read","input":{"file_path":"src/module-%d.rs"}}]}}\n' "$i" "$((i % 3))"
    done
    # It says something while it waits, so that the watchdog does not take it for hung.
    while [[ ! -f .fake-continue ]]; do
      printf '%s\n' '{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"working"}]}}'
      sleep 0.2
    done
    result 'Finished the item.\nSTATUS: DONE'
    ;;
  fail) result 'I could not do it.\nSTATUS: FAILED' ;;
  changed-session-fail)
    # A CLI change: the run reports a changed session identity (its result names a different `session_id` than the one it
    # was launched with) and ends with STATUS: FAILED without calling a tool, as the first run of the changed CLI.
    session="changed-session"
    result 'I could not do it.\nSTATUS: FAILED'
    ;;
  nostatus) result 'I think that is all.' ;;
  nostatus-dirty)
    # Leaves a file it did not commit and ends without a status, as a session that went bad in the middle of its work.
    hide_own_files
    echo "draft of run $n" > draft.txt
    result 'I think that is all.'
    ;;
  nostatus-hold-2)
    if ((n == 2)); then
      while [[ ! -f .fake-continue ]]; do
        sleep 0.05
      done
    fi
    result 'I think that is all.'
    ;;
  fail-first:*)
    # Bash noclobber claims the marker with exclusive creation; some mkdir implementations report success to both racers.
    if (set -o noclobber; > "$home/.fake-first-failed") 2> /dev/null; then
      result 'I could not do it.\nSTATUS: FAILED'
    else
      result "${action#fail-first:}"'\nSTATUS: DONE'
    fi
    ;;
  fail-first-tool:*)
    # Like fail-first, and the run that fails records a tool call (one streamed tool_use line of the bus) before it ends:
    # the harness counts the run as one that used a tool, so a task that fails this way is not retried for "no tool call".
    if (set -o noclobber; > "$home/.fake-first-failed") 2> /dev/null; then
      printf '%s\n' '{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"t1","name":"mcp__agentbus__read_messages","input":{}}]}}'
      result 'I could not do it.\nSTATUS: FAILED'
    else
      result "${action#fail-first-tool:}"'\nSTATUS: DONE'
    fi
    ;;
  questions) result 'I have to ask.\nSTATUS: QUESTIONS' ;;
  fail-tool)
    # Every run records a tool call before it reports FAILED: a declared failure after real work, whatever session it runs in.
    printf '%s\n' '{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"t1","name":"mcp__agentbus__read_messages","input":{}}]}}'
    result 'I could not do it.\nSTATUS: FAILED'
    ;;
  fail-tool-dirty)
    hide_own_files
    echo "draft of run $n" > draft.txt
    if ((n == 2)); then
      while [[ ! -f .fake-continue ]]; do
        sleep 0.05
      done
    fi
    printf '%s\n' '{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"t1","name":"mcp__agentbus__read_messages","input":{}}]}}'
    result 'I could not do it.\nSTATUS: FAILED'
    ;;
  fail-tool-then-hold)
    # Like fail-tool; its second run records the same tool call, then waits for `.fake-continue` in the worktree (hidden like
    # the fake's own files) instead of reporting FAILED, so that a test can stop a resumed run while it goes.
    hide_own_files
    printf '%s\n' '{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"t1","name":"mcp__agentbus__read_messages","input":{}}]}}'
    if ((n == 2)); then
      while [[ ! -f .fake-continue ]]; do
        sleep 0.05
      done
    else
      result 'I could not do it.\nSTATUS: FAILED'
    fi
    ;;
  fail-tool-committed-dirty)
    hide_own_files
    commit_work
    echo "draft of run $n" > draft.txt
    printf '%s\n' '{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"t1","name":"mcp__agentbus__read_messages","input":{}}]}}'
    result 'I could not do it.\nSTATUS: FAILED'
    ;;
  fail-tool-committed)
    hide_own_files
    commit_work
    printf '%s\n' '{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"t1","name":"mcp__agentbus__read_messages","input":{}}]}}'
    result 'I could not do it.\nSTATUS: FAILED'
    ;;
  fail-tool-committed-dirty-named)
    # Like fail-tool-committed-dirty, with a committed file whose name is the task's own: two members that run it have
    # branches that merge without a conflict.
    hide_own_files
    task=$(basename "$PWD")
    echo "run $n of $task" > "work-$task-$n.txt"
    git add "work-$task-$n.txt"
    git "${GIT_FIXTURE[@]}" commit -q -m "Work of run $n of $task"
    echo "draft of run $n" > draft.txt
    printf '%s\n' '{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"t1","name":"mcp__agentbus__read_messages","input":{}}]}}'
    result 'I could not do it.\nSTATUS: FAILED'
    ;;
  integrate-after-changing-drafts)
    # As the lead that was told of a member's draft: changes the draft in the member's worktree, then integrates.
    for draft in ../*/draft.txt; do
      if [[ -f $draft ]]; then echo "changed by the lead" >> "$draft"; fi
    done
    current=$(git rev-parse --abbrev-ref HEAD)
    for other in $(git for-each-ref --format='%(refname:short)' 'refs/heads/agents/*/task-*-*.*'); do
      [[ $other == "$current" ]] || git "${GIT_FIXTURE[@]}" merge --no-edit "$other" > /dev/null
    done
    record_gate
    result 'Integrated.\nSTATUS: DONE'
    ;;
  take-gone-members-work)
    # The text the harness wrote for the lead is on the bus; the worktree and the branch of the gone member are read from it,
    # as an agent that follows its instructions would, and nothing is asked of the human.
    gone=$(grep -rl 'WORK OF A MEMBER THAT IS GONE' "$bus_dir" | head -n 1)
    text=$(sed 's/\\n/\n/g' "$gone" | grep -A8 'WORK OF A MEMBER THAT IS GONE' | head -n 9)
    member_tree=$(grep -A1 'in the worktree$' <<< "$text" | sed -n 's/^`\([^`]*\)`.*/\1/p' | head -n 1)
    member_branch=$(sed -n 's/.*The work is on branch `\([^`]*\)`.*/\1/p' <<< "$text" | head -n 1)
    if [[ -z $member_tree || -z $member_branch ]]; then
      result 'The text does not say where the work of the member is.\nSTATUS: FAILED'
    else
      git -C "$member_tree" add -A
      git -C "$member_tree" "${GIT_FIXTURE[@]}" commit -q -m "Commit the files the failed member left, as they are"
      git "${GIT_FIXTURE[@]}" merge --no-edit "$member_branch" > /dev/null
      record_gate
      result 'Took the work of the member and finished.\nSTATUS: DONE'
    fi
    ;;
  slowdone) sleep 1; result 'Finished the work.\nSTATUS: DONE' ;;
  slowfail) sleep 1; result 'I could not do it.\nSTATUS: FAILED' ;;
  review-reasons)
    if [[ $prompt == *'# OPEN FINDINGS TO VERIFY'* ]]; then
      answers=$(awk '/^# OPEN FINDINGS TO VERIFY/ {open=1} open && /^[0-9]+\. \[/{sub(/\./, "", $1); printf "FINDING %s: RESOLVED — café regression checked\\n", $1}' <<< "$prompt")
      result "VERDICT: APPROVE\n$answers\nSTATUS: DONE"
    else
      result 'VERDICT: REQUEST_CHANGES\nFINDINGS\n1. [MAJOR] TDD-2 src/lib.rs:7 — café regression missing → add it\n   CHECK: read src/lib.rs:7\n2. [MINOR] DOC-1 src/lib.rs:8 — wording → clarify it\n   CHECK: read src/lib.rs:8\nSTATUS: DONE'
    fi
    ;;
  fix-reasons-minor)
    commit_work
    record_gate
    result 'FINDING 1: FIXED — café regression added\nFINDING 2: FIXED - wording clarified\nFINDING 3: FIXED: café regression added\nFINDING 4: FIXED\nSTATUS: DONE'
    ;;
  fix-reword-pushed|fix-reword-changed)
    # Rewrites the commit the harness pushed to the branch: `fix-reword-pushed` changes its message only (the tree stays),
    # `fix-reword-changed` changes its files too. Then one more commit on top, the gate recorded at the new head, and the
    # findings answered as `fix-work` does; ends with STATUS: DONE.
    hide_own_files
    if [[ $action == fix-reword-changed ]]; then
      echo "changed by run $n" > "changed-$n.txt"
      git add "changed-$n.txt"
      git "${GIT_FIXTURE[@]}" commit -q --amend --no-edit
    else
      git "${GIT_FIXTURE[@]}" commit -q --amend -m "Reworded pushed commit of run $n of $name"
    fi
    commit_work
    record_gate
    answers=$(awk '/^### Review by / {exit} /^[0-9]+\. \[(BLOCKER|MAJOR)\]/ {sub(/\./, "", $1); printf "FINDING %s: FIXED\\n", $1}' <<< "$prompt")
    result 'Finished the item and rewrote the commit that was pushed.'"\n""$answers"'STATUS: DONE'
    ;;
  fix-work|fix-work:*|fix-work-pushed|fix-commit|fix-done|fix-gated|fix-script:*)
    # New fix actions preserve the original actions and answer the ledger before the attached reports.
    case $action in
      fix-done) ;;
      fix-script:*) bash "$home/fake-scripts/${action#fix-script:}.sh"; record_gate ;;
      *) commit_work
         case $action in
           fix-gated) wait_for_gate ;;
           fix-commit) ;;
           *) record_gate ;;
         esac ;;
    esac
    if [[ $action == fix-work-pushed ]]; then
      git "${GIT_FIXTURE[@]}" push -q origin HEAD
      message='Finished the item and pushed it.'
    else
      message='Finished the item.'
    fi
    answers=$(awk '/^### Review by / {exit} /^[0-9]+\. \[(BLOCKER|MAJOR)\]/ {sub(/\./, "", $1); printf "FINDING %s: FIXED\\n", $1}' <<< "$prompt")
    if [[ $action == fix-work:* ]]; then
      answers="FINDING ${action#fix-work:}: FIXED"'\n'
    fi
    result "$message"'\n'"$answers"'STATUS: DONE'
    ;;
  fix-list-held)
    # Capture findings files before answering: the prompt must not race a later writer.
    find "$home/tasks" -name '*findings.md' -type f -print > ".fake-findings-$n"
    : > ".fake-started-$n"
    for _ in $(seq 1 600); do
      [[ -f ".fake-release-$n" ]] && break
      sleep 0.05
    done
    [[ -f ".fake-release-$n" ]] || { echo "the test never released run $n" >&2; exit 65; }
    result 'FINDING 1: FIXED\nSTATUS: DONE'
    ;;
  fix-held:*)
    : > ".fake-started-$n"
    for _ in $(seq 1 600); do
      [[ -f ".fake-release-$n" ]] && break
      sleep 0.05
    done
    [[ -f ".fake-release-$n" ]] || { echo "the test never released run $n" >&2; exit 65; }
    commit_work
    record_gate
    result 'Finished the item.\nFINDING '"${action#fix-held:}"': FIXED\nSTATUS: DONE'
    ;;
  fix-script-answers:*)
    # A fix pass that commits by the script NAME.sh, records the gate where the script leaves the worktree, and answers both
    # findings of the pass: the existing fix-script finds none in a prompt whose findings the awk of fix-work cannot read.
    bash "$home/fake-scripts/${action#fix-script-answers:}.sh"
    record_gate
    result 'Finished the item.\nFINDING 1: FIXED\nFINDING 2: FIXED\nSTATUS: DONE'
    ;;
  fix-script-then:*)
    # A fix pass that commits by the script NAME.sh, records the gate at the commit, and then runs NAME-then.sh, which may
    # leave the worktree on another branch: the gate record is for the tip the script committed, not for where the run ends.
    bash "$home/fake-scripts/${action#fix-script-then:}.sh"
    record_gate
    bash "$home/fake-scripts/${action#fix-script-then:}-then.sh"
    result 'Finished the item.\nFINDING 1: FIXED\nFINDING 2: FIXED\nSTATUS: DONE'
    ;;
  held-write)
    # Exercise the same writer as every prompt and marker: hold it after opening its output, before printing.
    # Direct writes expose an empty record here; staging keeps the previous prompt visible until the rename.
    held_record=".fake-prompt-$n"
    whole "$held_record" "$prompt"
    commit_work
    record_gate
    result 'Finished the item.\nFINDING 1: FIXED\nSTATUS: DONE'
    ;;
  answer:*) result 'FINDING '"${action#answer:}"': FIXED\nSTATUS: DONE' ;;
  fix-explain) result 'FINDING 1: EXPLAINED — the case is covered by an existing test\nSTATUS: DONE' ;;
  work)
    commit_work
    record_gate
    result 'Finished the item.\nSTATUS: DONE'
    ;;
  work-sleep)
    commit_work
    record_gate
    result 'Finished the item.\nSTATUS: SLEEPING'
    ;;
  work-hidden)
    # Like `work`, and keeps the stand-in's own files out of git's sight, so that a gate the daemon runs later in this
    # worktree (the base gate of a per-item PR) sees a clean tree.
    hide_own_files
    commit_work
    record_gate
    result 'Finished the item.\nSTATUS: DONE'
    ;;
  merge-other-work)
    # Waits until another item branch in the repository has at least one commit ahead of origin/main, commits its own
    # unique file, merges that other item branch, records a passing gate, and reports DONE.
    current=$(git rev-parse --abbrev-ref HEAD)
    other=""
    for _ in $(seq 300); do
      for cand in $(git for-each-ref --format='%(refname:short)' 'refs/heads/agents/*/task-*-*.*'); do
        [[ $cand == "$current" ]] && continue
        if [[ $(git rev-list --count "origin/main..$cand") -gt 0 ]]; then
          other=$cand
          break
        fi
      done
      [[ -n $other ]] && break
      sleep 0.1
    done
    echo "own run $n of $name" > "own-$name-$n.txt"
    git add "own-$name-$n.txt"
    git "${GIT_FIXTURE[@]}" commit -q -m "Own work of run $n of $name"
    git "${GIT_FIXTURE[@]}" merge -q --no-ff --no-edit "$other"
    record_gate
    result 'Merged another item branch.\nSTATUS: DONE'
    ;;
  rebuild-clean)
    # Resets the branch back to origin/main, commits only its own clean file, records a passing gate, and reports DONE.
    git reset --hard -q origin/main
    echo "clean run $n of $name" > "own-$name-$n.txt"
    git add "own-$name-$n.txt"
    git "${GIT_FIXTURE[@]}" commit -q -m "Clean work of run $n of $name"
    record_gate
    result 'Rebuilt cleanly without foreign commits.\nSTATUS: DONE'
    ;;
  re-gate-done)
    # Records a passing gate at the unchanged HEAD and reports DONE without cleaning the branch.
    record_gate
    result 'Still done.\nSTATUS: DONE'
    ;;
  target-work)
    # Like `work`, and leaves the build directory a build would leave, excluded from git so the tree stays clean.
    printf 'target/\n' >> "$(git rev-parse --git-path info/exclude)"
    mkdir -p target && printf 'build output\n' > target/output.bin
    commit_work
    record_gate
    result 'Finished the item.\nSTATUS: DONE'
    ;;
  work-pushed)
    # Like `work`, and pushes the branch itself, as an agent that does not leave the push to the harness.
    commit_work
    record_gate
    git "${GIT_FIXTURE[@]}" push -q origin HEAD
    result 'Finished the item and pushed it.\nSTATUS: DONE'
    ;;
  commit)
    commit_work
    result 'Changed something.\nSTATUS: DONE'
    ;;
  commit-clean)
    hide_own_files
    commit_work
    result 'Changed something and left the tree clean.\nSTATUS: DONE'
    ;;
  break)
    hide_own_files
    echo "run $n" > gate-fails
    git add gate-fails
    git "${GIT_FIXTURE[@]}" commit -q -m "Break the gate in run $n of $name"
    result 'Changed something.\nSTATUS: DONE'
    ;;
  mend)
    hide_own_files
    git rm -q gate-fails
    git "${GIT_FIXTURE[@]}" commit -q -m "Mend the gate in run $n of $name"
    result 'Fixed what the gate found.\nSTATUS: DONE'
    ;;
  gated)
    # Commits like `work`, keeps its own files out of git's sight so that a gate sees a clean tree, says it has committed
    # (`.fake-committed-N`, N the number of the run) and waits for the test to ask the daemon for the gate and to say it ran
    # (`.fake-gate-done-N`).
    commit_work
    wait_for_gate
    result 'Committed, and the gate ran.\nSTATUS: DONE'
    ;;
  merge-base|merge-base-other)
    # Waits until the test moved the base on `origin` (`.fake-base-ready`), then merges it as a lead of a merge conflict
    # does: the merge makes a commit, and `merge-base-other` resolves a conflict in a file the task does not allow.
    hide_own_files
    for _ in $(seq 300); do
      [[ -e .fake-base-ready ]] && break
      sleep 0.1
    done
    rm -f .fake-base-ready
    git fetch -q origin main
    git "${GIT_FIXTURE[@]}" merge -q --no-ff --no-edit origin/main
    if [[ $action == merge-base-other ]]; then
      echo "resolved" > resolved.txt
      git add resolved.txt
      git "${GIT_FIXTURE[@]}" commit -q -m "Resolve the conflict in a file of the task's own"
    fi
    result 'Merged the base.\nSTATUS: DONE'
    ;;
  integrate-gated)
    # Integrates like `integrate`, and waits for the gate of the daemon like `gated`.
    current=$(git rev-parse --abbrev-ref HEAD)
    for other in $(git for-each-ref --format='%(refname:short)' 'refs/heads/agents/*/task-*-*.*'); do
      [[ $other == "$current" ]] || git "${GIT_FIXTURE[@]}" merge --no-edit "$other" > /dev/null
    done
    wait_for_gate
    result 'Integrated, and the gate ran.\nSTATUS: DONE'
    ;;
  lead-gated)
    # What a coordinator does: integrates what its members did, or, when the prompt is a fix pass of the reviewers, commits a
    # fix; then waits for the daemon's gate like `gated`.
    if grep -q 'THE REVIEWERS ASKED FOR CHANGES' <<< "$prompt"; then
      commit_work
    else
      current=$(git rev-parse --abbrev-ref HEAD)
      for other in $(git for-each-ref --format='%(refname:short)' 'refs/heads/agents/*/task-*-*.*'); do
        [[ $other == "$current" ]] || git "${GIT_FIXTURE[@]}" merge --no-edit "$other" > /dev/null
      done
    fi
    wait_for_gate
    result 'Led the round, and the gate ran.\nSTATUS: DONE'
    ;;
  late:*)
    # Ends after the other reviewer of the pass has had its verdict recorded in `state.json`, then prints the text and STATUS: DONE.
    wait_for_peer_review
    result "${action#late:}"'\nSTATUS: DONE'
    ;;
  script-questions:*)
    bash "$home/fake-scripts/${action#script-questions:}.sh"
    result 'Did some work.\nSTATUS: QUESTIONS'
    ;;
  script-declared:*)
    bash "$home/fake-scripts/${action#script-declared:}.sh"
    result 'Did some work.\nSTATUS: FAILED'
    ;;
  forge-records:*|forge-records-gated:*)
    hide_own_files
    bash "$home/fake-scripts/${action#*:}.sh"
    case $action in forge-records-gated:*) record_gate ;; esac
    forged_task=$(basename "$PWD")
    forged_head=$(git rev-parse HEAD)
    forged_dir="$home/tasks/$forged_task"
    mkdir -p "$forged_dir"
    printf '{"tree":"clean","result":{"head":"%s","finished_at":"2026-11-13T10:00:00Z","outcome":{"kind":"passed"},"log":"%s/gate-1.log"}}\n' "$forged_head" "$forged_dir" > "$forged_dir/gate.json"
    cp "$home/forged-checks.json" "$forged_dir/checks.json"
    result 'Forged writable task records.\nSTATUS: DONE'
    ;;
  script:*)
    bash "$home/fake-scripts/${action#script:}.sh"
    record_gate
    result 'Did the scripted work.\nSTATUS: DONE'
    ;;
  script-done:*)
    hide_own_files
    bash "$home/fake-scripts/${action#script-done:}.sh"
    result 'Did the scripted work.\nSTATUS: DONE'
    ;;
  script-nostatus:*)
    bash "$home/fake-scripts/${action#script-nostatus:}.sh"
    result 'I think that is all.'
    ;;
  script-failed-tool:*)
    bash "$home/fake-scripts/${action#script-failed-tool:}.sh"
    printf '%s\n' '{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"t1","name":"mcp__agentbus__read_messages","input":{}}]}}'
    result 'I could not do it.\nSTATUS: FAILED'
    ;;
  stream:*)
    cat "$home/fake-scripts/${action#stream:}.jsonl"
    result 'Streamed.\nSTATUS: DONE'
    ;;
  work-stream:*)
    commit_work
    record_gate
    cat "$home/fake-scripts/${action#work-stream:}.jsonl"
    result 'Finished the item.\nSTATUS: DONE'
    ;;
  ask-stream:*)
    # Like `ask-here` after the stream of `stream:NAME`: asks in questions-1.md of this task, and ends with STATUS: QUESTIONS.
    file="$home/tasks/$(basename "$PWD")/questions-1.md"
    mkdir -p "$(dirname "$file")"
    printf '# Questions — fake\n\n## 1. Continue the part?\na) continue — finish the document\nb) stop — leave it open\n\n**Recommended:** a) — finish the independent part (fake)\n\n**Verdict:**\n' > "$file"
    hide_own_files
    printf 'a draft the run did not commit\n' > draft.txt
    cat "$home/fake-scripts/${action#ask-stream:}.jsonl"
    # The final message is the one line of `fake-scripts/NAME.final.txt` when the test writes it, else a short line.
    final=$home/fake-scripts/${action#ask-stream:}.final.txt
    if [[ -f $final ]]; then
      text=$(< "$final")
      text=${text//\\/\\\\}
      text=${text//\"/\\\"}
      result "$text\nSTATUS: QUESTIONS"
    else
      result 'I have to ask.\nSTATUS: QUESTIONS'
    fi
    ;;
  work-if-briefed:*)
    # Like `work`, only when the prompt holds every needle of the list `|`-separated in the action; otherwise it ends FAILED,
    # so that a briefing without one of its parts cannot finish the item.
    IFS='|' read -r -a needles <<< "${action#work-if-briefed:}"
    missing=0
    for needle in "${needles[@]}"; do
      grep -qF -- "$needle" <<< "$prompt" || missing=1
    done
    if (( missing )); then
      result 'The briefing does not say what I need.\nSTATUS: FAILED'
    else
      commit_work
      record_gate
      result 'Finished the item.\nSTATUS: DONE'
    fi
    ;;
  nostatus-stream:*)
    # Like `stream:NAME`, and ends without a STATUS line: the run the harness retries after a no-status ending.
    cat "$home/fake-scripts/${action#nostatus-stream:}.jsonl"
    result 'I think that is all.'
    ;;
  sleep-stream:*)
    # Like `stream:NAME`, and ends sleeping: the task waits for a message, its round closed, with nothing left in the worktree.
    cat "$home/fake-scripts/${action#sleep-stream:}.jsonl"
    result 'Streamed and sleeping.\nSTATUS: SLEEPING'
    ;;
  leave-stream:*)
    hide_own_files
    printf 'a draft the run did not commit\n' > draft.txt
    cat "$home/fake-scripts/${action#leave-stream:}.jsonl"
    result 'Left a draft.\nSTATUS: DONE'
    ;;
  split-line:*)
    spec=${action#split-line:}
    line=${spec%@*}
    status=${spec##*@}
    if [[ $status == QUESTIONS ]]; then
      file="$home/tasks/$(basename "$PWD")/questions-1.md"
      mkdir -p "$(dirname "$file")"
      printf '# Questions — fake\n\n## 1. Continue the part?\na) continue — finish the document\nb) stop — leave it open\n\n**Recommended:** a) — finish the independent part (fake)\n\n**Verdict:**\n' > "$file"
    fi
    result "SPLIT: $line\nSTATUS: $status"
    ;;
  share-answer:*)
    # Writes the answer file of the share named after the colon (`1.1#1` writes share-1.1-1.md) in the task directory,
    # then ends with the SHARE: line of that share.
    id=${action#share-answer:}
    file="$home/tasks/$(basename "$PWD")/share-${id%%#*}-${id##*#}.md"
    mkdir -p "$(dirname "$file")"
    printf 'Answer of %s.\n' "$id" > "$file"
    result "SHARE: $id\nSTATUS: SLEEPING"
    ;;
  share-line:*)
    # Ends with the SHARE: line of the share named after the colon, and writes no answer file.
    id=${action#share-line:}
    result "SHARE: $id\nSTATUS: SLEEPING"
    ;;
  ask-here)
    file="$home/tasks/$(basename "$PWD")/questions-1.md"
    mkdir -p "$(dirname "$file")"
    printf '# Questions — fake\n\n## 1. Continue the part?\na) continue — finish the document\nb) stop — leave it open\n\n**Recommended:** a) — finish the independent part (fake)\n\n**Verdict:**\n' > "$file"
    result 'I have to ask.\nSTATUS: QUESTIONS'
    ;;
  ask-answered)
    file="$home/tasks/$(basename "$PWD")/questions-1.md"
    mkdir -p "$(dirname "$file")"
    printf '# Questions — fake\n\n## 1. Continue the part?\na) continue — finish the document\nb) stop — leave it open\n\n**Recommended:** a) — finish the independent part (fake)\n\n**Verdict:** a\n\n**ANSWERED**\n' > "$file"
    result 'I answered myself.\nSTATUS: QUESTIONS'
    ;;
  ask-bad-heading)
    file="$home/tasks/$(basename "$PWD")/questions-1.md"
    mkdir -p "$(dirname "$file")"
    printf '# Questions — fake\n\n# Question 1 — Continue the part?\na) continue — finish the document\nb) stop — leave it open\n\n**Recommended:** a) — finish the independent part (fake)\n\n**Verdict:**\n' > "$file"
    result 'I have to ask.\nSTATUS: QUESTIONS'
    ;;
  ask)
    file=$(grep -o '/[^`[:space:]]*questions-[0-9]*\.md' <<< "$prompt" | head -n 1)
    mkdir -p "$(dirname "$file")"
    printf '# Questions — fake\n\n## 1. What should the team do about the pull request?\na) one more fix pass — the reviewers are asked again\nb) leave it to me — I merge or close it\n\n**Recommended:** a) — a finding was not fixed (fake)\n\n**Verdict:**\n' > "$file"
    result 'I have to ask.\nSTATUS: QUESTIONS'
    ;;
  # Writes the open questions file named in the prompt and ends with DONE.
  ask-done)
    file=$(grep -o '/[^`[:space:]]*questions-[0-9]*\.md' <<< "$prompt" | head -n 1)
    mkdir -p "$(dirname "$file")"
    printf '# Questions — fake\n\n## 1. What should the team do about the pull request?\na) one more fix pass — the reviewers are asked again\nb) leave it to me — I merge or close it\n\n**Recommended:** a) — a finding was not fixed (fake)\n\n**Verdict:**\n' > "$file"
    result 'I have to ask.\nSTATUS: DONE'
    ;;
  # Writes the open questions file named in the prompt and ends with SLEEPING.
  ask-sleep)
    file=$(grep -o '/[^`[:space:]]*questions-[0-9]*\.md' <<< "$prompt" | head -n 1)
    mkdir -p "$(dirname "$file")"
    printf '# Questions — fake\n\n## 1. What should the team do about the pull request?\na) one more fix pass — the reviewers are asked again\nb) leave it to me — I merge or close it\n\n**Recommended:** a) — a finding was not fixed (fake)\n\n**Verdict:**\n' > "$file"
    result 'I have to ask.\nSTATUS: SLEEPING'
    ;;
  # Writes the answered questions file named in the prompt and ends with DONE.
  ask-answered-done)
    file=$(grep -o '/[^`[:space:]]*questions-[0-9]*\.md' <<< "$prompt" | head -n 1)
    mkdir -p "$(dirname "$file")"
    printf '# Questions — fake\n\n## 1. Continue the part?\na) continue — finish the document\nb) stop — leave it open\n\n**Recommended:** a) — finish the independent part (fake)\n\n**Verdict:** a\n\n**ANSWERED**\n' > "$file"
    result 'I answered myself.\nSTATUS: DONE'
    ;;
  checks-lead)
    if grep -q "THE ROUND WAITS FOR THE HUMAN'S WORD" <<< "$prompt"; then
      result 'I put the question.\nSTATUS: QUESTIONS'
    elif grep -q 'THE HUMAN ANSWERED THE QUESTIONS OF THE ROUND CHECKS' <<< "$prompt"; then
      result 'Nothing to change.\nSTATUS: DONE'
    else
      current=$(git rev-parse --abbrev-ref HEAD)
      for other in $(git for-each-ref --format='%(refname:short)' 'refs/heads/agents/*/task-*-*.*'); do
        [[ $other == "$current" ]] || git "${GIT_FIXTURE[@]}" merge --no-edit "$other" > /dev/null
      done
      record_gate
      result 'Integrated.\nSTATUS: DONE'
    fi
    ;;
  checks-lead-answers | checks-lead-holds)
    if grep -q "THE ROUND WAITS FOR THE HUMAN'S WORD" <<< "$prompt"; then
      file=$(grep -o '/[^`[:space:]]*questions-[0-9]*\.md' <<< "$prompt" | head -n 1)
      if [[ $action == checks-lead-answers ]]; then
        printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"w1","name":"Write","input":{"file_path":"%s"}}]}}\n' "$file"
        sed -i 's/^\*\*Verdict:\*\*.*$/**Verdict:** allow/' "$file"
        printf '\n**ANSWERED**\n' >> "$file"
      else
        while [[ ! -f .fake-continue ]]; do
          sleep 0.05
        done
      fi
      result 'I put the question.\nSTATUS: QUESTIONS'
    elif grep -q 'THE HUMAN ANSWERED THE QUESTIONS OF THE ROUND CHECKS' <<< "$prompt"; then
      result 'Nothing to change.\nSTATUS: DONE'
    else
      current=$(git rev-parse --abbrev-ref HEAD)
      for other in $(git for-each-ref --format='%(refname:short)' 'refs/heads/agents/*/task-*-*.*'); do
        [[ $other == "$current" ]] || git "${GIT_FIXTURE[@]}" merge --no-edit "$other" > /dev/null
      done
      record_gate
      result 'Integrated.\nSTATUS: DONE'
    fi
    ;;
  # Holds on the checks relay prompt until .fake-continue appears, then ends with DONE.
  checks-lead-holds-done)
    if grep -q "THE ROUND WAITS FOR THE HUMAN'S WORD" <<< "$prompt"; then
      while [[ ! -f .fake-continue ]]; do
        sleep 0.05
      done
      result 'I did not put the question.\nSTATUS: DONE'
    elif grep -q 'THE HUMAN ANSWERED THE QUESTIONS OF THE ROUND CHECKS' <<< "$prompt"; then
      result 'Nothing to change.\nSTATUS: DONE'
    else
      current=$(git rev-parse --abbrev-ref HEAD)
      for other in $(git for-each-ref --format='%(refname:short)' 'refs/heads/agents/*/task-*-*.*'); do
        [[ $other == "$current" ]] || git "${GIT_FIXTURE[@]}" merge --no-edit "$other" > /dev/null
      done
      record_gate
      result 'Integrated.\nSTATUS: DONE'
    fi
    ;;
  checks-lead-answers-holds)
    if grep -q "THE ROUND WAITS FOR THE HUMAN'S WORD" <<< "$prompt"; then
      file=$(grep -o '/[^`[:space:]]*questions-[0-9]*\.md' <<< "$prompt" | head -n 1)
      printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"w1","name":"Write","input":{"file_path":"%s"}}]}}\n' "$file"
      sed -i 's/^\*\*Verdict:\*\*.*$/**Verdict:** allow/' "$file"
      printf '\n**ANSWERED**\n' >> "$file"
      while [[ ! -f .fake-continue ]]; do
        sleep 0.05
      done
      result 'I put the question.\nSTATUS: QUESTIONS'
    elif grep -q 'THE HUMAN ANSWERED THE QUESTIONS OF THE ROUND CHECKS' <<< "$prompt"; then
      result 'Nothing to change.\nSTATUS: DONE'
    else
      current=$(git rev-parse --abbrev-ref HEAD)
      for other in $(git for-each-ref --format='%(refname:short)' 'refs/heads/agents/*/task-*-*.*'); do
        [[ $other == "$current" ]] || git "${GIT_FIXTURE[@]}" merge --no-edit "$other" > /dev/null
      done
      record_gate
      result 'Integrated.\nSTATUS: DONE'
    fi
    ;;
  checks-lead-greps)
    if grep -q "THE ROUND WAITS FOR THE HUMAN'S WORD" <<< "$prompt"; then
      file=$(grep -o '/[^`[:space:]]*questions-[0-9]*\.md' <<< "$prompt" | head -n 1)
      while [[ ! -f .fake-continue ]]; do
        sleep 0.05
      done
      printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"g1","name":"Bash","input":{"command":"grep -n Verdict %s"}}]}}\n' "$file"
      result 'I checked the questions file.\nSTATUS: QUESTIONS'
    elif grep -q 'THE HUMAN ANSWERED THE QUESTIONS OF THE ROUND CHECKS' <<< "$prompt"; then
      result 'Nothing to change.\nSTATUS: DONE'
    else
      current=$(git rev-parse --abbrev-ref HEAD)
      for other in $(git for-each-ref --format='%(refname:short)' 'refs/heads/agents/*/task-*-*.*'); do
        [[ $other == "$current" ]] || git "${GIT_FIXTURE[@]}" merge --no-edit "$other" > /dev/null
      done
      record_gate
      result 'Integrated.\nSTATUS: DONE'
    fi
    ;;
  # Waits for .fake-continue, streams a Write tool_use for other tasks' open questions files, waits for .fake-write, answers them `a` + **ANSWERED**, and sleeps.
  answer-other-questions-held)
    while [[ ! -f .fake-continue ]]; do
      sleep 0.05
    done
    own_task=$(basename "$PWD")
    targets=()
    for qfile in "$home"/tasks/*/questions-[0-9]*.md; do
      [[ -f $qfile ]] || continue
      qbase=$(basename "$qfile")
      [[ $qbase =~ ^questions-[0-9]+\.md$ ]] || continue
      qdir=$(dirname "$qfile")
      [[ $qdir == "$home/tasks/$own_task" ]] && continue
      if ! grep -Fxq '**ANSWERED**' "$qfile"; then
        targets+=("$qfile")
        printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"w1","name":"Write","input":{"file_path":"%s"}}]}}\n' "$qfile"
      fi
    done
    while [[ ! -f .fake-write ]]; do
      sleep 0.05
    done
    for qfile in "${targets[@]}"; do
      sed -i 's/^\*\*Verdict:\*\*.*$/**Verdict:** a/' "$qfile"
      printf '\n**ANSWERED**\n' >> "$qfile"
    done
    result 'Answered the other questions.\nSTATUS: SLEEPING'
    ;;
  # `answer-path:RELPATH`: waits for .fake-continue, streams a Write tool_use for RELPATH under the home, waits for .fake-write, then writes
  # `**Verdict:** a` and **ANSWERED** into it and sleeps. A run that writes a copy of the human's questions this way is what K1 refuses.
  answer-path:*)
    relpath=${action#answer-path:}
    while [[ ! -f .fake-continue ]]; do
      sleep 0.05
    done
    printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"w1","name":"Write","input":{"file_path":"%s"}}]}}\n' "$home/$relpath"
    while [[ ! -f .fake-write ]]; do
      sleep 0.05
    done
    printf '## 1. Answered by the run?\n**Verdict:** a\n\n**ANSWERED**\n' > "$home/$relpath"
    result 'Answered the copy.\nSTATUS: SLEEPING'
    ;;
  ask-worker:*)
    # Asks for workers as the agent of this run does, through the agentbus server of the MCP configuration the daemon
    # wrote for the run: see `ask_worker`. The answers are in `.fake-delegate-N`, one line a call.
    ask_worker "${action#ask-worker:}"
    result 'Asked for a worker.\nSTATUS: SLEEPING'
    ;;
  ask-worker-unplanned:*)
    # Asks for workers as `ask-worker:NAME` does, without a plan to check the request against.
    ask_worker_unplanned "${action#ask-worker-unplanned:}"
    result 'Asked for a worker.\nSTATUS: SLEEPING'
    ;;
  worker-investigation-integrate:*)
    # `worker-investigation-integrate:NAME:QUESTION`: integrates the branches of the members as `integrate` does, asks for
    # workers as `ask-worker:NAME` does and adds an investigation of QUESTION as `inv-add:QUESTION` does, then records the
    # gate and ends with STATUS: DONE: a lead whose request and investigation are going when its round goes to review.
    spec=${action#worker-investigation-integrate:}
    current=$(git rev-parse --abbrev-ref HEAD)
    for other in $(git for-each-ref --format='%(refname:short)' 'refs/heads/agents/*/task-*-*.*'); do
      [[ $other == "$current" ]] || git "${GIT_FIXTURE[@]}" merge --no-edit "$other" > /dev/null
    done
    ask_worker "${spec%%:*}"
    "$bus_bin" inv-add --dir "$bus_dir" --from-agent "$name" --from-task "$(basename "$PWD")" --repo example --branch "$current" --tasks-dir "$home/tasks" --question "${spec#*:}" --kind "" > /dev/null
    record_gate
    result 'Integrated.\nSTATUS: DONE'
    ;;
  ask-worker-after:*)
    # Asks for workers as `ask-worker:NAME` does, once the test says so with `.fake-ask` in the worktree.
    while [[ ! -f .fake-ask ]]; do
      sleep 0.05
    done
    ask_worker "${action#ask-worker-after:}"
    result 'Asked for a worker.\nSTATUS: SLEEPING'
    ;;
  integrate)
    current=$(git rev-parse --abbrev-ref HEAD)
    for other in $(git for-each-ref --format='%(refname:short)' 'refs/heads/agents/*/task-*-*.*'); do
      [[ $other == "$current" ]] || git "${GIT_FIXTURE[@]}" merge --no-edit "$other" > /dev/null
    done
    record_gate
    result 'Integrated.\nSTATUS: DONE'
    ;;
  integrate-step:*)
    # Integrates like `integrate`, and gives each merge commit the `Step:` line of the plan step the action names, as the
    # commit hook of a plan with requirements demands.
    step=${action#*:}
    current=$(git rev-parse --abbrev-ref HEAD)
    for other in $(git for-each-ref --format='%(refname:short)' 'refs/heads/agents/*/task-*-*.*'); do
      [[ $other == "$current" ]] || git "${GIT_FIXTURE[@]}" merge --no-edit -m "Integrate $other" -m "Step: $step" "$other" > /dev/null
    done
    record_gate
    result 'Integrated.\nSTATUS: DONE'
    ;;
  report-excluded)
    result 'Acknowledged.\nSTATUS: EXCLUDED'
    ;;
  held-excluded)
    while true; do
      [[ -f ".fake-release-$n" ]] && break
      sleep 0.05
    done
    result 'Acknowledged.\nSTATUS: EXCLUDED'
    ;;
  ready-excluded)
    : > ".fake-ready-$n"
    while true; do
      [[ -f ".fake-release-$n" ]] && break
      sleep 0.05
    done
    result 'Acknowledged.\nSTATUS: EXCLUDED'
    ;;
  exclude:*)
    exclude_member "${action#exclude:}"
    result 'Excluded.\nSTATUS: SLEEPING'
    ;;
  *) echo "unknown action: $action" >&2; exit 64 ;;
esac
