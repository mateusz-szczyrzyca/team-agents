### Bug fixes
- [agent-runtime] A sandboxed run no longer loses the right to commit when another team's branch is deleted: the agent's branch directories are kept, so the run does not have to ask you.