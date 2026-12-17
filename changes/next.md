### New features
- [agent] [agent-core] [agent-runtime] Before a round goes to its review, a worker can check its diff against the repository's checklist and tell the lead what is missing, such as a config key without its docs.

### Configuration
- [agent-core] new: `[repos.<name>.checks] worker_checklist` (no default; absent = off) — a file of the repository with the checklist a worker runs on a round's diff before the review.
- [agent-core] new: `[workers] checklist_minutes` (default `15`) — how long publication waits for the checklist report before it goes on without it.
