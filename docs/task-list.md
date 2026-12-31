# The task list

`agent run <agents...> "tasks"` and `agent run <agents...> -f tasks.md` start work from a **task list**: a text with an
optional coordinator and path allowances, a brief, and features made of items. In `per-item` publication mode each
item has its own branch and pull request; in the default `integration` mode the coordinator joins members' work and
items can share a pull request. An agent's task lasts through several items. The text of `"tasks"` and the text of the
file are parsed by the same function, so they give the same list. The plan of the
Rust rewrite itself, [`rust-agent-plan.md`](../crates/agent-core/tests/fixtures/rust-agent-plan.md), is a task list and a
test fixture: it must parse. The parser is [`agent-core`](../crates/agent-core/src/task_list.rs)'s `TaskList::parse`.

`--allow-unpushed-base` is a separate command-line permission, not a task-list directive. It permits a team to
start with local base commits absent from `origin`; the harness retains their count and first commit and includes
them in every pull request. `Allow:` path allowances do not grant this permission.

## Format

```text
Coordinator: inv-opus                       optional, the first line of the text
Short desc: Fix the typo in the README      optional one line, at most 70 characters, says what the task is
Allow: Cargo.toml                           optional paths allowed before every round
Allow: tests/**/*.golden

Rewrite the thing. Everything before the    the brief: free text every member reads
first feature is the brief.

1. First feature                            a feature: "N. Title" at column 0
Depends on: none                            optional: "none" or feature numbers, right after the feature line
[ ] 1.1 First item                          an item: "[ ] N.M Title" ("[x]" for done)
Tier: investigator                         optional minimum capability, at column 0
    What to do, in indented lines.          the description
    Expected result:                        a part: its label alone on a line
    - Files: `src/a.rs`.                    what the reviewers check the pull request against
    Checks:                                 another part
    - `cargo test` passes.                  what anyone can run to see that it works
[x] 1.2 Second item, already done

2. Second feature
Depends on: 1
[ ] 2.1 Third item
```

### Examples

Two complete task lists, written for a team with workers, show the format in use. Each has a legend of its labels
(`W1`, `K1`, ...), rules for every item, steps a worker can do alone, and items with exact tests and checks:

- [`examples/task-list-code.md`](examples/task-list-code.md) — a feature of a fictional Rust CLI, three items, test
  first;
- [`examples/task-list-research.md`](examples/task-list-research.md) — research on the web, ending in a PDF report,
  with no code.

Both parse with `TaskList::parse`.

### The lines

- **`Coordinator: NAME`** — only as the first line that is not blank. `NAME` is an agent's or an investigator's name
  (both have the same form); which of them it is, the configuration says. `--coordinator` on the command line wins over
  it. Later in the brief the line is plain text (inside a feature it is an `UnexpectedLine`). An invalid name is an
  error at that line.
- **`Allow: PATH`** — at column 0, before the first nonblank line of the brief and after `Coordinator:` when
  present. Repeat it for each path or glob the task requires changing. Paths are relative to the repository root;
  `*` matches characters within one path component, `?` one character, and a whole `**` component matches zero or
  more components. `Cargo.toml` covers only the root file; `tests/**/*.golden` covers golden files at every depth
  under `tests/`. Whitespace around the pattern is removed. Empty patterns, absolute paths, `..`, unsupported glob
  syntax, and patterns that could reach `AGENTS.md`, `CLAUDE.md` or `.github/workflows/` are errors naming their line.
  Consequently `*`, `**`, `**/*`, `*.md`, `tests/**`, `.github/**` and `**/CLAUDE.md` are refused;
  recursive directory globs could cover a nested rules file. Patterns are at most 512 bytes,
  with at most four `**` components. After the brief starts an `Allow:` line is ordinary brief text.
  The team keeps these allowances for every round and daemon restart. They cover changes, removals and renames of
  test files and protected configuration paths; uncovered paths still require a decision. They never permit lint
  suppressions, skipped tests, test-detection code or missing tests. Later human answers remain per-path decisions.
  `agent run` prints every allowance. Each pull request lists changed covered paths and their `Allow:` line under
  the harness-owned `## Allowed beforehand`; no covered changes means no heading. Reviewers judge those changes
  on their behavior. An approval the human gives in answer to a round's checks is listed separately, under the
  harness-owned `## Allowed by the human` heading of the same pull request; no approval means no heading.
  A text containing only header directives is empty.
