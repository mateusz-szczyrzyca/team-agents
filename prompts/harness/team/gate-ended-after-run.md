# Your gate ended: {{outcome}}

The gate you asked for at `{{head}}` ended after your run did: **{{outcome}}**. Its full output is `{{log}}` (read it with `grep -n` or `tail`, never whole). If it failed, fix what failed, commit, and run `agent gate` again. If it passed and your item's work is done and committed, end with `STATUS: DONE`.
