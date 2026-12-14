### Bug fixes
- [agent] A member whose runs went bad is no longer handed to a lead that cannot write its worktree (a per-item team, or a lead with its sandbox on): the task fails and you are told, instead of the lead being told to commit where it cannot.