- **`Short desc: TEXT`** — at column 0, among the `Allow:` lines: before the first nonblank line of the brief, and
  in either order with them (`Coordinator:` stays first). It says in one line what the task is; every notification
  and `agent status` show it. At most 70 characters (not bytes), not empty, at most once; the text is trimmed. It is
  not part of the brief the agents are given. A list without it is read as before and has a description derived
  from its brief: its first sentence, without a heading or list mark, cut to 70 characters with a `…`. After the
  brief began, `Short desc:` is ordinary brief text. For a task given as text, `agent run --short-desc "TEXT"` gives
  the line; with `-f` the flag is refused (write the line in the file). A state written before the line existed that
  holds a text whose first lines are a refused `Short desc:` reads them as brief, as it always did.
- **The brief** — every line before the first feature, without the header directives, with the blank lines at its
  start and end removed and everything else kept, indentation included. A text with no feature at all is a brief
  alone, which is how `agent run claude-1 "Fix the flaky test"` works. Text that is only blank lines (or only a
  coordinator) is an error.
- **A feature** — `N. Title` at column 0: a number from 1 to 65535 without leading zeros, a `.`, a space or tab, a
  title. Numbers are unique but need not be consecutive. **A line like `1. first` at column 0 therefore starts the
  first feature even in prose**: indent a numbered list in the brief, or use `-`.
- **`Depends on:`** — at column 0, right after its feature's line (blank lines in between are fine), at most once.
  Either `none` (any case) or feature numbers separated by commas or spaces (`1`, `2, 3`, `2 3`). Every number must be
  a feature defined *earlier* in the text, so dependencies can never form a cycle. The features it names must be merged
  before this feature starts. Items of a feature are taken in the order written. Without the line a feature waits for
  nothing.

  **Publication modes.** In the default `integration` mode the coordinator takes the members' finished items into
  its own branch and publishes them, so items that depend on each other can share a pull request. In the `per-item`
  mode (`[repos.NAME] publication = "per-item"`) every item is published as a pull request of its own from the branch
  of the agent that did it, and the coordinator integrates nothing. Write coupled work in that mode as **one item**
  (up to the size limit of a pull request) or as a later feature with `Depends on:`: item N.2 starts only when N.1 has
  merged (under `--no-merge` too), so it begins from a base that contains N.1. Items of different features never
  share a pull request in `per-item` mode.
- **An item** — `[ ] N.M Title` or `[x] N.M Title` (`[X]` too) at column 0, in the feature `N`: the mark, a space, an
  item number (`2.3`, as `ItemId`: two numbers without leading zeros), a space, the title. Item numbers are unique.
  `[x]` means the author says it is done; it is only a mark on the item (`Item::mark`).
  An item written as a heading or a bullet (`## [ ] 1.1 Title`, `- [ ] 1.1 Title`, `* [ ] 1.1 Title`, `## - [ ] 1.1 Title`)
  is not an item: it is text. `agent run` refuses a list that has such a line at column 0 (a line whose rest, after the
  mark, is a valid item line), creates nothing and exits with status 1:

  ```text
  the task list has lines that look like items but are not items:
    line 12: ## [ ] 1.1 Server and menu
  An item is `[ ] N.M Title` at column 0 under a feature `N. Title`. Write it so, or indent the line to keep it as text.
  ```

  An indented line is never refused. Parsing the list does not refuse it, so a stored list loads as before.
- **`Tier: investigator|normal|worker`** — at column 0 inside an item, at most once. Whitespace around
  the value is removed; keywords are lowercase. Omission means `normal`. Unknown or empty values and repeated
  directives are errors at their line. The directive is not part of the item's description or checks; an indented
  `Tier:` remains ordinary item text. In a brief it is ordinary brief text. `TaskList::required_tier` exposes the
  requirement without changing existing `Item` fields. Capability comparisons order investigator above normal
  above worker. The daemon enforces the requirement for initial items and every split part, including the first.
  Split parts use their own tier (default `normal`), rather than inheriting the parent item's tier. A qualified
  busy member is awaited; the coordinator is a fallback only when no member in the crew meets the tier. Missing
  capability leaves the item pending across restarts and is shown by `agent status`.
- **The description** — the indented lines (spaces or tabs) after the item line, until the next line at column 0. The
  smallest indentation of the item's lines is removed; relative indentation, blank lines inside, and non-ASCII text are
  kept; blank lines at the start and the end are dropped.
