use super::*;

#[test]
fn seed_plan_writes_the_authors_steps_and_translates_dependencies() {
    let list = task_list::TaskList::parse("1. Logs\n[ ] 1.1 New logs\n    Worker steps:\n    - W1 Add the rows of the three new log events\n      Files: docs/log.md\n      Check: grep -q worker_step_given docs/log.md\n    - W2 Add the two keys to the example configuration\n      Files: config/agents.example.toml\n      Check: grep -q steps_per_task config/agents.example.toml\n      After: W1\n").unwrap();
    let item = "1.1".parse().unwrap();
    let specs = list.worker_steps(item).unwrap();
    let text = seed_plan(item, "New logs", &specs);
    assert_eq!(
        text,
        "Item 1.1: New logs. Add your own stages after stage 1.\n\n1. Worker steps\n[ ] 1.1 Add the rows of the three new log events\n    Files: docs/log.md\n    Check: grep -q worker_step_given docs/log.md\n    By: worker\n[ ] 1.2 Add the two keys to the example configuration\n    Files: config/agents.example.toml\n    Check: grep -q steps_per_task config/agents.example.toml\n    By: worker\n    After: 1.1\n"
    );
    let plan = parse_plan(&text).unwrap();
    assert_eq!(
        plan.steps().map(Step::doer).collect::<Vec<_>>(),
        vec![Doer::Worker, Doer::Worker]
    );
    assert_eq!(
        plan.step(&"1.2".parse().unwrap()).unwrap().after(),
        vec!["1.1".parse().unwrap()]
    );
}
