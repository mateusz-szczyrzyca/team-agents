### Bug fixes
- [agent-runtime] The test of a GitHub call without an answer keeps its port bound for the whole test, so another test's server cannot answer on it.
- [agent] The test that checks a restart after a machine loss tolerates a process that has already ended when it is killed.
- [agent] The test that checks a stopped daemon ends its command check waits up to 30 s for the process group to be gone, instead of reading it once.
- [agent] The test of a grown solo gives its team an idle limit of 100000 minutes, so the idle removal cannot race the shift trade.
