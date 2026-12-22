# team-agents

\<NotAI\>

This README is written by human.

![team-agent's web interface](img/ta1.png)

This is an agent orchestrator/harness software for managing and coordinating many AI agents within a system. Currently it works on Linux machine, but macOS and multi machine support is in progress. It's design to support various types of agentic AI work. Especially programming and researching, but it's not limited to. You can provide your own rules to manage AI agents work for you needs.

Let many AI agents from different vendors work for you solo or as a team. Combine many paid subscriptions to save your tokens and finish work faster. Don't trust one inteligent agent does job fine - let others to review it as well. All this job is autonomous and may work for you 24/7/365 without any breaks if you prepare tasks and your project goal.

This repository is a proof that this system work in designed way (more or less). Except those moments when there were some bugs caused some stucks/blocks.

For non tech users: team agents is a kind of car self repair shop. You bring your car with problems (task) and your own paid technicians. You don't bother how many technicians work on it. You don't bother who is specialist at wheel, who at an engine, who at body. That's the shop responsibility to judge this. You only want to have working car back. You believe the shop provide quality control and organise job of these technicians. If requirements are opaque or non clear - the shop will ask you before action with recommendation. Or decide by itself if you prefer.

![team-agent's web interface](img/ta2.png)

This orchestrator use many techniques to manage agents:

- create teams with different agents from different vendors to finish job faster. More members, more work to spread.
- agents communicate with themselves and share some parts of tasks, findings. Other models don't repeat same job losing time and your tokens.
- agents "less inteligent" (workers) used for simple, mechanise work which consumes a lot of tokens
- agents "more inteligent" (normal) used to prepare plans and investigate tasks from high picture
- agents "most inteligent" (investigator/reviewer) used for tasks reviews, divide complex tasks, research, etc.
- agents receive part of tasks or are load balanced
- agents are replaced in flight if they work too long or don't make progress on a task
- each project can have its own rules file, `AGENTS_HOME/rules/<repo>.toml`: its gate command, round limit, review passes, checks and the rules texts its agents read, while machine settings stay in `agents.toml`

The orchestrator keeps eye on progress, load balancing, time spent and other stuff. Replaces models in flight if necessary and keeps their work at bay to some degree if possible. Autonomous work is a priority. Does it by it's own rules or rules provided by user. 

Your decide how many agents and of what class you use. Some may have frontier models as investigators/reviewers, others may prefer cheaper models in these roles. It's up to you, your project and budget.

Currently supported vendors: OpenAI, Anthropic, Google, OpenRouter, DeepInfra. Many licenses are supported. You may use same models from different licenses from same vendor (eg. Anthropic) and they are load balanced as well. Hitting the quota or provider is under high load? No problem, the orchestrator replaces models and waits till quota is reset. No downtimes.

Orchestrator part is being written in Rust, which is a kind of "harness" language itself for LLM models. This repo is self maintained by this project and this is v2 of this project. First version  based on bash. Agentbus is written in Go. Models also open issues. Even such "simple" orchestrator has many issues despite multi models work.

To run this you need a Linux machine, separate limited account for agents (check [Security](https://github.com/mateusz-szczyrzyca/team-agents/blob/main/README.long.md#security) note). No sudo. 
Additionally install git, github, claude, opencode, codex cli. 
Rust and Go techstack.
Dashboard does not support any authorization yet. Now it's supposed to work within a tailscale network or another secure network where you trust.

The orchestrator is under heavy development now and expect some bugs (check [issues page for that](https://github.com/mateusz-szczyrzyca/team-agents/issues?q=sort%3Aupdated-desc+is%3Aissue+state%3Aopen+))


What's in the [roadmap](Roadmap.md):
- docker/podman support and much simpler installation
- web dashboard authorization (currently for tailscale)
- live terminal interfaces like ncurses, etc
- better security hardening (landlock, dockerize/podmanize some stuff)
- multi instances support (spreading agents across many machines) within tailscale network
- macOS support
- local models support via LM studio

![team-agent's web interface](img/ta3.png)

\<\/NotAI\>

## This repository in numbers

team-agents is developed mostly by its own agents. The numbers below were taken on 18.12.2026; the ones marked
"since 22.11" come from the daemon's history, which the Rust daemon keeps since that day.

| What | Number |
|---|---|
| Age of the repository | 59 days (first commit 20.10.2026) |
| Commits on `main` | 15,212, of them 14,047 (92%) by agents |
| Pull requests merged | 651, of them 550 (85%) from agents' branches |
| Released versions (entries of `WhatsNew.md`) | 384 |
| Agent identities that committed | 48 |
| Agent CLIs | 4 (Claude Code, Codex, Gemini, OpenCode) |
| Models that ran (since 22.11) | 31 |
| Agent runs (since 22.11) | 3,271, about 471 hours |
| Tasks (since 22.11) | 690: 246 reviewers, 245 workers, 80 members, 72 investigators, 43 coordinators, 4 solo |
| Teams and rounds (since 22.11) | 47 teams, 110 rounds |
| Harness bugs filed as GitHub issues | 307, 253 of them closed |
| Stalls that needed a step-in from outside | about 107 — each one a bug the harness should handle by itself |
| Rust code, without tests | about 235,000 lines |
| `agentbus` (Go) code, without tests | about 17,000 lines |
