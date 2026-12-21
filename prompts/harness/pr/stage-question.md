# Questions — {{task}}

## 1. The {{stage}} checks of pull request #{{pr}} failed, and the fix-pass limit is reached: merge it or send it back?
The checks of this repository failed at `{{commit}}` ({{checks}}). The items of the pull request have no fix pass left, so the merge waits:

{{findings}}

a) allow — the pull request is merged as approved; the failed checks are then the human's decision
b) refuse — the pull request is not merged: its items go back to their team as a fix pass with the checks' output, and the fix-pass limit is renewed once for this refusal
   any answer other than a) refuses it too

**Recommended:** b) — a failed check means the change is not yet known to be right (the harness)

**Verdict:**
