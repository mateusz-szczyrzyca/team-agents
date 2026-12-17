# The worker's checklist before the review

{{title}}. A worker checked the round's diff against the repository's checklist and reports:

{{report}}

The worker only flags; it may be wrong. For each flag: if it is right, fix it. Then commit, run `agent gate` and
end with `STATUS: DONE`. If the report says `NO FLAGS` or no flag is right, end with `STATUS: DONE` at once. The
round goes to its review after that; it is not checked again in this pass.
