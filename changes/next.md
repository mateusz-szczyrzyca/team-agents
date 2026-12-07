### Bug fixes
- [agent-runtime] Git initialization and cloning inside an agent run no longer print repository errors from the commit guard.
- [agent-runtime] A commit guard that does not answer within five seconds allows the commit with a warning instead of blocking the run.

### Enhancements
- [agent-runtime] Run hooks discover their repository and its original hook with one git call instead of two.
