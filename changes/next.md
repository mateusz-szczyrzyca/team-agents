### Enhancements
- [agent-core] [agent-runtime] A sandboxed agent builds with caches of its own task (cargo, Go and the cache directory) and can no longer change the shared ones that other teams, the gate and the human build with.

### Bug fixes
- [agent] Removing a task also removes read-only Go module-cache directories without changing files reached through cache symlinks.
- [agent-runtime] Debug bundles preserve run logs and questions when task build caches are large, and refuse symlinked toolchain files.
- [agent-runtime] Toolchain diagnostics distinguish custom names and other hosts from the requested installed toolchain without installing anything.
