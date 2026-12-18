### Bug fixes
- [agent-core] [agent-runtime] A run that repeats one failing call (the same edit, command or tool call failing 30 times in a row with nothing succeeding in between) is stopped like a hung run, instead of looping until the human kills it; a worker's request then goes to another worker.

### Configuration
- [agent-core] new: `[watchdog] loop_failures` (default `30`) — failed ends of one same call in a row, with no call succeeding in between, after which a run is stopped as hung; `0` turns the check off.
