//! Static contract tests for `Containerfile`, `.containerignore`, and the `Makefile` `container-build` target.

#[cfg(test)]
mod container_files {
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};

    /// Resolves a repository-relative path from `CARGO_MANIFEST_DIR`.
    fn repo_path(relative: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").join(relative)
    }

    /// Reads a repository file as UTF-8 text.
    fn read_repo_file(relative: &str) -> String {
        let path = repo_path(relative);
        std::fs::read_to_string(&path).unwrap_or_else(|err| panic!("cannot read {}: {err}", path.display()))
    }

    /// Joins backslash-continued lines in a Containerfile into logical instructions, skipping comments and blank lines.
    fn logical_instructions(text: &str) -> Vec<String> {
        let mut instructions = Vec::new();
        let mut current = String::new();
        for raw_line in text.lines() {
            let trimmed = raw_line.trim();
            if current.is_empty() && (trimmed.is_empty() || trimmed.starts_with('#')) {
                continue;
            }
            if let Some(continued) = trimmed.strip_suffix('\\') {
                if !current.is_empty() {
                    current.push(' ');
                }
                current.push_str(continued.trim_end());
            } else {
                if !current.is_empty() {
                    current.push(' ');
                }
                current.push_str(trimmed);
                instructions.push(std::mem::take(&mut current));
            }
        }
        if !current.is_empty() {
            instructions.push(current);
        }
        instructions
    }

    /// Parses global `ARG KEY=VALUE` declarations appearing before the first `FROM`.
    fn global_args(instructions: &[String]) -> BTreeMap<String, String> {
        let mut args = BTreeMap::new();
        for line in instructions {
            if line.starts_with("FROM ") {
                break;
            }
            if let Some(rest) = line.strip_prefix("ARG ")
                && let Some((key, value)) = rest.trim().split_once('=')
            {
                args.insert(key.trim().to_owned(), value.trim().to_owned());
            }
        }
        args
    }

    /// Returns the instructions belonging to the final `FROM` stage.
    fn final_stage_instructions(instructions: &[String]) -> &[String] {
        let start = instructions
            .iter()
            .rposition(|line| line.starts_with("FROM "))
            .expect("Containerfile must contain at least one FROM stage");
        &instructions[start..]
    }

    /// Parses a dotted numeric version (`major.minor` or `major.minor.patch`) into `(major, minor, patch)`.
    fn parse_version_tuple(raw: &str) -> (u32, u32, u32) {
        let mut parts = raw.trim().split('.');
        let major = parts
            .next()
            .expect("version major")
            .parse::<u32>()
            .expect("numeric major");
        let minor = parts
            .next()
            .expect("version minor")
            .parse::<u32>()
            .expect("numeric minor");
        let patch = parts.next().map_or(0, |p| p.parse::<u32>().expect("numeric patch"));
        (major, minor, patch)
    }

    /// Returns `true` when `value` is a lowercase or uppercase hex string of exact length `len`.
    fn is_hex_of_len(value: &str, len: usize) -> bool {
        value.len() == len && value.bytes().all(|b| b.is_ascii_hexdigit())
    }

    #[test]
    fn rust_version_matches_rust_toolchain_channel() {
        let toolchain = read_repo_file("rust-toolchain.toml");
        let channel = toolchain
            .lines()
            .map(str::trim)
            .find_map(|line| {
                let rest = line.strip_prefix("channel")?;
                let (_, value) = rest.split_once('=')?;
                Some(value.trim().trim_matches('"').to_owned())
            })
            .expect("rust-toolchain.toml must declare channel");

        let instructions = logical_instructions(&read_repo_file("Containerfile"));
        let args = global_args(&instructions);
        let container_rust = args
            .get("RUST_VERSION")
            .expect("Containerfile must declare ARG RUST_VERSION");

        assert_eq!(container_rust, &channel);
    }

    #[test]
    fn go_version_is_at_least_agentbus_go_mod() {
        let go_mod = read_repo_file("agentbus/go.mod");
        let required = go_mod
            .lines()
            .map(str::trim)
            .find_map(|line| line.strip_prefix("go ").map(str::trim))
            .expect("agentbus/go.mod must declare a go version");

        let instructions = logical_instructions(&read_repo_file("Containerfile"));
        let args = global_args(&instructions);
        let container_go = args
            .get("GO_VERSION")
            .expect("Containerfile must declare ARG GO_VERSION");

        assert!(
            parse_version_tuple(container_go) >= parse_version_tuple(required),
            "Containerfile GO_VERSION ({container_go}) must be >= agentbus/go.mod ({required})"
        );
    }

    #[test]
    fn downloads_and_versions_are_checksum_pinned_and_verified() {
        let instructions = logical_instructions(&read_repo_file("Containerfile"));
        let args = global_args(&instructions);

        let base_image = args
            .get("BASE_IMAGE")
            .expect("Containerfile must declare ARG BASE_IMAGE");
        let (_, digest) = base_image
            .split_once("@sha256:")
            .unwrap_or_else(|| panic!("BASE_IMAGE must be pinned by @sha256 digest, got: {base_image}"));
        assert!(
            is_hex_of_len(digest, 64),
            "BASE_IMAGE digest must be 64 hex chars, got: {digest}"
        );

        let mut pinned_count = 0usize;
        for key in args.keys() {
            // `RUST_VERSION` selects the toolchain installed by checksum-verified `rustup-init` (`RUSTUP_VERSION` + `RUSTUP_SHA256`).
            if key == "RUST_VERSION" {
                continue;
            }
            let prefix = if let Some(p) = key.strip_suffix("_VERSION") {
                Some(p)
            } else {
                key.strip_suffix("_URL")
            };
            let Some(prefix) = prefix else {
                continue;
            };
            pinned_count += 1;
            let sha256_key = format!("{prefix}_SHA256");
            let sha512_key = format!("{prefix}_SHA512");
            let has_valid_checksum = args.get(&sha256_key).is_some_and(|v| is_hex_of_len(v, 64))
                || args.get(&sha512_key).is_some_and(|v| is_hex_of_len(v, 128));
            assert!(
                has_valid_checksum,
                "ARG {key} must have a matching {sha256_key} (64 hex) or {sha512_key} (128 hex)"
            );
        }
        assert!(
            pinned_count >= 6,
            "expected pinned toolchains and CLIs, found {pinned_count}"
        );

        let curl_runs: Vec<&String> = instructions
            .iter()
            .filter(|line| line.starts_with("RUN ") && (line.contains("curl -") || line.contains("curl http")))
            .collect();
        assert!(!curl_runs.is_empty(), "Containerfile must have curl download steps");
        for run in curl_runs {
            assert!(
                run.contains("sha256sum -c") || run.contains("sha512sum -c"),
                "every curl download must be verified with sha256sum -c or sha512sum -c: {run}"
            );
        }
    }

    #[test]
    fn final_stage_configures_prompts_autoupdater_entrypoint_and_cmd() {
        let instructions = logical_instructions(&read_repo_file("Containerfile"));
        let final_stage = final_stage_instructions(&instructions);

        let has_prompts_env = final_stage.iter().any(|line| {
            line.starts_with("ENV ") && line.contains("AGENTS_PROMPTS_DIR=/usr/local/share/team-agents/prompts")
        });
        assert!(
            has_prompts_env,
            "final stage must set ENV AGENTS_PROMPTS_DIR=/usr/local/share/team-agents/prompts"
        );

        let has_prompts_copy = final_stage
            .iter()
            .any(|line| line == "COPY prompts/ /usr/local/share/team-agents/prompts/");
        assert!(
            has_prompts_copy,
            "final stage must COPY prompts/ to /usr/local/share/team-agents/prompts/"
        );

        let has_disable_autoupdater = final_stage
            .iter()
            .any(|line| line.starts_with("ENV ") && line.contains("DISABLE_AUTOUPDATER=1"));
        assert!(
            has_disable_autoupdater,
            "final stage must set ENV DISABLE_AUTOUPDATER=1"
        );

        let entrypoint = final_stage
            .iter()
            .find(|line| line.starts_with("ENTRYPOINT "))
            .expect("final stage must declare ENTRYPOINT");
        assert_eq!(entrypoint, r#"ENTRYPOINT ["/usr/local/bin/agent"]"#);

        let cmd = final_stage
            .iter()
            .find(|line| line.starts_with("CMD "))
            .expect("final stage must declare CMD");
        assert_eq!(cmd, r#"CMD ["daemon"]"#);
    }

    #[test]
    fn containerignore_excludes_build_and_vcs_artifacts() {
        let text = read_repo_file(".containerignore");
        let entries: Vec<&str> = text
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with('#'))
            .collect();

        for required in ["target/", "build/", ".git/", "task-*.md", "node_modules/"] {
            assert!(
                entries.contains(&required),
                ".containerignore must list {required:?}; found {entries:?}"
            );
        }
    }

    #[test]
    fn containerfile_configures_github_credential_helper_and_makefile_target() {
        let containerfile = read_repo_file("Containerfile");
        assert!(
            containerfile.contains("credential.https://github.com.helper"),
            "Containerfile must configure git credential.https://github.com.helper"
        );
        assert!(
            containerfile.contains("/usr/bin/gh auth git-credential"),
            "Containerfile must wire gh auth git-credential"
        );
        assert!(
            containerfile.contains("/run/secrets/team-agents-gh-token"),
            "Containerfile credential helper must read mounted Podman secret /run/secrets/team-agents-gh-token"
        );

        let makefile = read_repo_file("Makefile");
        assert!(
            makefile.contains("IMAGE ?= localhost/team-agents:latest"),
            "Makefile must default IMAGE to localhost/team-agents:latest"
        );
        let target_block: Vec<&str> = makefile
            .lines()
            .skip_while(|line| !line.starts_with("container-build:"))
            .take(5)
            .collect();
        assert!(!target_block.is_empty(), "Makefile must define container-build target");
        let joined = target_block.join("\n");
        assert!(
            joined.contains("$(TEST_LOCK)"),
            "container-build must run under $(TEST_LOCK)"
        );
        assert!(
            joined.contains("podman build"),
            "container-build must invoke podman build"
        );
    }

    #[test]
    fn base_tools_install_python3_for_the_sandbox_tests() {
        let instructions = logical_instructions(&read_repo_file("Containerfile"));
        let apt_install = instructions
            .iter()
            .find(|line| line.starts_with("RUN apt-get update") && line.contains("apt-get install"))
            .expect("Containerfile must install its system packages with apt-get");
        assert!(
            apt_install.split_whitespace().any(|word| word == "python3"),
            "the gate's sandbox tests run /usr/bin/python3: {apt_install}"
        );
    }

    #[test]
    fn base_tools_install_the_pinned_gate_tools_onto_the_path_of_the_runs() {
        let instructions = logical_instructions(&read_repo_file("Containerfile"));
        assert!(
            instructions
                .iter()
                .any(|line| line.starts_with("COPY ") && line.contains("tools/install-linters.sh")),
            "the image must take the pins of cargo-nextest and the linters from tools/install-linters.sh"
        );
        let install = instructions
            .iter()
            .find(|line| line.starts_with("RUN ") && line.contains("install-linters.sh"))
            .expect("Containerfile must run tools/install-linters.sh");
        assert!(
            install.contains("CARGO_HOME=/usr/local/cargo"),
            "cargo-nextest must go to /usr/local/cargo/bin, on the runs' PATH and not under the cargo volume: {install}"
        );
        assert!(
            install.contains("/usr/local/bin"),
            "the linters must go to /usr/local/bin, on the runs' PATH: {install}"
        );
    }

    /// Codex CLI starts `codex-code-mode-host` and `codex-exec-server` from the directory of `codex`; without them every
    /// Codex run in the container fails before its first tool call.
    #[test]
    fn runtime_ships_the_codex_helpers_next_to_codex_with_pinned_checksums() {
        let instructions = logical_instructions(&read_repo_file("Containerfile"));
        let args = global_args(&instructions);
        for key in ["CODEX_CODE_MODE_HOST_SHA256", "CODEX_EXEC_SERVER_SHA256"] {
            assert!(
                args.get(key).is_some_and(|v| is_hex_of_len(v, 64)),
                "Containerfile must pin ARG {key} (64 hex)"
            );
        }
        let final_stage = final_stage_instructions(&instructions);
        let codex_copy = final_stage
            .iter()
            .find(|line| line.starts_with("COPY --from=cli-codex "))
            .expect("final stage must COPY from the cli-codex stage");
        for helper in ["/out/codex-code-mode-host", "/out/codex-exec-server"] {
            assert!(
                codex_copy.contains(helper) && codex_copy.ends_with(" /usr/local/bin/"),
                "the cli-codex COPY must install {helper} into /usr/local/bin/ next to codex: {codex_copy}"
            );
        }
    }
}
