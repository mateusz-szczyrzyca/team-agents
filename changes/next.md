### Bug fixes
- [agent] [agent-runtime] An approved item's merge gate no longer waits behind every other gate: the daemon runs the harness's own gates first, then the gates of members, coordinators and solo tasks, then those of reviewers and investigators, each in the order asked.