- **`Worker steps:`** — alone on a line at the item's normal text indentation, before `Expected result:` or
  `Checks:`. It declares work the harness gives to workers, rather than relying on the holder to add it to the plan:

  ```text
  [ ] 2.1 Update the reference files
      Worker steps:
      - W1 Add the rows of the three new log events
        Files: docs/log.md
        Check: grep -q worker_step_given docs/log.md
      - W2 Add the two keys to the example configuration
        Files: config/agents.example.toml
        Check: grep -q steps_per_task config/agents.example.toml
        After: W1
  ```

  Each step starts with `- W<n>` and a nonempty title. Numbers are unique within the item, from 1 to 65535,
  without leading zeros; they need not be consecutive. Each step needs one nonempty `Files:` line naming
  repository-relative paths and one nonempty `Check:` command or `exists PATH` check; `reviewer` is refused.
  Put these fields deeper than the step heading. Optional `After: W1, W2` names earlier steps of the same item;
  it cannot name a later step or a step of another item. Steps without dependencies may run independently.
  There is at most one block per item. The block ends at the first nonblank line indented less than its
  `- W` lines; the item's `Expected result:`, `Checks:` and `Share:` labels also end it.

  `agent run` refuses an unreadable block with its line number in the whole task list and the reason, before
  starting work. A daemon reading a list it already holds instead leaves an unreadable block as text and logs
  `worker_steps_unread` once, so an existing team keeps running. Before the item's first run the harness seeds
  stage `1. Worker steps` in its plan; see [the plan guide](plan.md). A seeded step must keep its number and title,
  or be given up with `[-]` and a reason. A run reporting `STATUS: DONE` that drops or renames one is sent back.

  Good worker steps: a documentation or `changes/next.md` line; a new test written from a description that names
  its cases (the RED commit that holds it stays the holder's); a mechanical edit (a rename, a regenerated golden
  file, a prompt text, a catalogue entry); a read-only fact check, whose `Files:` names what the worker reads and
  whose `Check:` is a command that shows the fact: the worker commits nothing and its answer reaches the holder as
  a report. Never a design choice, and never a step whose check is `reviewer`.
- **`Share: TEXT`** — an indented line inside an item (spaces or tabs), after the item line. The text after the label,
  trimmed, is one share of the item, and the shares keep the order of the lines. The line also stays in the item's
  description and parts, where the holder reads it. A line with no text after the label is no share and no error.
  `TaskList::shares` gives the texts of an item's shares. The daemon hands the shares to members in a later part of
  the shares task. A share is named `ITEM#N`, such as `2.1#2` for the second `Share:` line of item 2.1. Example:

  ```text
  [ ] 2.1 Rewrite the merge step
      Expected result: about 300 lines.
      Share: check every file:line claim of this item against main and list the wrong ones
  ```

  No `Share:` line makes a list invalid: the parser never fails on one.
- **`Produces: task-list PATH`** — an indented line inside an item (spaces or tabs), after the item line. It names
  a task list the item produces: the kind `task-list` and one path, relative to the repository root. Like a
  `Share:` line it also stays in the item's description and parts, where the holder reads it, and the parser
  never fails on one: a stored list keeps loading even when its `Produces:` line is invalid.
  `TaskList::produced` reads and validates an item's line on demand and reports a `ProducedError` naming the
  physical line of the fault. Only the kind `task-list` is known; an item has at most one `Produces:` line;
  the path is relative, without `.` or `..` segments, at most 256 bytes, ends in `.md`, and does not reach
  `AGENTS.md`, `CLAUDE.md` or `.github/` (reusing the `Allow:` rules). `agent run --check -f FILE` runs
  `check_like_run` over a file — parsing, suspect item lines, every item's `Worker steps:` block, and every
  item's `Produces:` line — without the daemon and without starting anything: it prints
  `task list ok: N features, M items` on success or the error, and exits with status 0 or 1. Example:

  ```text
  [ ] 2.1 Write the task list for the export feature
      Research the formats and write the items into docs/export-task-list.md.
      Produces: task-list docs/export-task-list.md
  ```
- **The parts** — `Expected result:` and `Checks:`, each **alone on its line, at the same indentation as the item's
  first line of text**, start a part that runs to the next label or the end of the item. A label elsewhere —
  with text after it on the line, deeper or shallower, in a bullet, in another case — is ordinary text. A part with no
  text, and a label used twice in one item, are errors. The two parts may come in either order and are both optional.
  `Item::expected_result` is what the reviewers check the pull request against; `Item::checks` is what they run.
  `Item::requirements()` numbers them for the agent that does the item: the top-level bullets of `Expected result:` are
  `R1`, `R2`, ... (a nested bullet stays inside its `R`), the lines of `Checks:` keep their `K1`, `K2`, ... and a check
  line with no `K` gets the next free number; an item with no such part has one requirement, `R1`, its title. The
  plan's `For:` line names them ([`plan.md`](plan.md)).
