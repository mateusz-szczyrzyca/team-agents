Gate triage of {{task}} at `{{head}}`: read the log of a failed gate and report what failed.

The log is `{{log}}`. Its lines `full log: tasks/...` name the logs of the steps that failed; read those too,
under the same directory as `{{log}}`. Read them with `grep -n` and `tail`, never whole.

Report, in this order and nothing else:
1. `FAILED:` and the names of the steps that failed (fmt, clippy, tests, doc, census, ...).
2. One line per failure: the test name or the lint, `file:line`, and the first error line, as printed.
3. At most ten lines of the output that explain the first failure, copied exactly.
Do not guess a cause and do not propose a fix. Change no file and commit nothing.
