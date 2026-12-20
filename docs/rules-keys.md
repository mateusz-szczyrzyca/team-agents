# Project/Machine-Wide Keys and Constants

This document catalogs all project/machine-wide keys and listed constants used throughout the team-agents system.

## Configuration File Keys (agents.toml)

### Top-Level Keys
- `language` - Language for human-readable content
- `[agents.NAME]` - Normal agent or worker configuration
- `[investigators.NAME]` - Investigator configuration  
- `[accounts.NAME]` - Account configuration
- `[tiers]` - Agent tier classification
- `[workers]` - Worker behavior settings
- `[build]` - Build/cache settings
- `[binaries]` - Binary paths and settings
- `[serena]` - Serena (code search) settings
- `[watchdog]` - Timeout and monitoring settings
- `[limits]` - Resource and rate limiting settings
- `[review]` - Review process settings
- `[security]` - Security review settings
- `[split]` - Task splitting settings
- `[plan]` - Plan tracking settings
- `[replacement]` - Task replacement settings
- `[git]` - Git identity settings
- `[github]` - GitHub integration settings
- `[notifications]` - Notification settings
- `[questions]` - Questions handling settings
- `[history]` - History database settings
- `[log]` - Logging settings
- `[snapshot]` - Worktree snapshot settings
- `[restart]` - Restart behavior settings
- `[session]` - Session context settings
- `[merge]` - Merge conflict handling settings
- `[publish]` - Publication settings
- `[web]` - Web dashboard settings
- `[repos.NAME]` - Repository-specific settings
- `[disk]` - Disk space settings
- `[sandbox]` - Sandbox security settings
- `[verify]` - Verification settings
- `[control]` - Daemon control settings

### Agent/Investigator Keys
- `cli` - Model CLI identifier
- `model` - Specific model to use
- `args` - Additional CLI arguments
- `max_context` - Context token limit
- `context` - Model context window
- `output` - Model output limit
- `capabilities` - Declared agent capabilities
- `account` - Account association
- `sandbox` - Per-agent sandbox mode

### Account Keys
- `owner` - Account owner identifier
- `env` - Non-secret environment variables
- `max_runs` - Concurrent run limit
- `hold_at` - Rate limit threshold

### Tier Keys
- `normal` - Normal agents list
- `workers` - Worker agents list

### Build Keys
- `incremental` - Incremental compilation setting

### Binaries Keys
- `claude`, `codex`, `agy`, `opencode`, `agentbus` - CLI binary paths
- `serena` - Serena binary path
- `agent_path` - Agent PATH directories

### Watchdog/Limits Keys
- `hang_minutes` - Hang detection timeout
- `hang_strikes` - Hang tolerance count
- `loop_failures` - Loop failure tolerance
- `asleep_minutes` - Sleep detection timeout
- `nothing_wake_minutes` - Wake timeout for idle tasks
- `max_turns` - Turn limit per run
- `turn_limit_resumes` - Turn limit retry count
- `quota_pause_minutes` - Quota pause duration
- `rate_limit_pause_minutes` - Rate limit pause duration
- `idle_team_minutes` - Idle team removal timeout
- `idle_team_restarts` - Idle team restart budget
- `tail_lines` - Error recognition line count
- `wake_ups_per_message` - Message wake-up limit
- `share_answer_minutes` - Share response deadline
- `runs_per_agent` - Concurrent run limit per agent
- `runs_per_worker` - Concurrent run limit per worker
- `round_minutes` - Round timeout
- `lead_shift_minutes` - Lead shift timeout
- `idle_run_minutes` - Idle run timeout
- `run_memory_max_mib` - Memory limit per run
- `run_cpu_percent` - CPU usage limit per run
- `run_tasks_max` - Process/thread limit per run

### Review Keys
- `min_first_full_reviews` - Minimum review count
- `allow_second_opinion_on_blocker` - Second opinion permission
- `fix_passes` - Fix attempt limit
- `check_passes` - Pre-review check limit
- `replace_after_minutes` - Reviewer replacement timeout

### Security Keys
- `check` - Security check policy
- `paths` - Security-sensitive paths
- `agents` - Security checkers
- `document` - Threat documentation path

### Plan Keys
- `roles` - Roles that maintain plans
- `bounces` - Plan bounce tolerance
- `check_seconds` - Command check timeout
- `check_refuse` - Refused command prefixes

