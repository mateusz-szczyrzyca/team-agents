### New features
- [agent] Added a multi-stage rootless Podman `Containerfile`, `.containerignore`, and `make container-build` target (`IMAGE=localhost/team-agents:latest` by default) packaging `agent`, `agent-web`, `agentbus`, `prompts/`, pinned toolchains, and the four agent CLIs with a `/etc/gitconfig` credential helper reading `/run/secrets/team-agents-gh-token`.
