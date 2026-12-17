### Enhancements
- [agent] The pool serves last the workers whose recent results failed their checks or were corrected or discarded by their holders; they still get work when no other worker is free.
- [agent-core] The daemon can log when a pool worker is served last or restored to its normal turn.
- [agent-runtime] Existing histories retain their records when upgraded to store the pool worker judgement events.