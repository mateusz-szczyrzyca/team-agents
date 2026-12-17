# Your gate ended: failed — a worker reads its log

The gate you asked for at `{{head}}` failed after your run ended. Its full output is `{{log}}`. A worker reads
it now and reports the failing tests and checks to you as request H{{request}}: call `wait_for_message` for its
report (up to 10 minutes) before you read the log yourself. If no report comes, read the log with `grep -n` or
`tail`, never whole. Then fix what failed, commit, and run `agent gate` again.
