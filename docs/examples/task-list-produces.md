Short desc: Produce a task list for the JSON validator
Research task where the first stage produces the task list for the second stage.

1. The investigation
Depends on: none
[ ] 1.1 Investigate the JSON validation format
    Tier: investigator
    Read the JSON specification (RFC 8259) and the Rust `serde_json` crate
    documentation. Decide whether the validator should accept or reject trailing
    commas in arrays and objects, and which error messages are most useful.
    Produces: task-list tasks/example.md
    Expected result:
    - `tasks/example.md`: the task list that stage 2 runs. It has one feature,
      one item, a brief that says what to build, and the rules for testing.
    Checks:
    - K1. `tasks/example.md` parses as a valid task list and has a brief,
      one feature, and one item.

2. The implementation
Depends on: 1
[ ] 2.1 `json_valid` — a library that parses and validates JSON
    Depends on: 1.1
    Expected result:
    - A new crate `json-valid` in the workspace, with a `parse` function that
      accepts or rejects trailing commas according to the decision of item 1.1,
      and returns a typed error on rejection.
    - The tests in `crates/json-valid/tests/` cover valid input, trailing commas,
      and every error message the function produces.
    Checks:
    - K1. `cargo test -p json-valid` passes.
