### New features
- [agent] A supervisor with the permission `revive` restarts a daemon that stays silent, through the host helper, and always tells you.
- [agent] [agent-core] A supervisor's `wake.md` lists the human's documents with their first heading, size and changed mark, reading a project's documents from its clone.
- [agent] with the permission `revive` restarts a daemon.

### Configuration
- [agent-core] new: `[repo] supervisor_documents` (default empty) in a rules file and `[supervisors.NAME] documents` (default empty) — Markdown files your supervisors read besides `AGENTS_HOME/supervision/documents/`.
