### New features

- [agent] [agent-core] [agent-runtime] A repository can name its developer and reviewer rules texts in `[repo.prompts]` of `rules/<repo>.toml`: `developer_rules` and `reviewer_rules` are file names under `rules/<repo>/`, passed to the developer roles (investigators and the security checker included) and reviewers verbatim without template rendering; absent keys keep the built-in texts.
- [agent] [agent-runtime] The daemon copies the named rules texts into `run-config/rules/<repo>/` at its start and refuses to start when a named file is missing or not UTF-8.

### Configuration

- [agent-core] new: `[repo.prompts] developer_rules` (also `[repos.<repo>.prompts]` in `agents.toml`; default: built-in developer rules) — bare file name under `rules/<repo>/` whose text replaces the developer rules for the repository's developer roles, investigators and security checker.
- [agent-core] new: `[repo.prompts] reviewer_rules` (also `[repos.<repo>.prompts]` in `agents.toml`; default: built-in review rules) — bare file name under `rules/<repo>/` whose text replaces the review rules for the repository's reviewers.
