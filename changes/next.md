### Bug fixes
- [agent-runtime] The verification checkout's SQLite temporary files go to its own temporary directory, as its other temporary files do, instead of `/var/tmp`, which the sandbox refuses. Verification runs of history databases no longer fail with "unable to open database file".
