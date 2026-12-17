### Enhancements
- [agent-runtime] The daemon pushes with its own `github_token` when it has one, so it no longer needs the user's `gh` login and the token can be a fine-grained one.
- [agent] Repository checks before a team starts and task Git operations use the daemon's configured GitHub credential.
