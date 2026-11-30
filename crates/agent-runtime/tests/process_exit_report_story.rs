//! The exit of a process is told to the story of a run as a code or as a signal, each as what it is.

#[cfg(test)]
mod process_exit_report_story {
    use agent_core::story::RunExit;
    use agent_runtime::process::ExitReport;

    #[test]
    fn an_exit_code_becomes_a_code_of_the_story() {
        assert_eq!(RunExit::from(ExitReport::Exited { code: 2 }), RunExit::Code(2));
    }

    #[test]
    fn a_signal_becomes_a_signal_of_the_story() {
        assert_eq!(RunExit::from(ExitReport::Signaled { signal: 15 }), RunExit::Signal(15));
    }
}
