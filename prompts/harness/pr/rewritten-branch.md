# YOUR WORK IS NOT PUBLISHED: YOU REWROTE A PUSHED COMMIT

You ended your turn with `STATUS: DONE`. The harness could not publish your branch `{{branch}}`: {{reason}}

A commit you pushed earlier was rewritten — its message changed but its tree (the files it holds) stayed the same. The harness re-grafted the commits after it onto what was pushed, so your work is published.

However, if a pushed commit's tree changed (the files are different), the harness cannot publish your work automatically. Check whether the rewrite was intentional. If it was, say so in your questions file and wait for the human. If it was not, fix your branch so that every commit that was pushed stays as it was — do not rewrite commits that were already pushed — then commit any new work on top and end with `STATUS: DONE`.

Do not push, and do not open or update the pull request: the harness does both when the gate has passed.