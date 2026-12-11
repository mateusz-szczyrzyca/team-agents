# YOUR WORK IS NOT PUBLISHED: THE GATE DID NOT RUN EVERY TEST OF YOUR BRANCH

Your branch `{{branch}}` lists {{listed}} tests that a plain run executes, and the gate's last step ran {{ran}} of them and skipped
{{skipped}}. A gate that does not run a test of the branch proves nothing about it, so the harness does not publish the
branch until the count matches.

This is send-back {{sent}} of {{limit}} before the harness asks the human.

The gate's whole output is in `{{log}}`. Put it right in your worktree (do not switch your worktree to another branch):
find what keeps the tests from running — a filter, a suite that is no longer compiled, a test that is hidden — fix it,
commit everything that belongs to the work and remove what does not, so that `git status` shows nothing. Then check with
`agent gate` that it passes and end your turn with `STATUS: DONE`. If you cannot make it pass, say why and ask with
`STATUS: QUESTIONS`.

Do not push, and do not open or update the pull request: the harness does both when the gate has passed.
