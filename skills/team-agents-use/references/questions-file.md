# Answering questions

Read this when `agent status` shows a task `questions`, or a notification names a questions file. References:
`docs/state.md`, "Questions files" (the format), README.long.md, "Questions" (how the daemon takes answers), and
`docs/architecture.md` (the checks question and its `[checks:v1]` grammar).

## Where the file is

- A run writes `tasks/<task>/questions-<n>.md` and ends with `STATUS: QUESTIONS`. The daemon copies it to
  `$AGENTS_HOME/records/<task>/questions-<n>.md`. **Answer only the records copy.** The run's own file is never
  read as an answer.
- The notification names the copy. With `[questions] open = "vscode"` it is also opened in the connected VS Code
  window.
- Beside it the daemon keeps sidecars (`.asked.md`, `.checked-since`, `.run-judged`, `.set-aside-<k>.md`); do not
  edit them.

## The format

```markdown
# Questions — task-20261111-153601-k3x9

> Answer every question after **Verdict:** — `ok` accepts the recommendation. ...

## 1. Which store?
a) in memory
b) on disk

**Recommended:** a) — simpler (inv-opus)

**Verdict:** ok

## 2. Which key name?

**Recommended:** bile — the key is taken

**Verdict:** Bile, and please rename the key.

**ANSWERED**
```

- A question is `## N. title`; its parts are `**Label:** text`. Labels are English and case-sensitive.
- A verdict: `ok` (any case, nothing else) accepts the `**Recommended:**` answer; any other text is your own
  answer and may span lines; blank means not answered. `ok` where there is no recommendation is not an answer.
- `**ANSWERED**`, exactly so with both pairs of stars, as the **last non-empty line**, says you are done. `ANSWERED`
  or `*ANSWERED*` is not the marker: the file stays unanswered and you get a notification naming the right form.
- Keep every other line as it is: titles, labels, the `**Checks version one:**` parts.

## Three ways to send

1. Edit the records copy, write the verdicts, add `**ANSWERED**`, save. The daemon watches the copy (and finds a
   copy saved while it was down when it starts).
2. `agent answer <task>` — opens the copy in `[questions] editor`, else `$VISUAL`, else `$EDITOR`; closing the
   editor sends the answers. The marker is not needed.
3. `agent answer <task> -f <file>` — sends the verdicts of a filled-in questions file.

When it does not go through:

| You see | Do |
|---|---|
| `task … is running, not waiting for answers` | wait for the run to end; answers saved in the copy meanwhile are taken when it ends with its questions |
| `task … is done/stopped…, not waiting for answers` | nothing is asked now; check `agent status <task>` |
| the questions that still lack a verdict are listed | complete them, run `agent answer <task>` again |
| `invalid checks verdicts in …` | use only the checks words below |
| `the file … is not in the format of a questions file` | restore the structure (`## N.`, labels) |
| a notification that answers were "not taken" | an agent wrote the answers itself; the copy was put back. Answer again, best with `agent answer` |
| the history cannot be read | the daemon retries for about a minute, then tells you to use `agent answer <task>` |

## Questions only the human answers

The harness writes some questions itself; no agent may answer them. Their verdicts:

| Question | Answer |
|---|---|
| checks before review (`[checks:v1]` in the title) | `allow`, `refuse`, or `allow except <path> <path> …` (exact paths of that question only). `ok` and blank are refused |
| plan of a task | `a)` (also `ok — a) …`, `OK, a`) accepts the reported `DONE`; another option sends the run back |
| failed closing checks (acceptance) | `a` runs the failed checks again, `b` accepts the team as done |
| a stage check failed at the fix-pass limit | `a` allows the merge; anything else refuses it and sends the items back |
| security check said ASK HUMAN | `a` or `allow` merges; anything else sends a fix pass |
| round overdue twice (`[limits] round_minutes`) | `a` one more session on the same agent, `b` stays stopped |
| a split of an item | `split` on its own line, then one fenced `json` plan; see below |

Checks verdicts in detail:

- `allow` — the round goes to review as it is; the paths are recorded for the item and not asked again.
- `refuse` — back to the team, which must undo what you refused; the refusal holds for the item.
- `allow except a/b.rs c/d.rs` — refuse only those listed paths of the group, allow the rest. A path in several
  questions is allowed only when every question allows it.
- Commits that changed a frozen test cannot be undone: `refuse` records the refusal and sends nothing back.

## Approving a split

Only the coordinator proposes one. A plain `ok` or `split` approves nothing. Write the whole plan:

````markdown
**Verdict:**
split
```json
{"parent": "1.1", "parts": [
  {"title": "Draft the guide", "delivers": "A guide with examples", "checks": "A reviewer follows each example", "depends_on": []},
  {"title": "Publish the guide", "delivers": "The guide in the bundle", "checks": "The bundle has the guide", "depends_on": ["a"]}
]}
```
````

2 to 26 parts; each needs `title`, `delivers`, `checks`, `depends_on`; the first part depends on nothing; parts
are `1.1a`, `1.1b`, …. Optional `estimate` and `tier`. Full rules: `docs/task-list.md`, "Approved split plans".

## Good practice

- Read the whole file before you answer: the context and the options are in each question's text.
- Answer every question in one go; the task waits until all are answered.
- A task waiting for answers cannot be stopped, paused or resumed: answer it first.
