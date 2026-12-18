#!/usr/bin/env bash
# A stand-in for the `claude` CLI for the tests of the repeated-failure stop: it speaks Claude Code's stream JSON.
# The file `.fake-scenario` in its working directory picks what it prints:
#
#   repeat-failures      prints the same failing Bash call five times, then sleeps: the engine must stop it at the limit
#   alternating          prints a failing call and then the same call succeeding six times, then ends with STATUS: DONE
set -eu

scenario=$(cat .fake-scenario)

session=""
while (($#)); do
  case $1 in
    --session-id | --resume) session=$2; shift ;;
  esac
  shift
done

init() {
  printf '{"type":"system","subtype":"init","session_id":"%s","model":"fake-model"}\n' "$session"
}

result() {
  printf '{"type":"result","subtype":"success","is_error":%s,"result":"%s","session_id":"%s"}\n' "$1" "$2" "$session"
}

# call ID NAME INPUT IS_ERROR ANSWER — prints one tool call and its result in Claude Code's stream JSON.
call() {
  local id=$1 name=$2 input=$3 is_error=$4 answer=$5
  printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"%s","name":"%s","input":%s}]},"session_id":"%s"}\n' \
    "$id" "$name" "$input" "$session"
  printf '{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"%s","content":"%s","is_error":%s}]},"session_id":"%s"}\n' \
    "$id" "$answer" "$is_error" "$session"
}

case $scenario in
  repeat-failures)
    init
    for i in 1 2 3 4 5; do
      call "repeat-$i" Bash '{"command":"false"}' true 'Exit code 1\nboom'
      printf '{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"retrying"}]},"session_id":"%s"}\n' "$session"
    done
    sleep 600
    ;;
  alternating)
    init
    for i in 1 2 3 4 5 6; do
      call "fail-$i" Bash '{"command":"cargo test"}' true 'Exit code 1\nboom'
      call "ok-$i" Bash '{"command":"cargo test"}' false 'ok'
    done
    result false 'Finished the item.\nSTATUS: DONE'
    ;;
  *)
    echo "unknown scenario: $scenario" >&2
    exit 64
    ;;
esac
