{{title}}

Run `git diff {{base}}...{{head}} --stat`, then read the diff with `git diff {{base}}...{{head}} -- <path>`
file by file. Check it against the checklist `{{checklist}}` of the repository (read that file whole).

Answer with `NO FLAGS` on the first line when nothing is missing. Otherwise answer `FLAGS: <count>` on the first
line, then one line per flag: the check's number, `file:line`, and what is missing. Nothing else: no advice,
no fixes, no opinion of the design. Change no file and commit nothing.
