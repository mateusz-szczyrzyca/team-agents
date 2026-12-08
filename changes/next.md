### Bug fixes
- [agent] A reviewer whose run ends without a status is run once more when no other investigator is free, instead of stopping the pull request until you act.
- [agent] Resuming a reviewer that exited without a status starts a fresh session; reviews interrupted by the daemon keep their existing session.
