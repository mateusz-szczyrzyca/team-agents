### Enhancements
- [agent] [agent-core] [agent-runtime] A step of the daemon that takes longer than 10 seconds is now logged as `owner_busy` with the step's name (for example `step=pass` or `step=request command=status`), so a slow `agent status` shows its cause in `agent log` and `agent debug`.
