### New features
- [agent] [agent-core] A plan step that changes only documentation files goes to a worker by itself, without "By: worker"; the files are set by the repository's worker_paths.

### Configuration
- [agent-core] new: `[repos.<name>.checks] worker_paths` (default `[]`, off) — path patterns of the files a worker may change alone; a plan step whose files all match is given to a worker even without "By: worker".
