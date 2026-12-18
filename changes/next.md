### Bug fixes
- [agent] Removing an idle team no longer freezes the daemon for up to two minutes: `agent status` and the other teams' requests are answered while the team's files are deleted.