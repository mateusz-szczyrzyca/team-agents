# Next

### Bug fixes
- [agent] [agent-core] In a sandboxed run the commit guard again refuses a commit over the files of a step given to a
  worker; before, it could not read the bus and let every such commit through with a warning.
