# Questions — {{task}}

## 1. The security check of pull request #{{pr}} asks you: merge it or send it back?
{{agent}} checked the change at `{{head}}` for security and answered `{{verdict}}`:

{{findings}}

a) allow — the pull request is merged as approved
b) refuse — the pull request is not merged: it goes back to its team as a fix pass with the checker's findings; at the fix-pass limit, a refusal renews the allowance when fix passes are configured and starts the pass
   any answer other than a) refuses it too

**Recommended:** b) — the checker could not say the change is safe (the harness)

**Verdict:**
