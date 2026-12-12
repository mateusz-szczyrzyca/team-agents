### Bug fixes
- [agent] The round limit (`[limits] round_minutes`) no longer stops a task while its gate is queued or running, nor while its team's lead has a question open for the member's round: that time is left out of the round's clock, so a task is not cut while its gate runs.
