//! The Quadlet units of the container installation: the settings the daemon container, the
//! dashboard container, the writable home and cargo volumes and `team-agents.target` must carry.
//!
//! The tests read the files only; no Podman and no container are needed, so they run in the gate.

#[cfg(test)]
mod quadlet_files {
    use std::path::Path;

    /// The daemon container unit.
    const DAEMON: &str = "config/quadlet/team-agents-daemon.container";
    /// The dashboard container unit.
    const WEB: &str = "config/quadlet/team-agents-web.container";
    /// The supervisor container unit.
    const SUPERVISOR: &str = "config/quadlet/team-agents-supervisor.container";
    /// The shared cargo cache volume unit.
    const VOLUME: &str = "config/quadlet/team-agents-cargo.volume";
    /// The writable container home volume unit.
    const HOME_VOLUME: &str = "config/quadlet/team-agents-home.volume";
    /// The writable `~/.local` volume unit.
    const LOCAL_VOLUME: &str = "config/quadlet/team-agents-local.volume";
    /// The target that groups the two container services.
    const TARGET: &str = "config/systemd/team-agents.target";

    /// One `key=value` assignment of a unit file and the section it appears in.
    struct Assignment {
        /// Section of the assignment, without its brackets (`Container`, `Unit`, ...).
        section: String,
        /// Key left of the `=`.
        key: String,
        /// Value right of the `=`, trimmed.
        value: String,
    }

