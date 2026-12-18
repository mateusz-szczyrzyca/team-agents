### Bug fixes
- [agent] [agent-core] [agent-runtime] A worker's run that lasts past `[workers] seconds` is stopped when it gets there and its request goes to another worker; before, the limit was only judged after the run ended, so a run that never ended was never stopped.
