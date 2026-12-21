### Enhancements
- [agent] Stage checks run through the gate service's own lane, each in one detached verification checkout with the gate's sandbox, per-check timeouts and stage logs; finished checks are saved to `records/<task>/stages.json` so a check with a recorded result is skipped at the same commit.
