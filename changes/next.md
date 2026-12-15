### Bug fixes
- [agent] [agent-core] [agent-runtime] A gate that ends after the agent that asked for it went to sleep now wakes that agent with the result; before, a failed gate left the round waiting with nobody to act, and `agent status` blamed the lead.
