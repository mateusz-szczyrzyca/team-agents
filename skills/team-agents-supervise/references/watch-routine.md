# The watch routine and the owner's standing defaults

Lessons of the first weeks of supervising a live installation. The owner may set other values; these are the
defaults to start from.

## Every check

- `agent status --running`: every round and task. For each open round find **what it waits for and who owes the
  next step** (the harness, a member, a reviewer, the human), and since when. No team stays unchanged for more than
  two hours; the backstop is the harness's own clock (the latest of opened, handed over, resumed) plus ten minutes.
- A task `failed` or `stopped`: find why. An agent's mistake is noted; a harness defect is a bug (see
  [bugs-and-reports.md](bugs-and-reports.md)).
- A label that blames the human ("owed by the human") with no question open is itself an anomaly: find the real
  owner of the wait.
- Times: `agent log` rows are in the installation's local time; `agent status --json` gives UTC.
- Wake on every notification and every new questions file; a notification usually means something important.

## The status diary (every two hours)

1. `agent status --running`.
2. For each open task: `agent log --task <id> -n 50`.
3. Explain what the rows mean, correlate them with the task's status, say whether it works, and look for timestamp
   anomalies (running, but the last action hours ago).
4. Write the entry at the top of the diary: a separator line, the bold date and time, one block per task
   (`` /-- `task | status` ``, the rows, `\--`), then `Opinion: **…**`.
5. A task that is `done`, `stopped`, `failed` or `accepted` is finished for good: do not read or interpret it again
   (a reviewer that works again is the exception).

## Deciding

- The recommended option of a plan question is the owner's standing default, unless it breaks a rule; then the option
  that keeps the rule.
- A split is answered with the word `split` and a fenced json plan; free words record no split.
- Push teams to good tests in every answer and task file; never trade tests for size.
- Keep work small: an item planned at the estimate plus 50 %, a few hundred changed lines outside tests; the owner sets
  the hard maximum (for example 1000).

## What the harness should do itself

- The priority of team-agents is that a team works on its own from `agent run` to the merge, apart from the human's
  answers. Every `agent say`, `agent resume`, `agent swap`, `agent add` or manual unblock means the harness did not do
  what it should: count it as a required step-in, and report the bug.
- A rule kept only by a model following its prompt is not kept: look for the way the harness can enforce it by effect,
  as early as possible (size, tests, scope), and propose it.
