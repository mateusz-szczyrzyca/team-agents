### New features
- [agent] [agent-core] A security check that blocks a pull request sends it back to its team as a fix pass with the checker's findings; one that asks you sends a question, and the merge waits for your answer. A refused answer sends the pull request back to its team too.
- [agent] A checker run that fails is replaced by another agent; a report the checker cannot make readable is asked for once more before you are asked.
