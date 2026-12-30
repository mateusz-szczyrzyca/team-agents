### Enhancements
- [agent-core] When free disk space is below `disk.low_free_gb` and `disk.reclaim` is on, the idle scan removes a finished team at once instead of waiting for its idle limit; every hold still protects the team and the switch off decides as before.
