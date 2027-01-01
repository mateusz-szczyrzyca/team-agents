### New features
- [agent] [agent-core] [agent-runtime] A supervisor's proposal that the supervisors cannot agree on by its deadline is sent to you once, with every vote and the command to decide it: `agent vote P-N yes` or `agent vote P-N no`.
- [agent] [agent-core] A supervisor's vote on a proposal that was sent to you is recorded and runs nothing: you decide it with `agent vote P-N yes` or `agent vote P-N no`.
- [agent] [agent-core] An agreed proposal runs as its proposer asked; one the supervisors cannot agree on is sent to you, and one whose target is gone is dropped.
