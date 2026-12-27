//! Supervisor prompts have a complete catalog and render with their declared variables.

use std::collections::BTreeSet;
use std::path::Path;

use agent_core::prompt::{Audience, PROMPTS_DIR, SupervisorPrompt, Variables};

#[test]
fn supervisor_prompt_catalog_matches_directory_and_renders_every_text() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../").join(PROMPTS_DIR);
    let files: BTreeSet<_> = std::fs::read_dir(root.join("supervisor"))
        .unwrap()
        .map(|entry| format!("supervisor/{}", entry.unwrap().file_name().to_str().unwrap()))
        .collect();
    let listed: BTreeSet<_> = SupervisorPrompt::ALL
        .iter()
        .map(|id| id.spec().path().to_owned())
        .collect();
    assert_eq!(files, listed);
    for id in SupervisorPrompt::ALL {
        let spec = id.spec();
        assert_eq!(spec.audience(), Audience::Model);
        let values = spec
            .variables()
            .iter()
            .fold(Variables::new(), |values, name| values.with(name, "value").unwrap());
        let text = std::fs::read_to_string(root.join(spec.path())).unwrap();
        assert_ne!(spec.render(&text, &values).unwrap().trim(), "");
    }
}
