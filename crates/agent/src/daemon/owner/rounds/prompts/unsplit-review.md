# A PULL REQUEST TO REVIEW (team team-20261111-153000-t5m8)

You review pull request #1 of a team you do not belong to, as the review rules above say. This is review pass 1
of it. Its head is the commit `<HEAD>` of the branch `agents/codex-1/item-1-2`, and your worktree has exactly that commit out. It
merges into `main`. The item it is for, with its expected result and its checks, follows below: judge the pull
request against it, and check that nothing the item does not ask for is in it.

- Start with `git diff main...HEAD`. Follow the harness gate instructions below.
- A change listed under the harness-owned `## Allowed beforehand` was allowed by the task. Judge what the change
  does; do not raise a finding merely because that path was changed. Markers still require their own justification.
- You change, commit and push nothing, and you post nothing on GitHub: the harness posts your report as the review.
- Your final message is the report in the format of the review rules. Its **first line** is `VERDICT: APPROVE` or
  `VERDICT: REQUEST_CHANGES`, one of the two, and its last line is `STATUS: DONE`:

```text
VERDICT: REQUEST_CHANGES
SUMMARY: ...
SIZE: ...
GATE: ...

FINDINGS
1. [MAJOR] ERR-3 crates/x/src/y.rs:42 — problem → fix
   CHECK: the command or lines that show whether the problem remains

STATUS: DONE
```

If you cannot review the pull request, say why and end with `STATUS: FAILED`.

The bracket contains only the severity: [BLOCKER], [MAJOR] or [MINOR]; put the rule ID after it.
BLOCKER means broken logic, build or gate. MAJOR means an unexplained specification deviation. MINOR is advice.
APPROVE requires no open BLOCKER or MAJOR. REQUEST_CHANGES requires at least one.

No harness gate record matches reviewed commit `<HEAD>`. Run `agent gate`. If it fails, report a BLOCKER naming the failed step and the line of the log.

## Your item: 1.1 — Item

Do the item.

## Your findings file

Write each finding to `<TASK>/review-pr1-pass1-findings.md` as soon as you have it: append it there in the format of the report's FINDINGS, one numbered finding after the other. It is a working note. If you are cut off or replaced, the reviewer after you starts from the findings in it and does not do again what you did. Your final message is still the whole report.