- **`## Acceptance`** — an optional section after the last item, opened by `## Acceptance` at column 0. From there to
  the end of the text only blank lines and `- <name>: <command>` lines are allowed; anything else, including a second
  section or a feature, is an error naming the line. Before the first feature the heading is ordinary brief text, so
  every task list stored before the section existed reads as before. Each check's name follows the rules file's check
  name rule (1 to 40 characters of `a-z`, `0-9` and `-`, starting with a letter or digit) and its command runs as
  `sh -c "<command>"` with the default ten-minute timeout and `on_fail = "ask_human"`. The checks are frozen when
  `agent run` starts the team and run at acceptance after the rules file's `before_task_closes` checks. `agent run`
  refuses a section when the rules file sets `[repo.stages] task_checks = false`, and refuses a check whose name the
  rules file's `before_task_closes` already uses. Two checks of the section may not share a name either; the second is
  refused naming its line. An empty section is still a section: it is refused when `task_checks = false` and makes the
  team accept at its end even when the rules file lists no closing checks. Example:

  ```text
  1. Fix the typo
  [ ] 1.1 Fix the README typo
      Correct the typo in the title.

  ## Acceptance
  - docs-build: make docs
  - links: sh tools/check-links.sh
  ```

Line ends may be `\n` or `\r\n`, the last line needs no newline, and a byte order mark at the start of a file is
ignored. A text may be 1 MiB at most.

## Errors

Every error but the first two carries the number of its line, counted from 1 over the whole text (the byte order
mark, blank lines and the coordinator line count). The first fault in the text is the one reported. `TaskListError`:

| Variant | When |
|---|---|
| `Empty` | nothing in the text but blank lines, or only a `Coordinator:` line |
| `TooLarge` | the text is over 1 MiB |
| `InvalidTier` | an item's `Tier:` value is empty or unknown |
| `DuplicateTier` | an item contains a second column-zero `Tier:` directive |
| `InvalidAllowance` | an `Allow:` header has invalid or unsafe syntax; the error names its line and pattern |
| `ShortDescEmpty` | the `Short desc:` line has no text; the error says to give it some or remove it |
| `ShortDescTooLong` | the `Short desc:` text has more than 70 characters; the error gives its length |
| `ShortDescTwice` | the header has a second `Short desc:` line; the error gives the line of the first |
| `InvalidCoordinator` | the `Coordinator:` line has no valid name |
| `FeatureNumber` | the number of a feature is `0`, has a leading zero, or is over 65535; `NumberProblem` says which: `Shape` (not digits, or a leading zero) or `Range` (`0`, over 65535) |
| `FeatureWithoutTitle` | `N.` with no title |
| `DuplicateFeature` | a feature number is used again (the first line is in the error) |
| `MalformedItem` | a line at column 0 inside a feature that starts with `[` is not a valid item line; `ItemProblem` says why: `BadMark` (not `[ ]` or `[x]`), `NoSpaceAfterMark`, `BadId` (the item number is invalid), `MissingTitle` |
| `ItemBeforeFeature` | an item (`[ ]` or `[x]`) before the first feature; other lines starting with `[` in the brief are text |
| `ItemInOtherFeature` | `2.1` under feature 1 |
| `DuplicateItem` | an item number is used again (the first line is in the error) |
| `MalformedDependsOn` | `Depends on:` is not `none` or feature numbers; the `NumberProblem` of the first word that is not one, none when there is no word |
| `UnknownDependency` | `Depends on:` names a feature that is not defined earlier (itself included) |
| `MisplacedDependsOn` | `Depends on:` after an item, or a second one |
| `TextBeforeItem` | an indented line in a feature before its first item |
| `UnexpectedLine` | a line at column 0 inside a feature that is not a feature, an item or `Depends on:` — indent it under its item |
| `DuplicatePart` | a label twice in one item (the line of the second) |
| `EmptyPart` | a label with no text after it |
| `AcceptanceLine` | a line of the `## Acceptance` section that is not blank and not `- <name>: <command>` |
| `InvalidAcceptanceCheck` | a `- ...` line of the section is not `- <name>: <command>`, or its name or command is invalid |
| `DuplicateAcceptanceCheck` | two checks of the section have the same name; the error gives the line of the second |

