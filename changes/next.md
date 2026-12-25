### New features
- [agent] [agent-core] Supervisors with `checks = "test_changes"` may answer checks questions about changed tests only. Each accepted allowance names its supervisor in `agent status` and notifies the human.

### Configuration
- [agent] [agent-core] changed: `[supervisors.NAME] checks` (default `"none"`) — `"test_changes"` now permits answers to checks questions containing changed tests only; each allowance notifies the human.
