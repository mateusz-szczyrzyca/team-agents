## Merge conflict on pull request #150

Pull request #150 was approved by both reviewers, but GitHub refuses to merge it: it conflicts with `main`. This
is conflict pass 1 of 3 for this round. Do this on your branch `agents/claude-1/task-1-1.1`, in your worktree:

1. Fetch the base: `git fetch origin main`.
2. Merge it into your branch: `git merge --no-ff origin/main`. Do not rebase and do not force push.
3. Resolve every conflict. Keep what your item asks for; take the base's side where the base is the newer one.
4. Do not change versions, `Cargo.lock` or `WhatsNew.md`; the harness does. It raises the versions, updates
   `Cargo.lock` and writes the entry of your pull request when it merges the pull request. Your lines for it stay in the
   fragment file you already wrote.
5. Commit the merge with a message that says the base was merged and why.
6. Run `agent gate`. It must pass at the tip of your branch, on a clean tree. If it fails, fix the cause, commit the fix
   and run `agent gate` again.

End with `STATUS: DONE`. If you cannot resolve a conflict, do not guess: end with `STATUS: QUESTIONS` and name the
files that conflict.
