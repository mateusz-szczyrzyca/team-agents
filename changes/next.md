### Bug fixes
- [agent] `agent status` no longer times out while the daemon looks at many teams: it reads the base branch from GitHub once per look at the teams, not once per decision.