`TaskList::produced` validates an item's `Produces:` line on demand and reports `ProducedError`; every variant
names the physical line of the fault:

| Variant | When |
|---|---|
| `Duplicate` | an item has a second `Produces:` line (the first line is in the error) |
| `Syntax` | the `Produces:` line is not `Produces: <kind> <path>` (empty, missing path, or extra words) |
| `UnknownKind` | the kind after `Produces:` is not `task-list` |
| `PathTooLong` | the path is longer than 256 bytes |
| `InvalidPath` | the path is not a valid relative repository path (absolute, empty segment, `.` or `..` segment, or control character) |
| `NotMarkdown` | the path does not end in `.md` |
| `ProtectedPath` | the path reaches `AGENTS.md`, `CLAUDE.md` or `.github/` |

## What the parser gives

```text
TaskList { allowances: Vec<TaskAllowance>, coordinator: Option<AgentName>, brief, features }
Feature  { number, title, depends_on: Vec<feature number>, items }
Item     { id: ItemId, title, mark: Open | Done, description, expected_result: Option, checks: Option }
TaskList { ..., acceptance: Vec<StageCheck> }
```

`TaskList` is made only by `parse`, so its parts are consistent: unique numbers, every item in its feature, dependencies
only on earlier features. It does not know which features are merged — that is progress, kept in the state (item 2.2) —
and it is not persisted: the state stores what it needs from it.

## Approved split plans: core format

Only the coordinator requests a split, in one questions file with the full proposed verdict as an example in the
question. The human approves the whole plan using the form below. `agent answer` reports the recorded parts, or
explains why none were recorded. An ordinary `ok` does not approve the example implicitly.

Inside `**Verdict:**`, write `split` on its own line immediately followed by one fenced `json` object:

````markdown
**Verdict:**
split
```json
{
  "parent": "1.1",
  "parts": [
    {
      "title": "Draft the guide",
      "delivers": "A guide with worked examples",
      "checks": "A reviewer follows each example",
      "depends_on": []
    },
    {
      "title": "Publish the guide",
      "delivers": "The reviewed guide in the release bundle",
      "checks": "The release bundle contains the guide",
      "depends_on": ["a"]
    }
  ]
}
```
````

An `estimate` is `{"amount": N, "unit": "text"}` with a nonnegative number and a nonblank unit, and a scope
`reason` is nonblank: they are checked wherever they are read — a proposal, a verdict, a stored plan — and a verdict
with `{"amount": -7, "unit": " "}` is refused as a JSON error.

The fields shown above are required; additional fields are errors except the optional `estimate` and `tier`
fields described below. There must be 2–26 parts, each with a nonblank title,
deliverable and checks. Checks are criteria for any independently deliverable work, not necessarily code or tests.
Keys are assigned in declaration order: the example's parts are `1.1a` and `1.1b`. Dependencies name single lowercase
letters within that plan. Forward references are allowed; duplicate dependencies, unknown parts and cycles are errors.
The reader rejects the whole invalid plan and retains its cause; it never returns some of its parts.
Only the exact marker and JSON fence begin an explicit approval. A free answer such as `split` or
`please split into two parts` carries no recorded plan. `ok` does not copy a proposal from the recommendation.

The task-list parser still accepts only two-number item IDs such as `1.1`; lettered part identities belong to the
stored split plan. Existing items, branch names, rounds and histories keep their identities. The pure core decision
returns unmerged parts whose dependencies have all merged, in declaration order; only all parts merged permits
completion of the parent. The current working round becomes part a and keeps its original names; its first part
must have no dependencies. Each later part gets its own round, branch and pull request, assigned to the same team
through its usual assignment process. The daemon picks the first dependency-ready part in declaration order.
Its prompt identifies that part's deliverable and checks, excludes the other parts, and names earlier merged pull requests. The parent stays
open until every part merges, including with `--no-merge`. Plans and part progress survive daemon restarts.
`agent status` lists every part as done, in progress, waiting for named dependencies, or to do.
Each part's pull request and `agent status` also identify the original item and part letter, sibling pull requests,
approval authority (`harness` or `human`), requested tier and assigned executor. Older plans without provenance
say `not recorded`; an omitted tier still means `normal`.

If nobody in the team meets the tier, the harness writes one questions file for the lead and the part waits.
The answer is sent to the lead using the usual answer flow; it does not permit using a lower-tier agent.
The question is not repeated after an answer or daemon restart. Suitable staffing releases the wait.
The one-open-team-per-agent rule remains unchanged.


