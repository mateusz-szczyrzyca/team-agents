### Bug fixes
- [agent-core] A checks answer saved right after a run read the questions file with `cat` (or with `2>&1`, `2>/dev/null`, `cd` on the same line) is taken; before, it was refused as the run's own answer and had to be saved again.
