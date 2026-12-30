### Bug fixes
- [agent] [agent-core] An answer saved in the questions file of a task whose run is still going is sent to that run on the bus at once; before, the run that asked and went on working saw it only after it ended.
