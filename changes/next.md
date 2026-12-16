### Bug fixes
- [agent] [agent-runtime] A step check that runs out of `[plan] check_seconds` while its output shows only build lines (`Compiling ...`) no longer sends the run back: it is recorded as declared, "not judged: the build ran past 120 seconds; the gate judges the commit".