### Workers Keys
- `tries` - Worker retry attempts
- `seconds` - Worker timeout
- `wait_seconds` - Worker queue timeout
- `steps_per_task` - Steps per task limit
- `step_wait_minutes` - Step wait timeout
- `gate_triage` - Gate triage setting
- `checklist_minutes` - Checklist timeout
- `judge_last` - Judgment sample size
- `poor_percent` - Poor performance threshold

### Split Keys
- `part_limit` - Part size limit
- `corrections` - Correction tolerance
- `unit` - Size measurement unit

### Restart Keys
- `session` - Session restart policy

### Replacement Keys
- `new_sessions` - New session budget
- `agents` - Replacement agent list
- `mode` - Replacement mode
- `replacements` - Replacement budget
- `rejections` - Rejection tolerance
- `limit_retries` - Limit retry budget
- `limit_wait_minutes` - Limit wait timeout
- `busy_after` - Busy handover timeout

### Git Keys
- `name` - Git author/committer name
- `email` - Git author/committer email
- `signing_key` - Git signing key path

### GitHub Keys
- `trusted_accounts` - Trusted GitHub accounts
- `api_base` - GitHub API base URL
- `agent_access` - GitHub access level

### Notifications Keys
- `command` - Notification command
- `directory` - Notification directory

### Questions Keys
- `open` - Editor auto-opening
- `vscode_server_dirs` - VS Code server directories
- `editor` - Questions editor command

### Web Keys
- `listen` - Dashboard listen address
- `allowed_logins` - Allowed dashboard logins

### History Keys
- `enabled` - History recording
- `max_text_bytes` - Text field size limit
- `keep_days` - History retention

### Log Keys
- `level` - Log level
- `call_output_bytes` - Call output limit
- `calls_keep_days` - Call retention

### Snapshot Keys
- `warn_mb` - Snapshot size warning threshold
- `keep` - Snapshots to retain

### Repos Keys
- `base_branch` - Base branch name
- `gate` - Gate command
- `gate_timeout_minutes` - Gate timeout
- `gates_at_once` - Concurrent gates
- `publication` - Publication mode

### Repos Checks Keys
- `test_paths` - Test file patterns
- `code_paths` - Source code patterns
- `protected_paths` - Protected file patterns
- `versioned_dirs` - Versioned directory patterns
- `worker_paths` - Worker-editable paths
- `commit_guard` - Commit guard setting
- `worker_checklist` - Worker checklist path

### Repos Release Keys
- `whatsnew` - Release notes file
- `fragment` - Release notes fragment
- `tags` - Crate/module tags

### Disk Keys
- `low_free_gb` - Low disk space warning
- `min_free_gb` - Minimum disk space requirement

### Merge Keys
- `investigator_pass` - Investigator conflict pass
- `conflict_passes` - Conflict resolution passes

### Publish Keys
- `tries` - Publication attempts

### Sandbox Keys
- `mode` - Sandbox mode
- `extra_writable` - Extra writable paths
- `extra_readable` - Extra readable paths

### Verify Keys
- `sandbox` - Verification sandbox
- `keep_target` - Build directory retention
- `census` - Test inventory census

### Control Keys
- `require_token` - Token requirement

## Secrets File Keys (secrets.toml)

### Top-Level Keys
- `github_token` - GitHub authentication token
- `github_read_token` - Read-only GitHub token
- `[agent_env]` - Agent environment variables
- `[notification_env]` - Notification environment variables
- `[account_env.NAME]` - Account secret environment variables

## Rust Constants

### Agent Runtime Constants
- `MAX_TITLE_BYTES` = 200 - Maximum notification title size
- `MAX_BODY_BYTES` = 65536 - Maximum notification body size
- `MAX_COMMAND_OUTPUT_BYTES` = 65536 - Maximum command output size
- `MAX_DIAGNOSTIC_CHARS` = 2048 - Maximum diagnostic text length
- `MAX_PER_SECOND` = 100 - Maximum notifications per second
- `MAX_SHOWN_BYTES` = 1048576 - Maximum finding text size
- `VERIFY_DIAGNOSTICS` = "AGENT_VERIFY_DIAGNOSTICS" - Environment variable for verification diagnostics

### Agent Core Constants
- `MAX_TASK_LIST_BYTES` = 1048576 - Maximum task list file size
- `MAX_QUESTIONS_BYTES` = 1048576 - Maximum questions file size
- `MAX_NAME_LEN` = 32 - Maximum name length
- `MAX_BRANCH_LEN` = 255 - Maximum branch name length
- `MAX_REQUEST_BYTES` = 2097152 - Maximum request size
- `MAX_FRAME_BYTES` = 33554432 - Maximum frame size
- `DEFAULT_MAX_TEXT_BYTES` = 1048576 - Default text field size limit
- `LARGEST_MAX_TEXT_BYTES` = 268435456 - Largest text field size limit
- `PROTOCOL_VERSION` = 3 - Protocol version
- `PROMPTS_DIR` = "prompts" - Prompts directory name

