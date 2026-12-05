# YOUR WORK IS NOT PUBLISHED: FOREIGN COMMITS ON `{{branch}}`

This branch must hold only this item's work, but `{{branch}}` carries commits from another item or a merge of a branch other than `origin/{{base}}`:

{{commits}}

Remove the listed commits (`git rebase --onto origin/{{base}}` or a new branch from `origin/{{base}}` with only your own commits; do not push — `git push` is done by the harness, not by you). Merge only `origin/{{base}}`. Then run `agent gate` and end with `STATUS: DONE`.
