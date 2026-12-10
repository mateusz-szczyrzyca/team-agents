### Bug fixes

- [agent-core] [agent-runtime] A commit, merge, rebase or branch deletion in a sandboxed run no longer fails or prints `packed-refs.lock: Permission denied`: the repository's packed-refs file moves into a directory the sandbox can write.
