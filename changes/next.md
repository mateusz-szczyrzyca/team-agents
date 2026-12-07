### Bug fixes
- [agent] [agent-core] Worker-step hand-back respects the holder's current plan and explicit worker requests.

### Enhancements
- [agent] [agent-core] A worker step that waits 30 minutes for a free worker, or whose two tries failed, goes back to its holder with the reason.
- [agent-runtime] History retains existing records while adding the event for a worker step returned to its holder.
