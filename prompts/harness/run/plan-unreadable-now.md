Your plan `.agent/plan.md` does not read: {{error}}
The harness reads it at every checkpoint and keeps nothing of it while it does not read. Fix the file now, before your next commit. A `Check: exists PATH` takes a path from the repository's root, never an absolute path.
