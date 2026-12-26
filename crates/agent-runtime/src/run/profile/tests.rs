//! Selection leaves every unrelated run on the existing profile.
use super::*;
#[test]
fn a_codex_split_investigation_under_strict_gets_the_reader_profile() {
    let split = InvestigationKind::Split {
        item: "1.1".parse().unwrap(),
    };
    assert_eq!(
        SandboxProfile::select(SecurityLevel::Strict, CliKind::Codex, Some(&split)),
        SandboxProfile::Reader
    );
}
#[test]
fn a_coordinator_and_a_conflict_investigation_under_strict_keep_todays_rules() {
    let conflict = InvestigationKind::Conflict {
        item: "1.1".parse().unwrap(),
    };
    for kind in [
        None,
        Some(&conflict),
        Some(&InvestigationKind::Question),
        Some(&InvestigationKind::Review),
        Some(&InvestigationKind::Unknown("future".to_owned())),
    ] {
        assert_eq!(
            SandboxProfile::select(SecurityLevel::Strict, CliKind::Codex, kind),
            SandboxProfile::Standard
        );
    }
}
#[test]
fn normal_never_selects_a_reader_and_unsupported_clis_remain_standard() {
    let split = InvestigationKind::Split {
        item: "1.1".parse().unwrap(),
    };
    for cli in [CliKind::Codex, CliKind::Claude, CliKind::Gemini, CliKind::Opencode] {
        assert_eq!(
            SandboxProfile::select(SecurityLevel::Normal, cli, Some(&split)),
            SandboxProfile::Standard
        );
    }
    for cli in [CliKind::Claude, CliKind::Gemini, CliKind::Opencode] {
        assert_eq!(
            SandboxProfile::select(SecurityLevel::Strict, cli, Some(&split)),
            SandboxProfile::Standard
        );
    }
}

#[derive(Clone)]
struct Captured(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
impl std::io::Write for Captured {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .map_err(|error| std::io::Error::other(error.to_string()))?
            .extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
#[test]
fn a_claude_split_investigation_under_strict_is_skipped_and_logged() {
    let task = "task-20261226-010000-abcd".parse().unwrap();
    let split = InvestigationKind::Split {
        item: "1.1".parse().unwrap(),
    };
    let captured = Captured(std::sync::Arc::default());
    let writer = captured.clone();
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    tracing::subscriber::with_default(subscriber, || {
        assert_eq!(
            SandboxProfile::for_run(&task, SecurityLevel::Strict, CliKind::Claude, Some(&split)),
            SandboxProfile::Standard
        );
        assert_eq!(
            SandboxProfile::for_run(&task, SecurityLevel::Normal, CliKind::Claude, Some(&split)),
            SandboxProfile::Standard
        );
        assert_eq!(
            SandboxProfile::for_run(&task, SecurityLevel::Strict, CliKind::Claude, None),
            SandboxProfile::Standard
        );
    });
    let bytes = captured.0.lock().unwrap();
    let output = std::str::from_utf8(&bytes).unwrap();
    assert_eq!(output.matches("strict_reader_skipped").count(), 1);
    assert!(output.contains("task=task-20261226-010000-abcd"), "{output}");
    assert!(output.contains("cli=\"claude\""), "{output}");
    assert!(output.contains("reason="), "{output}");
}
