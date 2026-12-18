### Bug fixes
- [agent] [agent-core] [agent-runtime] A step check of a plan now waits in line for the machine's test lock like a gate does, and the wait does not count against its time; before, it lost the lock to every queued gate and after 10 minutes was judged failed, sending the round back to the lead.