### Coordinator proposal form

The coordinator writes `split-proposal-<item>.json` in its task directory under `AGENTS_HOME`, then ends its run
with a standalone `SPLIT: <item>` before the final `STATUS: SLEEPING`. Only the coordinator submits a proposal for
approval. A solo task's proposal is refused and the human is told. A member using this file and marker protocol sends its request to the coordinator through the bus;
no human question is created for that request. Members may also send their complete proposal directly to the
coordinator. All paths use one proposal and one decision, rather than separate member and coordinator questions.

A proposal is a raw JSON object with `parent`, `scope` and `parts`. Parts have the same fields as an approving
verdict, plus a required `estimate` and an optional `tier`:

```json
{
  "parent": "1.1",
  "scope": {"kind": "unchanged"},
  "parts": [
    {"title":"Draft the guide","delivers":"Worked examples","checks":"A reviewer follows them","depends_on":[],"estimate":{"amount":12.5,"unit":"pages"},"tier":"investigator"},
    {"title":"Publish the guide","delivers":"A release bundle","checks":"The guide is in the bundle","depends_on":["a"],"estimate":{"amount":2,"unit":"pages"}}
  ]
}
```

`amount` is a nonnegative JSON number, including fractions; `unit` is nonblank text, such as `lines`, `pages`
or `images`. Numeric strings are rejected. `tier` is `investigator`, `normal` or `worker`; omission means
`normal`. Approved human verdicts and stored plans may omit both new fields and keep their previous meaning.
When supplied in a verdict, these fields are retained with the approved plan. This part does not change assignment.

`scope.kind` is `unchanged`, or `less`, `more` or `different` with a nonblank `reason` explaining the change.
Unknown fields and values are rejected. The text reader uses the questions-file size bound.

The pure policy approves only a whole valid plan with checks on every part, no dependency cycle, an independent
first part, and no estimate above `[split] part_limit` in the supplied repository unit. Forward references that
form no cycle are allowed. It returns distinct faults — a first part with a dependency, an unknown or repeated dependency, an empty title or
deliverable, the wrong number of parts, missing checks, a cycle, an estimate above the limit, input that does not
read — naming the affected part and, where there is one, the dependency. Units are compared ignoring case, spaces and
a plural `s`. A fault is sent back while corrections
remain; otherwise a human decision is requested. A structurally valid scope change also needs a human decision.
The daemon approves an unchanged valid proposal without a human question and records all parts atomically.
It queues the coordinator to deliver part a in the existing round. A faulty proposal queues a correction prompt
naming the fault and affected part; replace the file and submit again. `[split] corrections` limits these
send-backs, with zero asking immediately. A valid resubmission can still be approved after the budget is used.
`[split] unit` supplies the repository unit, defaulting to `lines`; `[split] part_limit = 0` disables comparison.

A valid scope change, or a fault after the budget, writes one questions file with the failed condition, the
submitted proposal and an approving `split` verdict example. The example omits the proposal-only `scope` field.
The human can approve the complete plan or answer with instructions, using the existing answer workflow.
Saved pending input is decided after a restart; corrections are not counted again and an existing question is
not duplicated. Each outcome is recorded as `split_decision` in history and the daemon log.

## Approved split parts: execution, replacement and external delivery

Each part of an approved split executes in its own daemon round. When an approved part is ready to start, the daemon
chooses its assignee following pure handover and capability rules:
1. The member who held the previous round gets the next part, provided the member is available and qualified.
2. If the previous member is stopped, failed or handed over, a qualified agent from `[replacement] agents` is chosen in configured order, including an agent outside the crew. The replacement must meet both the part's tier and the previous holder's tier.
3. In `auto` mode, if no configured replacement is available, the coordinator serves as fallback if available and qualified. In `lead` mode the coordinator is the only fallback.
4. If the policy offers no fitting candidate, the human is asked once in a questions file (`notice-tier-question.md`). A fitting candidate that is busy waits without a capability question. In `off` mode a stopped previous holder has no fallback.

When an external or already merged pull request of the same repository delivers the work of a split part, the
coordinator can report it with standalone `DELIVERED: #N` in its final message. The daemon accepts the delivery if
the pull request is merged and its head is either the assigned task branch or the current split part branch, advancing the
item to the next part or marking it done if all parts have merged. PRs that are unmerged, closed without merging,
belong to a foreign repository, or use an unrelated head branch are refused with a diagnostic reason sent to the lead.
