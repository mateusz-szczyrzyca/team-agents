### Enhancements

- [agent-runtime] A sandboxed run that changes its CLI's settings, hooks or MCP servers is stopped as failed and the change is undone.
- [agent-runtime] **Action:** To change an account's protected CLI settings intentionally, finish all runs using those settings, remove their matching JSON records under `records/cli-settings-trusted/` (each names its settings root), then edit the settings before starting another sandboxed run.
- [agent-runtime] Ordinary Claude synchronization no longer fails settings checks: five documented sync and cache paths are left untouched, while neighboring plugin and skill files remain protected. Partial repair shares the settings scan limits across children and stops on comparison errors.
