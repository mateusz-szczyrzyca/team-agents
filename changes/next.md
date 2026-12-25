### Configuration
- [agent] [agent-core] new: `[repo.stages]` check key `token` — an after-merge or closing check gets the named secret as `AGENT_STAGE_TOKEN`.
- [agent-core] [agent-runtime] new: `[stage_tokens]` table of `secrets.toml` — named tokens for stage checks.
