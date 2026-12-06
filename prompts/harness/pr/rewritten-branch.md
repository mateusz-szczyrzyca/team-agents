# YOUR WORK IS NOT PUBLISHED: YOU REWROTE A PUSHED COMMIT

You ended your turn with `STATUS: DONE`. The harness could not publish your branch `{{branch}}`: {{reason}}

Your branch no longer contains the commit the harness pushed to `origin`: a pushed commit was rewritten (amended, rebased or reordered), and the harness could not put your later commits back on top of the pushed branch by itself. Do it yourself, in your worktree (do not switch your worktree to another branch), keeping your files as they are:

1. Start from a clean worktree: commit your open changes first, so that `git status --short` shows nothing.
2. `git fetch origin {{branch}}` brings the pushed head of the branch.
3. `git reset --soft origin/{{branch}}` puts your branch back on the pushed head and keeps all your files as they are now, staged.
4. `git commit -m "<what your rewrite changed>"` records the difference as one new commit on top of the pushed head.
5. Never force-push, and never rewrite a commit that was pushed.
6. Check with `agent gate` that the gate passes and end your turn with `STATUS: DONE`. If you cannot make it pass, say why and ask with `STATUS: QUESTIONS`.

Do not push, and do not open or update the pull request: the harness does both when the gate has passed.