### Configuration Constants
- `MAX_CONFIG_BYTES` = 1048576 - Maximum configuration file size
- `MAX_SECRETS_BYTES` = 65536 - Maximum secrets file size
- `MAX_SECRET_LEN` = 8192 - Maximum secret value length

## Go Constants (agentbus)

### Error Classes
- `InvalidArgument` - Invalid argument error
- `NotFound` - Not found error
- `NotInTeam` - Not in team error
- `Permission` - Permission error
- `Conflict` - Conflict error
- `InvalidState` - Invalid state error
- `Storage` - Storage error
- `UnknownTool` - Unknown tool error
- `Process` - Process error

### Log Events
- `agent_assigned` - Agent assigned to task
- `agent_paused` - Agent paused
- `agent_resumed` - Agent resumed
- `agent_stopped` - Agent stopped
- `answer_received` - Answer received
- `bus_down` - Bus connection lost
- `checkpoint_saved` - Checkpoint saved
- `command_run` - Command executed
- `config_loaded` - Configuration loaded
- `daemon_started` - Daemon started
- `daemon_stopping` - Daemon stopping
- `decision_taken` - Decision made
- `disk_space_low` - Low disk space warning
- `error_logged` - Error logged
- `file_committed` - File committed
- `gate_passed` - Gate passed
- `gate_failed` - Gate failed
- `git_error` - Git error occurred
- `history_recorded` - History recorded
- `investigation_assigned` - Investigation assigned
- `investigation_finished` - Investigation finished
- `item_published` - Item published
- `message_posted` - Message posted
- `notification_sent` - Notification sent
- `plan_updated` - Plan updated
- `pull_request_opened` - Pull request opened
- `question_asked` - Question asked
- `rate_limit_event` - Rate limit encountered
- `reservation_made` - Reservation made
- `reservation_released` - Reservation released
- `resource_allocated` - Resource allocated
- `resource_deallocated` - Resource deallocated
- `round_closed` - Round closed
- `round_opened` - Round opened
- `run_ended` - Run ended
- `run_started` - Run started
- `secret_redacted` - Secret redacted
- `session_created` - Session created
- `session_resumed` - Session resumed
- `snapshot_taken` - Snapshot taken
- `state_saved` - State saved
- `task_abandoned` - Task abandoned
- `task_created` - Task created
- `task_failed` - Task failed
- `task_finished` - Task finished
- `task_handed_over` - Task handed over
- `task_queued` - Task queued
- `task_removed` - Task removed
- `task_resumed` - Task resumed
- `task_started` - Task started
- `team_created` - Team created
- `team_removed` - Team removed
- `tool_called` - Tool called
- `warning_logged` - Warning logged
- `worker_assigned` - Worker assigned
- `worker_finished` - Worker finished

## Environment Variables

### System Environment
- `OPENCODE_SESSION_ID` - Current session identifier
- `AGENT_PUBLICATION` - Publication mode override
- `AGENT_VERIFY_DIAGNOSTICS` - Verification diagnostics flag

### CLI Environment
- `CLAUDE_CONFIG_DIR` - Claude configuration directory
- `CODEX_HOME` - Codex home directory
- `OPENROUTER_API_KEY` - OpenRouter API key
- `GITHUB_TOKEN` - GitHub token
- `GH_TOKEN` - GitHub token (alternative)
- Various provider-specific keys

## File Paths

### Configuration Paths
- `agents.toml` - Main configuration file
- `secrets.toml` - Secrets configuration file
- `prompts/` - Prompt templates directory
- `history.db` - History database
- `agent.sock` - Control socket
- `state.json` - State file
- `run-config/` - Runtime configuration directory
- `notifications/` - Notifications directory
- `tasks/` - Tasks directory
- `verify/` - Verification directory
- `snapshots/` - Snapshots directory

### Repository Paths
- `WhatsNew.md` - Release notes file
- `changes/next.md` - Release notes fragment
- `Cargo.lock` - Cargo lock file
- `Cargo.toml` - Cargo manifest
- `config/agents.example.toml` - Example configuration
- `docs/` - Documentation directory
- `crates/*/` - Workspace crates
- `agentbus/` - Agent bus directory