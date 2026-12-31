---
name: team-agents-task-files
description: Writes task files (task lists) that a team-agents team can carry out without asking - a strict, short spec with the design decided, facts checked on a named baseline commit, items sized and split before coding, exact tests, worker steps and allowances. Use when preparing work for a team (`agent run -f <file>`), when splitting a large feature into tasks and items, when re-checking an old task file against today's main, or when a team's questions show that a task file was unclear.
---

# Writing team-agents task files

A task file is the only thing a team gets. Members are models of mixed strength; whatever the file leaves open they
will decide differently, ask about, or get wrong. So the file decides the design, proves its facts, sizes every item,
and names every test. The syntax is in `docs/task-list.md` (a summary: the team-agents-use skill, `references/task-file.md`);
this skill is about writing a good one.

## First steps

1. Know the goal and the owner's decisions. Write them down as decisions, never as "yours to choose".
2. Pick the baseline: `git rev-parse --short HEAD` of an up-to-date `main`, and the crate versions of that commit.
3. Read the code you are about to describe. Every claim of the file about the code gets a `path:line` you checked on
   that baseline (a function, a struct, a test, an enum variant). No fact from memory.
4. Estimate each item by measuring similar merged PRs (see "Sizes"), then split.
5. Write the file from [references/template.md](references/template.md). Check it with the list at the end.

## The shape

```text
Short desc: <at most 70 characters>
Allow: <path>                                   only when an existing test or protected path must change

# <Title>

<brief: why, the baseline, the rules for this task, the design>

1. <Feature>
Depends on: none
[ ] 1.1 <Item title>
    Worker steps:
      - W1 <a step a worker does alone>
        Files: <paths>
        Check: <command>
    Facts on the baseline: <path:line facts this item needs>
    Expected result:
    - R1 <one behaviour, stated so a reviewer can check it>
    Tests (new, RED first, in <file>):
    - `<exact_test_name>` — <what it sets up and asserts>
    Size: estimate ~<n> changed lines outside tests. Limit <m>.
```

Format traps that silently break a file:
- An item is `[ ] N.M Title` **at column 0** under a feature `N. Title` — never a heading (`### Item 1.1`) or a
  bullet. After `agent run`, `agent status` must list `item 1.1`; if it does not, the file had no items.
- A numbered list at column 0 in the brief (`1. first`) starts a feature. Indent it or use `-`.
- `Allow:` lines count only at column 0 right after `Short desc:`, before the brief. They are also stripped from what
  members read: repeat the allowed paths and the exact allowed change under the task's rules.
- `Depends on:` belongs to features. Items of one feature run one after another; independent work goes into features
  of its own so that it runs in parallel.
- `Expected result:` and `Checks:` alone on their line, at the item's text indentation; anything else is plain text.

## Deciding the design

- One behaviour per item. State it as requirements `R1`, `R2`, … that a reviewer can check against the diff.
- Give exact names: types, enum variants, catalog entries, log events, config keys with section, default and bounds,
  file names. Follow the naming conventions already in the code (check an existing sibling first).
- Say what happens on failure and on restart; say what a repository without the new keys does (exactly as today).
- Compatibility is part of the design: a new persisted field is optional, with a fixture of today's format and a
  test that it loads (and, for the state, saves byte for byte). A new reply field is optional too.
- Name the docs to update (`README.long.md` section, `docs/configuration.md`, `config/agents.example.toml`).

## Tests

- Name every new test and its file, and say what it sets up and asserts. Tests are written first (RED).
- Include the "nothing changes without the new keys" test and the compatibility test.
- List the existing tests the task may change, with the exact line, and nothing else. Any other existing test a
  change breaks: the member stops and asks. Do not plan changes to what an existing test checks; that is the
  owner's decision, asked before the file is written.
- Tests that load the machine (loops, many processes) run under the test lock, in short batches.

## Sizes

- Count with the PR-1 command (the `team-agents-develop` skill). Measure two or three merged PRs of the same kind and
  base the estimate on them, plus about 50 %.
- Plan each item well under the item limit the owner set (for example 500 changed lines outside tests); the hard
  maximum per PR is the owner's (for example 1000).
- Known underestimates: an item that adds a **new held state**, a **question or sidecar flow**, or **restart
  recovery** has come out 70–80 % over. Estimate such an item high and split it before coding: one item for the
  parser and the state, one for the routing and the behaviour.
- A task with more than about 1500 lines in total is several task files, each of a few items, with `Depends on:`.
- Big or uncertain designs get a research round first (an investigator checks the facts and the approach).

## Work for every member

- Spread the items so that several members work at once: independent items in separate features.
- Give every item worker steps: the `changes/next.md` line, docs lines, a mechanical edit, a read-only fact check.
  Never a design choice as a worker step.
- Never plan work for a member who has no item: the harness stops a run outside an open round.

## Repository conventions to repeat in every file

- The publication mode. In `per-item` mode: a PR raises no version and does not edit `WhatsNew.md`; it writes its
  WhatsNew lines to `changes/next.md` (give the exact line in worker step W1).
- The run environment: the sandbox, where logs go (not `/tmp`), and "if git, cargo, the gate or the bus fails in a
  way that looks like the sandbox, stop and ask with the exact command and its output".
- No new dependency, no change of `agentbus/` unless the task is about it.
- A loop that runs tests many times (a flaky test's proof) runs under `tools/test-lock.sh`, in batches under ten
  minutes, with bounded load: the machine runs one test run at a time.
- Give no work to a member without an open round of its own: the harness stops a run outside a round.

Not only code: a task may be research, a document, a report or another repository. The same rules hold (decided
scope, checked facts, a check per item); see `docs/examples/task-list-research.md`.

## Before you hand it over

- [ ] Baseline commit and versions named; every `path:line` checked there.
- [ ] Every item at column 0, under a feature; `Depends on:` only where needed.
- [ ] Each item: requirements, exact tests with files, facts, worker steps, size estimate and limit.
- [ ] Existing tests the task may change listed exactly (and as `Allow:` when the path needs it).
- [ ] Nothing left "for the member to decide".
- [ ] After `agent run -f <file>`: `agent status` shows the team with its items; `agent run` printed every allowance.
- [ ] When a team's questions show the file was unclear: answer, then fix the file for the next task of its kind.
