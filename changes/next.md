### Enhancements
- [agent] [agent-runtime] **Action:** the questions you answer are now in `AGENTS_HOME/records/<task>/questions-N.md` (the notification names the file); an agent's run cannot write there, so it can no longer answer its own questions.
- [agent-core] a question's file is now the copy under `records/<task>/`; the state keeps the same question, and nothing changes in the state file's format.
