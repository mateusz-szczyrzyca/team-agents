//! Supervisor table declaration order survives both configuration entry points.
use agent_core::config::{Config, RepoName, SupervisorName};
use std::collections::BTreeMap;

#[test]
fn supervisor_order_survives_direct_parsing_and_repository_overlays() {
    for declarations in [
        "[supervisors.zeta]\ncli = 'codex'\n[supervisors.alpha]\ncli = 'claude'\n",
        "[supervisors]\nzeta = { cli = 'codex' }\nalpha = { cli = 'claude' }\n",
        "supervisors.zeta.cli = 'codex'\nsupervisors.alpha.cli = 'claude'\n",
        "[supervisors.'zeta']\ncli = 'codex'\n[supervisors.\"alpha\"]\ncli = 'claude'\n",
    ] {
        let source = format!(
            "{declarations}\n[control]\nrequire_token = true\n[sandbox]\nmode = 'full'\n[repos.demo]\nbase_branch = 'main'\ngate = ['true']\n"
        );
        let expected: Vec<SupervisorName> = ["zeta", "alpha"].map(|s| s.parse().unwrap()).into();
        let direct = Config::from_toml_str(&source).unwrap();
        assert_eq!(direct.supervisor_order(), expected, "{declarations}");
        assert_eq!(
            direct
                .supervisors()
                .keys()
                .map(SupervisorName::as_str)
                .collect::<Vec<_>>(),
            ["alpha", "zeta"]
        );
        let repo: RepoName = "demo".parse().unwrap();
        let rules = BTreeMap::from([(repo.clone(), "[limits]\nround_minutes = 30\n".to_owned())]);
        for overlays in [&BTreeMap::new(), &rules] {
            let configs = Config::for_repos(&source, overlays).unwrap();
            assert_eq!(configs.global().supervisor_order(), expected);
            assert_eq!(configs.get(&repo).supervisor_order(), expected);
        }
    }
}

#[test]
fn supervisor_order_handles_empty_and_single_supervisor_configurations() {
    assert_eq!(Config::from_toml_str("").unwrap().supervisor_order(), &[]);
    let source = "[supervisors.only]\ncli = 'codex'\n[control]\nrequire_token = true\n[sandbox]\nmode = 'full'\n";
    assert_eq!(
        Config::from_toml_str(source).unwrap().supervisor_order(),
        &["only".parse::<SupervisorName>().unwrap()]
    );
}
