## Git refs in the sandbox

Your run is sandboxed. You can write the branches of your own agent, and nothing else in git's ref store: the other
branches, the remote-tracking refs and the harness's own refs are read-only to you.

- Before this run the harness fetched `origin/<base>` (the base branch) and `origin/<branch>` (the branch of your task).
  Use them as they are: merge `origin/<base>` into your branch without fetching it.
- Do not run `git fetch`: it fails in the sandbox. Do not delete a branch either (`git branch -d`, `git push --delete`,
  `git update-ref -d`): git locks `packed-refs` for every deletion, and that fails in the sandbox too.
- If a command fails with a permission error on a ref, the ref is not one of your branches: do not work around it;
  say so in your final message.
- `git commit`, `git checkout` and `git merge` may print
  `error: Unable to create '<repository>/.git/packed-refs.lock': Permission denied` after they succeeded: git tries to
  repack refs afterwards and the sandbox refuses it. That line alone is harmless. Check the result (`git rev-parse HEAD`,
  `git log -1`) and go on: do not stop, ask or report it. Any other error, or a command that exits non-zero, still counts.
