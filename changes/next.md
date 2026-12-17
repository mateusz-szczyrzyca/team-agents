### Bug fixes
- [agent] A round that waits for nothing (no run going, nobody owes a step) is woken by the daemon after 5 minutes instead of standing still until the human steps in.