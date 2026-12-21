# Questions — {{task}}
## 1. The {{stage}} check {{check}} of pull request #{{pr}} failed at `{{head}}` and the fix-pass limit is reached
The check `{{check}}` answered `{{outcome}}` at `{{head}}`:
{{findings}}
a) allow — the pull request is merged as approved
b) refuse — the pull request is not merged: it goes back to its team as a fix pass with the check's findings; at the fix-pass limit, a refusal renews the allowance when fix passes are configured and starts the pass
   any answer other than a) refuses it too
**Recommended:** b) — the check failed and the fix-pass limit is reached (the harness)
**Verdict:**
