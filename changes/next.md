### New features
- [agent] [agent-core] An item's first run starts with its task-authored worker steps in `.agent/plan.md`, ready for workers. A new item replaces the earlier item's plan; later parts of the same split item, fix passes and returns to an earlier item preserve the current plan. A run given a seeded plan is told to keep the worker stage and add its own stages.

### Enhancements
- [agent] [agent-runtime] Plan creation and unread worker blocks are recorded in the daemon history; older histories upgrade without losing records.
