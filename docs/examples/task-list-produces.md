Short desc: Produce a task list for the JSON validator
Stage 1 researches the task and writes `tasks/example.md`. Once item 1.1 merges,
the daemon checks it and asks the human whether to start it as a new team (stage 2).

1. The investigation
Depends on: none
[ ] 1.1 Investigate the JSON validation format
Tier: investigator
    Produces: task-list tasks/example.md
    Expected result:
    - `tasks/example.md`: the task list that starts as a new team after merge.
    Checks:
    - K1. `tasks/example.md` passes `agent run --check -f tasks/example.md`.
