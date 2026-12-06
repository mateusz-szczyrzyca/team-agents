Commit {{commit}} changes production code, and no `RED:` commit with the failing test comes before it in this round. TDD-1 wants the test first: put the failing test and its stub in a `RED:` commit, then the code in a later commit. Do this now:
- If the round's commits are not pushed yet, rewrite the round's own history so that the `RED:` commit with the test comes before the code, and check it with `git log --oneline`.
- If a commit of the round is already pushed, do not rewrite it: add a `RED:` commit with the test that fails without the code, and say in your reply that the history was not rewritten.
- If a test first is not possible for this change (layout, wording of a prompt, a line of configuration), say why in a commit message as `Test-First: not possible — <reason>`.
Exploring before the commit is allowed: what was never committed is not judged.
