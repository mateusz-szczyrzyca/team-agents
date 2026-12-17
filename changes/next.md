### Bug fixes
- [agentbus] When a reservation is freed (released, or its holder's run ends), every task refused it while it was held is woken with "<resource> is free now", also in another team; before, only the holder's own team heard of it.