    /// Reads a repository file as UTF-8 text.
    ///
    /// # Panics
    /// When the file is missing or is not UTF-8: it is the subject of the test, so the test fails.
    fn read(rel: &str) -> String {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").join(rel);
        std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()))
    }

    /// The assignments of `rel` in file order; comments and blank lines are dropped.
    fn assignments(rel: &str) -> Vec<Assignment> {
        let mut section = String::new();
        let mut out = Vec::new();
        for line in read(rel).lines().map(str::trim) {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if let Some(name) = line.strip_prefix('[').and_then(|rest| rest.strip_suffix(']')) {
                section = name.to_owned();
            } else if let Some((key, value)) = line.split_once('=') {
                out.push(Assignment {
                    section: section.clone(),
                    key: key.trim().to_owned(),
                    value: value.trim().to_owned(),
                });
            }
        }
        out
    }

    /// Every value of `key` in `section` of `rel`, in file order.
    fn values(rel: &str, section: &str, key: &str) -> Vec<String> {
        assignments(rel)
            .into_iter()
            .filter(|assignment| assignment.section == section && assignment.key == key)
            .map(|assignment| assignment.value)
            .collect()
    }

    /// The one value of `key` in `section`; fails when there is none or more than one.
    fn one(rel: &str, section: &str, key: &str) -> String {
        let mut found = values(rel, section, key);
        assert_eq!(found.len(), 1, "{rel} must set {key}= exactly once in [{section}]");
        found.pop().unwrap_or_default()
    }

    /// The host path of every `Volume=` of `rel`, in file order.
    fn volume_sources(rel: &str) -> Vec<String> {
        values(rel, "Container", "Volume")
            .into_iter()
            .filter_map(|volume| volume.split(':').next().map(str::to_owned))
            .collect()
    }

    /// The `Volume=` assignments of `rel` whose host path is `source`.
    fn volumes_from(rel: &str, source: &str) -> Vec<String> {
        values(rel, "Container", "Volume")
            .into_iter()
            .filter(|volume| volume.split(':').next() == Some(source))
            .collect()
    }

    #[test]
    fn both_containers_run_the_image_as_the_user_under_the_target() {
        for rel in [DAEMON, WEB] {
            assert_eq!(one(rel, "Container", "Image"), "localhost/team-agents:latest", "{rel}");
            assert_eq!(one(rel, "Container", "UserNS"), "keep-id", "{rel}");
            assert_eq!(one(rel, "Container", "LogDriver"), "journald", "{rel}");
            assert_eq!(one(rel, "Unit", "PartOf"), "team-agents.target", "{rel}");
            assert_eq!(one(rel, "Install", "WantedBy"), "team-agents.target", "{rel}");
            assert_eq!(one(rel, "Service", "Restart"), "on-failure", "{rel}");
            assert_eq!(one(rel, "Service", "RestartSec"), "5", "{rel}");
            let environment = values(rel, "Container", "Environment");
            assert!(environment.contains(&"HOME=%h".to_owned()), "{rel}: {environment:?}");
            assert!(
                environment.contains(&"AGENTS_HOME=%h/agents-rs".to_owned()),
                "{rel}: {environment:?}"
            );
        }
    }

    #[test]
    fn the_daemon_mounts_the_state_read_write_and_the_secrets_read_only() {
        assert_eq!(
            volumes_from(DAEMON, "%h/agents-rs"),
            vec!["%h/agents-rs:%h/agents-rs:rw".to_owned()]
        );
        assert_eq!(
            volumes_from(DAEMON, "%h/agents-rs/secrets.toml"),
            vec!["%h/agents-rs/secrets.toml:%h/agents-rs/secrets.toml:ro".to_owned()]
        );
    }

    #[test]
    fn the_daemon_mounts_repositories_one_by_one_never_all_of_projects() {
        let sources = volume_sources(DAEMON);
        assert!(!sources.iter().any(|source| source == "%h/projects"), "{sources:?}");
        assert!(
            sources.iter().any(|source| source.starts_with("%h/projects/")),
            "the example repository mount is missing: {sources:?}"
        );
    }

    #[test]
    fn the_daemon_mounts_the_login_directories_of_the_clis_read_write() {
        let volumes = values(DAEMON, "Container", "Volume");
        for directory in [
            ".claude",
            ".codex",
            ".gemini",
            ".config/opencode",
            ".local/share/opencode",
        ] {
            let mount = format!("%h/{directory}:%h/{directory}:rw");
            assert!(volumes.contains(&mount), "missing {mount}: {volumes:?}");
        }
    }

    #[test]
    fn the_daemon_mounts_a_writable_home_volume() {
        // The host home is mounted per subdirectory only, so `$HOME` itself would stay root-owned
        // and `$HOME/.serena` could not be created; a volume makes it writable and persistent.
        assert_eq!(
            volumes_from(DAEMON, "team-agents-home.volume"),
            vec!["team-agents-home.volume:%h:U".to_owned()]
        );
    }

    #[test]
    fn the_home_volume_unit_declares_the_volume_of_the_target() {
        assert_eq!(one(HOME_VOLUME, "Volume", "VolumeName"), "team-agents-home");
        assert_eq!(one(HOME_VOLUME, "Install", "WantedBy"), "team-agents.target");
    }

    #[test]
    fn the_daemon_mounts_a_writable_local_volume() {
        // A nested bind under a fresh HOME volume would leave `~/.local` owned by container root,
        // so a run could not create `~/.local/state/opencode`.
        assert_eq!(
            volumes_from(DAEMON, "team-agents-local.volume"),
            vec!["team-agents-local.volume:%h/.local:U".to_owned()]
        );
    }

    #[test]
    fn the_local_volume_unit_declares_the_volume_of_the_target() {
        assert_eq!(one(LOCAL_VOLUME, "Volume", "VolumeName"), "team-agents-local");
        assert_eq!(one(LOCAL_VOLUME, "Install", "WantedBy"), "team-agents.target");
    }

    #[test]
    fn the_daemon_shares_the_cargo_cache_through_the_volume() {
        // The cache sits under `$HOME` because the sandbox grants only HOME-relative build caches
        // writable (`crates/agent-core/src/sandbox.rs`, BUILD_CACHE_DIRS).
        assert_eq!(
            volumes_from(DAEMON, "team-agents-cargo.volume"),
            vec!["team-agents-cargo.volume:%h/.cargo".to_owned()]
        );
        assert!(values(DAEMON, "Container", "Environment").contains(&"CARGO_HOME=%h/.cargo".to_owned()));
    }

    #[test]
    fn the_daemon_stops_its_runs_before_the_container_is_killed() {
        assert_eq!(one(DAEMON, "Container", "StopTimeout"), "60");
        assert_eq!(one(DAEMON, "Service", "TimeoutStopSec"), "70");
    }

    #[test]
    fn the_daemon_mounts_the_test_lock_at_the_same_host_paths() {
        // The container has its own `/tmp`: the lock's file, queue and progress sample come from the
        // host at identical paths, so a gate inside the container and one on the host share one lock
        // and wait for each other (`tools/test-lock.sh`).
        let volumes = values(DAEMON, "Container", "Volume");
        for path in [
            "/tmp/.make.command.lck",
            "/tmp/.make.command.lck.queue",
            "/tmp/.make.command.lck.progress",
        ] {
            let mount = format!("{path}:{path}:rw");
            assert!(volumes.contains(&mount), "missing {mount}: {volumes:?}");
        }
        // The host paths must exist before Podman binds them: a directory for the queue, plain files
        // for the lock and the progress sample.
        let pre = values(DAEMON, "Service", "ExecStartPre");
        assert!(
            pre.iter()
                .any(|line| line.contains("mkdir") && line.contains("/tmp/.make.command.lck.queue")),
            "the ExecStartPre must create the queue directory: {pre:?}"
        );
        assert!(
            pre.iter()
                .any(|line| line.contains("touch") && line.contains("/tmp/.make.command.lck.progress")),
            "the ExecStartPre must create the progress file: {pre:?}"
        );
        // `TEST_LOCK_FILE` stays unset: the lock's default path is the mounted one.
        let environment = values(DAEMON, "Container", "Environment");
        assert!(
            !environment.iter().any(|line| line.contains("TEST_LOCK_FILE")),
            "TEST_LOCK_FILE must stay unset: {environment:?}"
        );
    }

    #[test]
    fn the_daemon_creates_the_lock_file_and_the_progress_file_before_podman_binds_them() {
        // Podman binds the lock's file and its progress sample as files: each must be created by a
        // `touch` argument of its own. A substring match would accept the progress file for the lock.
        let pre = values(DAEMON, "Service", "ExecStartPre");
        let touched: Vec<&str> = pre
            .iter()
            .filter_map(|line| line.strip_prefix("touch "))
            .flat_map(|args| args.split_whitespace())
            .collect();
        for path in ["/tmp/.make.command.lck", "/tmp/.make.command.lck.progress"] {
            assert!(
                touched.contains(&path),
                "the ExecStartPre must create {path} with touch: {pre:?}"
            );
        }
    }

    #[test]
    fn the_daemon_gets_the_github_token_as_a_mounted_file_not_the_environment() {
        assert_eq!(
            one(DAEMON, "Container", "Secret"),
            "team-agents-gh-token,type=mount,mode=0400,uid=%U"
        );
        let text = read(DAEMON);
        assert!(
            !text.contains("type=env"),
            "the token must not be an environment variable"
        );
        assert!(!text.contains("GH_TOKEN"), "no GH_TOKEN in the daemon unit");
        assert!(!text.contains("GITHUB_TOKEN"), "no GITHUB_TOKEN in the daemon unit");
    }

    #[test]
    fn the_daemon_container_limits_stay_commented_until_set() {
        let text = read(DAEMON);
        let active: Vec<&str> = text
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with('#'))
            .collect();
        for key in ["MemoryMax=", "CPUQuota=", "TasksMax="] {
            assert!(
                !active.iter().any(|line| line.starts_with(key)),
                "{key} must stay commented: {active:?}"
            );
            assert!(
                text.lines().any(|line| line.trim().starts_with(&format!("#{key}"))),
                "{key} is missing from the commented block"
            );
        }
    }

    #[test]
    fn the_dashboard_overrides_the_daemon_entrypoint_and_runs_the_dashboard() {
        assert_eq!(one(WEB, "Container", "Entrypoint"), "agent-web");
        assert_eq!(one(WEB, "Container", "Exec"), "serve");
    }

    #[test]
    fn the_dashboard_serves_loopback_through_pasta_and_starts_after_the_daemon() {
        assert_eq!(one(WEB, "Container", "Network"), "pasta:--host-lo-to-ns-lo");
        assert_eq!(one(WEB, "Container", "PublishPort"), "127.0.0.1:8787:8787");
        let after = one(WEB, "Unit", "After");
        assert!(
            after
                .split_whitespace()
                .any(|unit| unit == "team-agents-daemon.service"),
            "{after}"
        );
    }

    #[test]
    fn the_dashboard_mounts_only_the_state_and_the_secrets() {
        let volumes = values(WEB, "Container", "Volume");
        assert_eq!(volumes.len(), 2, "{volumes:?}");
        assert_eq!(
            volumes_from(WEB, "%h/agents-rs"),
            vec!["%h/agents-rs:%h/agents-rs:rw".to_owned()]
        );
        assert!(
            volumes.contains(&"%h/agents-rs/secrets.toml:%h/agents-rs/secrets.toml:ro".to_owned()),
            "{volumes:?}"
        );
        for forbidden in ["projects", ".claude", ".codex", ".gemini", "opencode", ".config/gh"] {
            assert!(
                !volumes.iter().any(|volume| volume.contains(forbidden)),
                "{forbidden} must not be mounted in the dashboard: {volumes:?}"
            );
        }
    }

    #[test]
    fn the_cargo_volume_unit_declares_the_volume_of_the_target() {
        assert_eq!(one(VOLUME, "Volume", "VolumeName"), "team-agents-cargo");
        assert_eq!(one(VOLUME, "Install", "WantedBy"), "team-agents.target");
    }

    #[test]
    fn the_daemon_runs_under_an_init_that_reaps_orphaned_processes() {
        // The daemon is not an init: without one, every orphaned child of a run (git above all)
        // stays a zombie and the container runs out of process slots.
        assert_eq!(one(DAEMON, "Container", "RunInit"), "true");
    }

    #[test]
    fn the_daemon_keeps_tmp_on_a_tmpfs_that_allows_exec() {
        // The gate's tests set file times past 2446, which overlay on ext4 clamps, and run scripts
        // from /tmp, so that directory must be a tmpfs that allows exec.
        assert_eq!(one(DAEMON, "Container", "Tmpfs"), "/tmp:rw,exec,mode=1777");
    }

    #[test]
    fn both_containers_keep_the_host_time_zone() {
        assert_eq!(one(DAEMON, "Container", "Timezone"), "local");
        assert_eq!(one(WEB, "Container", "Timezone"), "local");
    }

    #[test]
    fn the_daemon_uses_slirp4netns_so_two_containers_stay_under_the_pipe_limit() {
        // A `pasta` helper keeps about 8300 pages of pipes; two of them take the user over
        // `fs.pipe-user-pages-soft` (16384) and the host's process tests then hang (#741). The daemon
        // only connects out, so it uses `slirp4netns`, which keeps under 200 pages.
        assert_eq!(one(DAEMON, "Container", "Network"), "slirp4netns");
    }

    #[test]
    fn the_example_supervisor_unit_has_its_own_network() {
        // A supervisor process could send the dashboard's `Tailscale-User-Login` header itself if it
        // shared the host's network: the guarded write form posts from the loopback dashboard, so
        // the supervisor container keeps its own network and never `Network=host`.
        let network = one(SUPERVISOR, "Container", "Network");
        assert_ne!(
            network, "host",
            "the supervisor container never shares the host network"
        );
    }

    #[test]
    fn the_target_wants_both_containers_and_is_wanted_by_the_user_session() {
        assert_eq!(
            one(TARGET, "Unit", "Wants"),
            "team-agents-daemon.service team-agents-web.service"
        );
        assert_eq!(one(TARGET, "Install", "WantedBy"), "default.target");
    }
}
