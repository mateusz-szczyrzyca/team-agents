### Configuration
- [agent-core] new: `[supervisors.NAME]` (default none) — a supervisor: the keys of an investigator plus `permissions` (default `[]`, read only) and `checks` (`"none"` or `"test_changes"`, default `"none"`); requires `[control] require_token = true` and `[sandbox] mode = "full"`.
