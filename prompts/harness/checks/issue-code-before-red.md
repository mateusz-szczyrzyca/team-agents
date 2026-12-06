Commit {{commit}} changes production code, and no `RED:` commit with the failing test comes before it in this round. TDD-1 wants the test first: put the failing test and its stub in a `RED:` commit, then the code in a later commit. Do this now:
- If the round's commits are not pushed yet, rewrite the round's own history so that the `RED:` commit with the test comes before the code, and check it with `git log --oneline`.
- If commit {{commit}} is already pushed (the pull request has it), do not rewrite the history: add a `RED:` commit with the test that fails without the code, after the code, and say in your reply that the history was not rewritten. A `RED:` commit after pushed code is what clears this issue.
- If a test first is not possible for this change (layout, wording of a prompt, a line of configuration), say why in a commit message as `Test-First: not possible — <reason>`.
Exploring before the commit is allowed: what was never committed is not judged.
