### New features
- [agent] [agent-core] [agent-runtime] Your supervisors answer one after another, and each sees what the ones before it said and did.

### Configuration
- [agent] changed: `[supervision] turn_minutes` (default `10`, 1–60) — starts at the launch of the run carrying the part, excluding queued time.
- [agent] changed: `[supervision] posts_per_hour` (default `6`, 1–60) — limits posts outside a supervisor's part; replies in its part do not count.
