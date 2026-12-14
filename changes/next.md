### Bug fixes
- [agent] [agent-runtime] The checks before review, the base update and the start of a new item take the base from GitHub itself, so an agent that moves the local copy of the base can no longer shrink a round's diff; a moved copy is set back and logged.
