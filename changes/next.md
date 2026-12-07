### Bug fixes
- [agent-runtime] Git initialization and cloning inside an agent run no longer print repository errors from the commit guard.
- [agent-runtime] A commit guard that does not answer within five seconds allows the commit with a warning instead of blocking the run.
- [agent] A sleeping lead receives the reason for a refused split in its next prompt when the bus cannot deliver it.
- [agent] `agent status --running` also lists teams waiting for human answers when they have no open round.
- [agent] [agent-core] Plan correction prompts and checkpoint messages name the offending line and explain the rule it breaks.

### Enhancements
- [agent-runtime] Run hooks discover their repository and its original hook with one git call instead of two.
