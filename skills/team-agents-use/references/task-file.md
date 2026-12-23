# Writing a task file

Read this before `agent run <agents…> -f tasks.md`. The full reference is `docs/task-list.md` (the parser is
`TaskList::parse` in `crates/agent-core/src/task_list.rs`); two complete examples are
`docs/examples/task-list-code.md` and `docs/examples/task-list-research.md`. A plain text with no feature is valid
too: one round for the whole work, and no pull request.

## Shape

```text
Coordinator: claude-1
Short desc: Add the export command
Allow: Cargo.toml
Allow: tests/**/*.golden

The brief: everything before the first feature, read by every agent of the team.
    1. Indent numbered lists here, or use "-": a column-0 "1. x" starts a feature.

1. Export
Depends on: none
[ ] 1.1 Add `export --csv`
Tier: normal
    What to do, in indented lines.
    Worker steps:
    - W1 Add the command to the usage text
      Files: README.md
      Check: grep -q 'export --csv' README.md
    Share: check every file:line claim of this item against main and list the wrong ones
    Expected result:
    - `export --csv` writes one row per record.
    Checks:
    - K1. `cargo test -p app export` passes.
[x] 1.2 Already done

2. Import
Depends on: 1
[ ] 2.1 Add `import --csv`
    ...

## Acceptance
- docs-build: make docs
```

## Header (before the brief, column 0)

- `Coordinator: NAME` — only as the first nonblank line. `--coordinator` on the command line wins.
- `Short desc: TEXT` — one line, 1 to 70 characters, at most once; shown in `agent status` and notifications.
  With `-f`, write it here: `--short-desc` is refused for a file.
- `Allow: PATH` — one per path or glob the rounds may change that the checks before review would otherwise send to
  you (changed tests, protected paths). `*`, `?`, and a whole `**` component. Refused: absolute paths, `..`,
  and anything that could reach `AGENTS.md`, `CLAUDE.md` or `.github/workflows/` — so `*`, `**`, `**/*` and
  `*.md` as well. Allowances never permit lint suppressions, skipped tests or missing tests.
- Header lines are not part of the brief the agents read. If the agents must know a path is allowed, say it in
  the brief too.
- After the brief has started, these words are ordinary text.

## Features and items

- Feature: `N. Title` at column 0, `N` from 1 to 65535, no leading zero, unique.
- `Depends on: none` or `Depends on: 1, 3` — right after its feature line, at most once, only earlier
  features. The feature's items start after those features merged. Without it a feature waits for nothing.
- Item: `[ ] N.M Title` (or `[x]` / `[X]` for done) at column 0, inside feature `N`. **Not** a heading or
  bullet: `## [ ] 1.1 …` or `- [ ] 1.1 …` makes `agent run` refuse the list with exit 1.
- The description is the indented lines under the item, until the next column-0 line.
- `Tier: investigator|normal|worker` at column 0 inside an item: the minimum capability of the holder (default
  `normal`). An item nobody in the crew meets stays pending.
- `Expected result:` and `Checks:` — each alone on its line, at the item's text indentation. Top-level bullets
  of `Expected result:` become `R1`, `R2`…; lines of `Checks:` become `K1`, `K2`…. Reviewers check the pull
  request against them.
- `Worker steps:` — alone on a line at the text indentation, before the parts. Each step `- W<n> Title` with
  deeper `Files:` (repository-relative paths) and `Check:` (a command, or `exists PATH`; never `reviewer`), and
  optional `After: W1`. The harness seeds them into the holder's plan and hands them to the workers' pool. Good
  steps: a doc line, a test written from named cases, a mechanical edit, a read-only fact check. Never a design
  choice.
- `Share: TEXT` — an indented line: a piece of the item a free member does for the holder (named `1.1#1`, …).

## Acceptance (optional, last)

`## Acceptance` at column 0 after the last item; then only blank lines and `- <name>: <command>` lines (name: 1
to 40 of `a-z`, `0-9`, `-`). They run with `sh -c` after the rules file's `before_task_closes` checks, when every
item merged; a failure asks the lead's questions file (`a` reruns, `b` accepts). Refused when the rules file sets
`[repo.stages] task_checks = false` or already uses the name.

## Planning advice

- One item is one pull request. Keep it within the repository's PR size limit; a too-big item may be split by
  the coordinator, which you approve (see `questions-file.md`).
- In per-item mode items never share a PR: write coupled work as one item, or as a later feature with
  `Depends on:`. Items of one feature run one after another; put independent work in separate features so
  members can take it in parallel.
- Give each item exact checks (`K1` commands) and an expected result a reviewer can verify.
- Give workers small, checkable `Worker steps:`.

## When the file is refused

`agent run` names the line and the error (`docs/task-list.md`, "Errors"). Common ones:

| Error | Fix |
|---|---|
| lines that look like items but are not items | write `[ ] N.M Title` at column 0, or indent the line |
| `UnexpectedLine` | a column-0 line inside a feature: indent it under its item |
| `TextBeforeItem` | indented text in a feature before its first item: move it into the brief or an item |
| `ItemInOtherFeature` | `2.1` under feature 1: renumber |
| `UnknownDependency` / `MisplacedDependsOn` | name only earlier features; put the line right after the feature line |
| `ShortDescTooLong` | at most 70 characters |
| `InvalidAllowance` | narrow the pattern; protected files cannot be allowed here |
| unreadable `Worker steps:` block | each step needs `Files:` and `Check:`, deeper than `- W<n>` |
