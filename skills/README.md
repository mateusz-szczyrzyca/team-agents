# Skills

Agent Skills for models that work *with* team-agents rather than inside one of its teams: a supervisor, a helper of
the human, a model asked to operate or fix an installation. Each directory is one skill in the Agent Skills format
(`SKILL.md` with `name` and `description`, details in `references/`), which Claude Code, Codex and OpenCode read.

| Skill | For |
|---|---|
| `team-agents-use` | operating an installation: configuration, `agent run`, status, answers, steering |
| `team-agents-diagnose` | finding why a team, round, task or the daemon is stuck, and what to do |
| `team-agents-develop` | changing the code base: layout, gate, test-first, sizes, versions, docs |
| `team-agents-supervise` | acting for the owner: questions, allowances, merges, restarts, stalls, reports |
| `team-agents-task-files` | writing task files a team can carry out without asking |

They live here, not in `.claude/skills/`, on purpose: the agents of a team run in worktrees of this repository, and
a skills directory their CLI discovers would give every member the supervisor's instructions. A supervisor installs
them into its own working directory. To use one by hand, link it where your CLI looks for skills, for example
`ln -s "$PWD/skills/team-agents-use" ~/.claude/skills/`.

The skills point to `README.long.md`, `AGENTS.md` and `docs/` rather than copying them; when a command, key or rule
changes, update the skill that names it in the same pull request.
