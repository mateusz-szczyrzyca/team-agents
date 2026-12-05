# YOUR WORK IS NOT PUBLISHED: YOU REWROTE A PUSHED COMMIT

You ended your turn with `STATUS: DONE`. The harness could not publish your branch `{{branch}}`: {{reason}}

A commit that the harness had already pushed to `origin` was rewritten, and its files changed, so the harness cannot put your later commits back on top of the pushed branch by itself. Do it yourself, in your worktree (do not switch your worktree to another branch):

1. `git fetch origin {{branch}}` brings the pushed head of the branch.
2. Put the commits you made after the pushed commit on top of `origin/{{branch}}`: `git rebase --onto origin/{{branch}} <the commit your branch was based on> {{branch}}`, or cherry-pick those commits one by one onto `origin/{{branch}}`. A commit that was pushed must stay as origin has it.
3. Never force-push, and never rewrite a commit that was pushed.
4. Check with `agent gate` that the gate passes and end your turn with `STATUS: DONE`. If you cannot make it pass, say why and ask with `STATUS: QUESTIONS`.

Do not push, and do not open or update the pull request: the harness does both when the gate has passed.
