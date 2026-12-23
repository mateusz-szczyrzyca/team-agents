# Task file template

Copy, fill every `<…>`, delete what does not apply. Lines in `[[…]]` are guidance for you; remove them.

```text
Short desc: <what the task is, at most 70 characters>
Allow: <path of an existing test this task must change — only if the owner allowed it>

# <Title>: <one line of what changes for the user>

Feature, test-first. Baseline: `main` at `<sha>` (<crate> <version> · …); every `file:line` below was checked there on
<date>. If a line moved, find it by the name given. Read first: <README.long.md section with line range>, <the
modules this task builds on>.

**One PR per item.** This repository runs with `publication = "per-item"`. A PR does NOT raise any version, does not
touch the version lines of `Cargo.lock` and does not edit `WhatsNew.md`; it writes the line of its worker step W1 to
`changes/next.md`.

Runs are sandboxed. `/tmp` is out of a run's reach: write logs to `"$TMPDIR"` or to your worktree's `build/`. If git,
cargo, the gate, `gh` or the bus fails in a way that looks like the sandbox or a limit, stop and ask the human in your
questions file with the exact command and its output. Do not work around it.

**Sizes.** Every item is planned below <limit> changed lines outside tests; the estimates already carry +50 %. An item
that will pass <limit> asks before it grows: split it rather than cut its tests.

## Rules for this task

- The existing tests this task may change: <path> (item <N.M>: <the exact change>; nothing else in that file, no
  assertion changed). Any other existing test that a change breaks: stop and ask the human.
- Without the new keys everything behaves exactly as today; every item has a test for it.
- No new crate. No change of `agentbus/`.
- Compatibility: every new field of `state.json` is optional (serde default, skipped when empty), with a fixture of
  today's state and a test that it loads and saves byte for byte. A new field of a socket reply is optional too.

## Why

<two to five sentences: the problem, who has it, what is wrong today>

## The design (decided)

<the configuration with every key, its default and bounds; the states and transitions; the names. No open choices.>

1. <Feature title>
Depends on: none
[ ] 1.1 <Item title: one behaviour>
    Worker steps:
      - W1 Create `changes/next.md` (or add to it) with a `### New features` heading and under it the line `- [<crate>] <what the user can do now>`.
        Files: changes/next.md
        Check: grep -qF '<a unique part of the line>' changes/next.md
      - W2 <docs or mechanical step>
        Files: <paths>
        Check: <command>
    Facts on the baseline: <`Type` (`path:line`), `function` (`path:line`), the test file and the helper to reuse>.
    Expected result:
    - R1 <behaviour, checkable in the diff>
    - R2 <failure and restart behaviour>
    - R3 <docs: README.long.md section, docs/configuration.md, config/agents.example.toml>
    Tests (new, RED first, in `<test file>`):
    - `<exact_test_name>` — <setup> → <assertion>.
    - `<a_repository_without_the_keys_behaves_as_before>`.
    - `<a_state_without_the_field_loads_and_saves_byte_for_byte>` (fixture `<state-before-x.json>`).
    Size: estimate ~<n> changed lines outside tests. Limit <m>.

2. <Independent feature: runs in parallel with 1>
Depends on: none
[ ] 2.1 <…>
```

## Splitting a large feature (example)

A feature that needs a new persisted state, a human question and restart recovery, estimated at 900 lines, becomes:

| Item | Content | Estimate |
|---|---|---|
| N.1 | the config keys, the state field with its fixture, the parser and validation; nothing acts on them yet | ~300 |
| N.2 | the behaviour: when the state is entered and left, the notice | ~350 |
| N.3 | the human question, its answer handling and the restart recovery | ~400 |

In `per-item` mode the items of one feature are taken in order, each after the previous one merged, so N.2 starts
from a base that contains N.1. Work that does not need N.1 goes into a feature of its own and runs in parallel.
