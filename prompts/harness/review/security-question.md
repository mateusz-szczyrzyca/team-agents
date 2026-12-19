# Questions — {{task}}

## 1. The security check of pull request #{{pr}} asks you: merge it or send it back?
{{agent}} checked the change at `{{head}}` for security and answered `{{verdict}}`:

{{findings}}

a) allow — the pull request is merged as approved
b) refuse — the pull request goes back to its team with these findings, as a fix pass
   any answer other than a) refuses it too

**Recommended:** b) — the checker could not say the change is safe (the harness)

**Verdict:**
