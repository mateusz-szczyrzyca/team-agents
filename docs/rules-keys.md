# Where each configuration value is read

Base commit: `d4103ee90` (main, 20.12.2026, agent 0.398.0 · agent-core 0.333.0 · agent-runtime 0.274.0 · agent-web 0.151.0).
Every `file:line` below was read at that commit. This is a facts table for the rules-file work: it names each key of
the sections of the rules-file table, the constants of A-01 to A-06, A-08, A-32 and A-33, where the value is read, its
default today, which side of the rules/machine-wide split it belongs to, and every production call site that reads it,
grouped by the daemon's area. It proposes nothing.

How to read the columns:

- **Key or constant**: the key as `agents.toml` spells it, or the constant/assumption ID of
  [`project-assumptions.md`](project-assumptions.md).
- **Read at**: the struct field, parser or accessor in `crates/agent-core/src/config*` that holds the value.
- **Default**: the value when the key is absent (code default; a different example value is named).
- **Column**: `rules file` — a key of a project section, which may also be set in `rules/<repo>.toml`; `machine-wide` —
  stays in `agents.toml` only; `constant` — a fixed value or prompt text, not a configuration key.
- **Call sites**: production code that reads the effective configuration, grouped by the daemon's area (`rounds`,
  `review`, `merge`, `publish`, `plan`, `split`, `workers`, `replacement`, `commit reminder`, `Serena`, `session`,
  `restart`, `investigations`); reads outside those areas are under `other`. Config parsing, validation and tests are
  not call sites.

## Project sections and their keys

| Key or constant | Read at | Default | Column | Call sites |
|---|---|---|---|---|
| `[repo] base_branch` | `crates/agent-core/src/config.rs:394` | required | rules file | rounds: `crates/agent/src/daemon/owner/rounds/checks.rs:491`, `crates/agent/src/daemon/owner/rounds/conflicts.rs:235,1349,1433`; merge: `crates/agent/src/daemon/owner/rounds/merges.rs:992,1233`; publish: `crates/agent/src/daemon/owner/rounds/publish.rs:1249,1381,2048,2135,2590`; plan: `crates/agent/src/daemon/owner/plan.rs:200,1357`; other: `crates/agent-runtime/src/debug/collect.rs:1294`, `crates/agent/src/commands/guard.rs:706,715,728,729`, `crates/agent/src/daemon/owner/teams.rs:1159`, `crates/agent/src/daemon/owner/start.rs:676` |
| `[repo] gate` | `crates/agent-core/src/config.rs:396` | required | rules file | other: `crates/agent/src/daemon/owner/gate.rs:63,135,393` (the gate service reads the command; the same value is shown in `crates/agent/src/daemon/owner/rounds/prompts.rs:662,665`) |
| `[repo] gate_timeout_minutes` | `crates/agent-core/src/config.rs:398` | 30 | rules file | other: `crates/agent/src/daemon/owner/gate.rs:394` |
| `[repo] publication` | `crates/agent-core/src/config.rs:412` | `"integration"` | rules file | other: `crates/agent/src/daemon/team/form.rs:243` (recorded on the team; the team's mode is then read at `crates/agent/src/daemon/owner/rounds/publish.rs:953,1342,1480,2495,2587`, `crates/agent/src/daemon/owner/rounds/merges.rs:133,226,307,332,1183`, `crates/agent/src/daemon/owner/rounds/checks.rs:574`, `crates/agent/src/daemon/team/assign.rs:107`, `crates/agent/src/daemon/team/prompts.rs:364,411`, `crates/agent/src/daemon/owner/start.rs:511`, `crates/agent-runtime/src/run/launch.rs:186`) |
| `[repo.checks] test_paths` | `crates/agent-core/src/config.rs:458`, `crates/agent-core/src/config.rs:573` | `[]` | rules file | rounds: `crates/agent-core/src/decide/checks.rs:659,682,751,776,794,806,943`, `crates/agent-core/src/decide/commit_guard.rs:31,114`, `crates/agent-core/src/decide/checks/versions.rs:236`; publish: `crates/agent/src/daemon/owner/rounds/publish.rs:2058`; other: `crates/agent-runtime/src/run/second_look.rs:104` |
| `[repo.checks] code_paths` | `crates/agent-core/src/config.rs:460`, `crates/agent-core/src/config.rs:575` | `[]` | rules file | rounds: `crates/agent-core/src/decide/checks.rs:776` |
| `[repo.checks] protected_paths` | `crates/agent-core/src/config.rs:462`, `crates/agent-core/src/config.rs:578` | `[]` | rules file | rounds: `crates/agent-core/src/decide/checks.rs:614` |
| `[repo.checks] commit_guard` | `crates/agent-core/src/config.rs:403,464` | true | rules file | rounds: `crates/agent-runtime/src/run/second_look.rs:104`; other: `crates/agent-runtime/src/run/launch.rs:324`, `crates/agent/src/commands/guard.rs:663` |
| `[repo.checks] versioned_dirs` | `crates/agent-core/src/config.rs:406,466` | `[]` (rule off) | rules file | rounds: `crates/agent/src/daemon/owner/rounds/checks.rs:567`, `crates/agent/src/daemon/owner/rounds/release_conflicts.rs:118`; merge: `crates/agent/src/daemon/owner/rounds/release_commit.rs:313,361` |
| `[repo.checks] worker_paths` | `crates/agent-core/src/config.rs:415,468` | `[]` (unmarked steps stay with holder) | rules file | workers: `crates/agent/src/daemon/owner/worker_steps.rs:321` |
| `[repo.checks] worker_checklist` | `crates/agent-core/src/config.rs:409,470` | none (off) | rules file | workers: `crates/agent/src/daemon/owner/rounds/checklist.rs:199` |
| `[repo.release] whatsnew` | `crates/agent-core/src/config.rs:423` | required when table present; table absent = off | rules file | merge: `crates/agent/src/daemon/owner/rounds/release_commit.rs:380,394`; publish: `crates/agent/src/daemon/owner/rounds/prompts.rs:520`; other: `crates/agent-core/src/decide/checks/release.rs:51,95`, `crates/agent-core/src/release_plan.rs:72,105`, `crates/agent/src/daemon/owner/rounds/release_conflicts.rs:114`, `crates/agent/src/daemon/owner/rounds/checks/release.rs:56` |
| `[repo.release] fragment` | `crates/agent-core/src/config.rs:425` | required when table present | rules file | merge: `crates/agent/src/daemon/owner/rounds/release_commit.rs:339,381,402,413`, `crates/agent/src/daemon/owner/rounds/release_conflicts.rs:118`; other: `crates/agent-core/src/decide/checks/release.rs:89,90,94,104,112,123`, `crates/agent-core/src/release_plan.rs:72,104`, `crates/agent-runtime/src/github.rs:317`, `crates/agent/src/daemon/owner/rounds/checks/release.rs:55` |
| `[repo.release] tags` | `crates/agent-core/src/config.rs:427` | required when table present | rules file | merge: `crates/agent/src/daemon/owner/rounds/release_commit.rs:382,388`; other: `crates/agent-core/src/release.rs:312`, `crates/agent-core/src/release_plan.rs:104`, `crates/agent-core/src/fragment.rs:60`, `crates/agent-core/src/decide/checks/release.rs:109,118` |
| `[repo.stages] before_task_starts` | `crates/agent-core/src/config/stages.rs:362` | `[]` | rules file | start: `crates/agent/src/daemon/owner/teams.rs` (`agent run` runs the checks on the base tip before creating anything; a failure refuses the run, or holds the team when the check has `wait = true`) |
| `[repo.stages] before_pr_published` | `crates/agent-core/src/config/stages.rs:364` | `[]` | rules file | other: `crates/agent/src/daemon/owner/gate.rs:399` (the gate runs them) |
| `[repo.stages] after_pr_published` | `crates/agent-core/src/config/stages.rs:366` | `[]` | rules file | after publish: `crates/agent/src/daemon/owner/rounds/stages.rs`; gate: `crates/agent/src/daemon/gate.rs` (the stage runner) |
| `[repo.stages] before_pr_merged` | `crates/agent-core/src/config/stages.rs:368` | `[]` | rules file | — (read only by configuration parsing) |
| `[repo.stages] after_pr_merged` | `crates/agent-core/src/config/stages.rs:370` | `[]` | rules file | after merge: `crates/agent/src/daemon/owner/rounds/stages.rs`; gate: `crates/agent/src/daemon/gate.rs` (the stage runner) |
| `[repo.stages] before_task_closes` | `crates/agent-core/src/config/stages.rs:372` | `[]` | rules file | acceptance: `crates/agent/src/daemon/team/form.rs`, `crates/agent/src/daemon/owner/rounds/stages.rs`; gate: `crates/agent/src/daemon/gate.rs` (the stage runner) |
| `[repo.stages] retry_minutes` | `crates/agent-core/src/config/stages.rs:374` | 10 | rules file | start: `crates/agent/src/daemon/owner/teams.rs`; acceptance retry: `crates/agent/src/daemon/owner/rounds/stages.rs` |
| `[repo.stages] task_checks` | `crates/agent-core/src/config/stages.rs:376` | true | rules file | — (read only by configuration parsing; the daemon does not act on it yet) |
| `[repo.stages] check wait` | `crates/agent-core/src/config/stages.rs:201` | false | rules file | start: `crates/agent/src/daemon/owner/teams.rs` (`wait = true` holds the team until the failed `before_task_starts` check passes) |
| `[repo.stages] check on_fail` | `crates/agent-core/src/config/stages.rs:203` | `notify` (`ask_human` in `before_task_closes`) | rules file | — (read only by configuration parsing; the daemon does not act on it yet) |
| `[repo.stages] check follow_up` | `crates/agent-core/src/config/stages.rs:205` | none (required with `on_fail = "follow_up_task"`) | rules file | — (the daemon reads and copies the file at start; does not act on it yet) |
| `[limits] round_minutes` | `crates/agent-core/src/config.rs:697` | 0 in code (off); example file 120 | rules file | rounds: `crates/agent/src/daemon/owner/round_limit.rs:188` |
| `[limits] lead_shift_minutes` | `crates/agent-core/src/config.rs:700` | 0 in code (off); example file 120; at most 1440 | rules file | rounds: `crates/agent/src/daemon/owner/shift.rs:47`, `crates/agent-core/src/decide/shift.rs:63,69`; other: `crates/agent-web/src/current_shifts.rs:54`, `crates/agent-web/src/models.rs:383`, `crates/agent/src/commands/status.rs:1465` |
| `[limits] idle_team_minutes` | `crates/agent-core/src/config.rs:671` | 120 (0 = off) | rules file | rounds: `crates/agent/src/daemon/owner/idle.rs:19` |
| `[limits] idle_team_restarts` | `crates/agent-core/src/config.rs:673` | 1 | rules file | — (no production code reads it; reserved) |
| `[limits] idle_run_minutes` | `crates/agent-core/src/config.rs:703` | 5 (0 = no bound) | rules file | rounds: `crates/agent/src/daemon/owner/outside_round.rs:164,197` |
| `[limits] max_turns` | `crates/agent-core/src/config.rs:675` | 300 | rules file | other: `crates/agent-runtime/src/run/launch.rs:486` (configured value); `crates/agent-runtime/src/cli/claude.rs:129` reads `Limits::default().max_turns` and ignores the configured value |
| `[limits] turn_limit_resumes` | `crates/agent-core/src/config.rs:677` | 3 | rules file | rounds: `crates/agent-core/src/decide/ladder.rs:101`, `crates/agent-core/src/decide/outcome.rs:924`, `crates/agent/src/daemon/owner.rs:4121` |
| `[limits] wake_ups_per_message` | `crates/agent-core/src/config.rs:686` | 2 | rules file | rounds: `crates/agent/src/daemon/owner/wakes.rs:60,128,148` |
| `[limits] share_answer_minutes` | `crates/agent-core/src/config.rs:689` (via `share_answer_period`, `:751`) | 60 (0 = no deadline) | rules file | rounds: `crates/agent/src/daemon/owner/shares.rs:78` |
| `[limits] quota_pause_minutes` | `crates/agent-core/src/config.rs:679` | 30 | machine-wide | rounds: `crates/agent-core/src/decide/outcome.rs:557`, `crates/agent/src/daemon/settle.rs:104`; review: `crates/agent-core/src/decide/investigator.rs:165` |
| `[limits] rate_limit_pause_minutes` | `crates/agent-core/src/config.rs:681` | 5 | machine-wide | rounds: `crates/agent-core/src/decide/outcome.rs:558`, `crates/agent/src/daemon/settle.rs:105`; review: `crates/agent-core/src/decide/investigator.rs:167` |
| `[limits] tail_lines` | `crates/agent-core/src/config.rs:683` | 30 | machine-wide | rounds: `crates/agent-core/src/decide/outcome.rs:320,1013`, `crates/agent-runtime/src/run.rs:1294` |
| `[limits] runs_per_agent` | `crates/agent-core/src/config.rs:692` | 1 (0 = no limit) | machine-wide | other: `crates/agent-core/src/decide/slot.rs:42`, `crates/agent-core/src/decide/slot.rs:127`, `crates/agent-core/src/protocol/reply.rs:863`, `crates/agent/src/commands/run.rs:369`, `crates/agent/src/daemon/owner.rs:1667`, `crates/agent/src/daemon/owner.rs:1840`, `crates/agent/src/daemon/owner.rs:3808` |
| `[limits] runs_per_worker` | `crates/agent-core/src/config.rs:694` | 1 (0 = no limit) | machine-wide | other: `crates/agent-core/src/decide/slot.rs:41`, `crates/agent-core/src/decide/slot.rs:127`, `crates/agent-core/src/protocol/reply.rs:863`, `crates/agent/src/commands/run.rs:369`, `crates/agent/src/daemon/owner.rs:1667`, `crates/agent/src/daemon/owner.rs:1840`, `crates/agent/src/daemon/owner.rs:3808`, `crates/agent/src/daemon/owner/teams.rs:1635`, `crates/agent/src/daemon/owner/worker_result/again.rs:95` |
| `[limits] run_memory_max_mib` | `crates/agent-core/src/config.rs:706` (via `run_limits`, `:757`) | 0 (no limit) | machine-wide | other: `crates/agent-runtime/src/run.rs:1221`, `crates/agent-runtime/src/debug.rs:756`, `crates/agent/src/daemon/mod.rs:468` |
| `[limits] run_cpu_percent` | `crates/agent-core/src/config.rs:709` (via `run_limits`, `:757`) | 0 (no limit) | machine-wide | other: `crates/agent-runtime/src/run.rs:1221`, `crates/agent-runtime/src/debug.rs:756`, `crates/agent/src/daemon/mod.rs:468` |
| `[limits] run_tasks_max` | `crates/agent-core/src/config.rs:711` (via `run_limits`, `:757`) | 0 (no limit) | machine-wide | other: `crates/agent-runtime/src/run.rs:1221`, `crates/agent-runtime/src/debug.rs:756`, `crates/agent/src/daemon/mod.rs:468` |
| `[workers] tries` | `crates/agent-core/src/config.rs:991` (accessor `:1051`) | 2 (a value above 2 acts as 2) | rules file | workers: `crates/agent/src/daemon/owner/worker_result.rs:231,1310` |
| `[workers] seconds` | `crates/agent-core/src/config.rs:993` (accessor `:1057`) | 0 (no limit) | rules file | workers: `crates/agent/src/daemon/owner/worker_seconds.rs:13`, `crates/agent/src/daemon/owner/owned_request.rs:858`, `crates/agent/src/daemon/owner/worker_result.rs:225,785,1303` |
| `[workers] wait_seconds` | `crates/agent-core/src/config.rs:995` (accessor `:1063`) | 600 (0 waits for ever) | rules file | workers: `crates/agent/src/daemon/owner/pool_wait.rs:128` |
| `[workers] steps_per_task` | `crates/agent-core/src/config.rs:997` (accessor `:1039`) | 2 (0 turns automatic assignment off) | rules file | workers: `crates/agent/src/daemon/owner/worker_steps.rs:220,232,320` |
| `[workers] step_wait_minutes` | `crates/agent-core/src/config.rs:999` (accessor `:1045`) | 30 (0 = never) | rules file | workers: `crates/agent/src/daemon/owner/worker_steps.rs:413` |
| `[workers] gate_triage` | `crates/agent-core/src/config.rs:1001` (accessor `:1026`) | false | rules file | workers: `crates/agent/src/daemon/owner/gate.rs:320` |
| `[workers] checklist_minutes` | `crates/agent-core/src/config.rs:1003` (accessor `:1033`) | 15 (0 = do not wait) | rules file | workers: `crates/agent/src/daemon/owner/rounds/checklist.rs:203` |
| `[workers] judge_last` | `crates/agent-core/src/config.rs:1005` (accessor `:1013`) | 10 (0 turns judgement off) | machine-wide | workers: `crates/agent/src/daemon/owner/worker_quality.rs:23` |
| `[workers] poor_percent` | `crates/agent-core/src/config.rs:1007` (accessor `:1019`) | 50 (1 to 100) | machine-wide | workers: `crates/agent/src/daemon/owner/worker_quality.rs:23` |
| `[replacement] new_sessions` | `crates/agent-core/src/config/replacement.rs:17` (accessor `:56`) | 1 (0 to 10) | rules file | replacement: `crates/agent/src/daemon/owner.rs:4256` |
| `[replacement] agents` | `crates/agent-core/src/config/replacement.rs:19` (accessor `:62`) | `[]` | machine-wide (names agents) | replacement: `crates/agent/src/daemon/owner/teams.rs:1056`, `crates/agent/src/daemon/owner/teams.rs:1057`, `crates/agent/src/daemon/owner/teams.rs:1082`, `crates/agent/src/daemon/owner/teams.rs:1099,1144`, `crates/agent/src/daemon/owner/teams.rs:1127`, `crates/agent/src/daemon/owner/shift.rs:52`, `crates/agent/src/daemon/owner/takeover.rs:565`, `crates/agent/src/daemon/owner/held_handover.rs:70`; other: `crates/agent-web/src/current_shifts.rs:83`, `crates/agent/src/commands/run.rs:368` |
| `[replacement] mode` | `crates/agent-core/src/config/replacement.rs:21` (accessor `:68`) | `"auto"` | rules file | replacement: `crates/agent/src/daemon/owner/takeover.rs:189,244`, `crates/agent/src/daemon/owner/teams.rs:1099,1143`, `crates/agent/src/daemon/owner/last_step.rs:161`, `crates/agent/src/daemon/owner.rs:4090`; split: `crates/agent-core/src/decide/part.rs:126,132,133,139,167`, `crates/agent-core/src/decide/assign/dispatch.rs:43,48,56,66,79,269,362,378,379,382` |
| `[replacement] replacements` | `crates/agent-core/src/config/replacement.rs:23` (accessor `:74`) | 1 (0 to 10) | rules file | replacement: `crates/agent/src/daemon/owner/takeover.rs:195`, `crates/agent/src/daemon/owner/held_handover.rs:67` |
| `[replacement] rejections` | `crates/agent-core/src/config/replacement.rs:25` (accessor `:80`) | 5 (0 to 10; 0 = no limit) | rules file | other: `crates/agent/src/daemon/owner.rs:1061`, `crates/agent-core/src/decide/rejection/found.rs:96` |
| `[replacement] busy_after` | `crates/agent-core/src/config/replacement.rs:27` (accessor `:86`) | 300 s (0 never) | rules file | replacement: `crates/agent/src/daemon/owner/takeover.rs:644`; other: `crates/agent/src/commands/run.rs:368` |
| `[replacement] limit_retries` | `crates/agent-core/src/config/replacement.rs:29` (accessor `:93`) | 1 (0 to 10) | machine-wide | replacement: `crates/agent/src/daemon/owner.rs:3934` |
| `[replacement] limit_wait_minutes` | `crates/agent-core/src/config/replacement.rs:32` (accessor `:99`) | 60 | machine-wide | replacement: `crates/agent/src/daemon/owner.rs:3935`, `crates/agent/src/daemon/owner/teams.rs:224`, `crates/agent/src/daemon/owner/held_handover.rs:141`, `crates/agent/src/daemon/owner/rounds/replace.rs:164`; review: `crates/agent/src/daemon/owner/rounds/security.rs:171` |
| `[security] check` | `crates/agent-core/src/config/security.rs:30` (accessor `:166`) | `"off"` | rules file | review: `crates/agent/src/daemon/owner/rounds/security.rs:63,499,526`; merge: `crates/agent/src/daemon/owner/rounds/merges.rs:256,275` |
| `[security] paths` | `crates/agent-core/src/config/security.rs:32` (accessor `:172`) | default sandbox/container/control/GitHub/secrets/git/judge/bus/prompt/build paths | rules file (the project's own paths; the default is this repository's) | review: `crates/agent/src/daemon/owner/rounds/security.rs:489` |
| `[security] agents` | `crates/agent-core/src/config/security.rs:34` (accessor `:178`) | `[]` (any free investigator) | machine-wide (names investigators) | review: `crates/agent/src/daemon/review.rs:146,149` |
| `[security] document` | `crates/agent-core/src/config/security.rs:36` (accessor `:184`) | `security/security-threats.md` under `AGENTS_HOME` | rules file (the project's own threat document; the default is this repository's) | review: `crates/agent/src/daemon/owner/rounds/security.rs:283` |
| `[security] level` | `crates/agent-core/src/config/security.rs:40` (accessor `:190`) | `"normal"` | machine-wide | other: `crates/agent/src/commands/status.rs:1234`, `crates/agent/src/daemon/mod.rs:357` |
| `[security] reader_programs` | `crates/agent-core/src/config/security.rs:42` (accessor `:196`) | `["sh", "cat", "head", "tail", "grep", "rg", "ls", "wc", "cut", "sort", "uniq", "nl", "tr", "diff", "find", "sed", "od", "date", "git"]` | machine-wide | — (program resolution and enforcement are deferred) |
| `[review] allow_second_opinion_on_blocker` | `crates/agent-core/src/config.rs:899` (accessor `second_opinion`, `:932`) | true | rules file | review: `crates/agent/src/daemon/owner/rounds/responses.rs:185`, `crates/agent/src/daemon/owner/rounds/prompts.rs:776` |
| `[review] min_first_full_reviews` | `crates/agent-core/src/config.rs:901` (accessor `:926`) | absent = 2 (at least 2) | rules file | review: `crates/agent/src/daemon/owner/rounds/publish.rs:2223`; other: `crates/agent-core/src/decide/team.rs:228,275`, `crates/agent/src/commands/run.rs:557` |
| `[review] fix_passes` | `crates/agent-core/src/config.rs:903` | 5 (0 asks the human at once) | rules file | review: `crates/agent/src/daemon/owner/rounds/verdicts.rs:521`, `crates/agent/src/daemon/owner/rounds/human.rs:88`, `crates/agent/src/daemon/owner/rounds/human.rs:123`, `crates/agent/src/daemon/owner/rounds/human.rs:173`, `crates/agent/src/daemon/owner/rounds/prompts.rs:724,892`, `crates/agent/src/daemon/owner/rounds/publish.rs:2176`, `crates/agent/src/daemon/owner/rounds/security/verdict.rs:315`, `crates/agent/src/daemon/owner/rounds/security/verdict.rs:320`, `crates/agent/src/daemon/owner/rounds/security/verdict.rs:455`, `crates/agent/src/daemon/owner/rounds/security/verdict.rs:459`, `crates/agent/src/daemon/owner/rounds/security/verdict.rs:476`; merge: `crates/agent/src/daemon/merge.rs:256`, `crates/agent/src/daemon/merge.rs:276`; other: `crates/agent/src/daemon/owner/briefing/review.rs:188`, `crates/agent/src/daemon/owner/history.rs:296`, `crates/agent-core/src/decide/round.rs:495` |
| `[review] check_passes` | `crates/agent-core/src/config.rs:906` | 2 (0 asks at once) | rules file | rounds: `crates/agent/src/daemon/owner/rounds/checks.rs:174`, `crates/agent/src/daemon/owner/rounds/checks.rs:272,277,288`; other: `crates/agent-core/src/decide/round.rs:524,602,657` |
| `[review] replace_after_minutes` | `crates/agent-core/src/config.rs:908` | 15 | rules file | review: `crates/agent/src/daemon/owner/rounds/replace.rs:69,129`, `crates/agent/src/daemon/owner/rounds/security.rs:149` |
| `[merge] conflict_passes` | `crates/agent-core/src/config.rs:879` | 3 | rules file | merge: `crates/agent/src/daemon/owner/rounds/merges.rs:815`, `crates/agent/src/daemon/owner/rounds/prompts.rs:500` |
| `[merge] investigator_pass` | `crates/agent-core/src/config.rs:881` | true | rules file | merge: `crates/agent/src/daemon/owner/rounds/merges.rs:774` |
| `[publish] tries` | `crates/agent-core/src/config.rs:858` | 3 | rules file | publish: `crates/agent/src/daemon/owner/rounds/publish.rs:2804,2889` |
| `[plan] roles` | `crates/agent-core/src/config.rs:946` (accessor `:959`) | `["solo","member","coordinator"]` | rules file | plan: `crates/agent-core/src/decide/plan.rs:209`, `crates/agent/src/daemon/owner/plan.rs:1495`, `crates/agent/src/daemon/owner/plan.rs:1501`; other: `crates/agent/src/daemon/owner/start.rs:565,979` |
| `[plan] bounces` | `crates/agent-core/src/config.rs:948` (accessor `:965`) | 3 (0 never sends back) | rules file | plan: `crates/agent-core/src/decide/plan.rs:219`, `crates/agent/src/daemon/owner/plan.rs:1495`, `crates/agent/src/daemon/owner/plan.rs:1501`; other: `crates/agent/src/daemon/owner.rs:4517`, `crates/agent/src/daemon/owner/start.rs:565` |
| `[plan] check_seconds` | `crates/agent-core/src/config.rs:950` (accessor `:971`) | 120 (0 disables command checks) | rules file | plan: `crates/agent/src/daemon/owner/plan.rs:1620`; workers: `crates/agent/src/daemon/owner/worker_result.rs:1038,1197` |
| `[plan] check_refuse` | `crates/agent-core/src/config.rs:952` (accessor `:977`) | `["agent gate","make gate"]` | rules file | plan: `crates/agent/src/daemon/owner/plan.rs:1621`, `crates/agent/src/main.rs:1085`; workers: `crates/agent/src/daemon/owner/worker_result.rs:1038,1198`; other: `crates/agent-runtime/src/plan/check.rs:961,1217` |
| `[split] part_limit` | `crates/agent-core/src/config/split.rs:8,26` | 1500 (0 turns the size check off) | rules file | split: `crates/agent-core/src/decide/split/approval.rs:125,130,136`, `crates/agent/src/daemon/owner/rounds/prompts.rs:343` |
| `[split] corrections` | `crates/agent-core/src/config/split.rs:10,28` | 2 (0 asks the human at the first fault) | rules file | split: `crates/agent-core/src/decide/split/approval.rs:161`, `crates/agent-core/src/state/split/keeping.rs:53,62,90,109`, `crates/agent/src/daemon/owner/split.rs:166` |
| `[split] unit` | `crates/agent-core/src/config/split.rs:31` (accessor `split_unit`, `crates/agent-core/src/config.rs:2230`) | `"lines"` | rules file | split: `crates/agent/src/daemon/owner/split.rs:275,276`, `crates/agent-core/src/decide/split/approval.rs:126` |
| `[findings] keep_days` | `crates/agent-core/src/config/findings.rs:33` (accessor `:51`) | 30 (0–365; 0 disables selection) | rules file | review: `crates/agent/src/daemon/owner/findings.rs:133,140` |
| `[findings] max_shown` | `crates/agent-core/src/config/findings.rs:35` (accessor `:56`) | 8 (1–20) | rules file | review: `crates/agent/src/daemon/owner/findings.rs:133,141` |
| `[findings] max_chars` | `crates/agent-core/src/config/findings.rs:37` (accessor `:61`) | 3000 (500–10000) | rules file | review: `crates/agent/src/daemon/owner/findings.rs:133,142` |
| `[commit_reminder] lines` | `crates/agent-core/src/config/commit_reminder.rs:26` | 300 (0 = off) | rules file | commit reminder: `crates/agent/src/daemon/owner/commit_reminder.rs:299,331` |
| `[commit_reminder] minutes` | `crates/agent-core/src/config/commit_reminder.rs:29` | 30 (0 = off) | rules file | commit reminder: `crates/agent/src/daemon/owner/commit_reminder.rs:299,331` |
| `[commit_reminder] cut_after` | `crates/agent-core/src/config/commit_reminder.rs:32` | 20 (0 = off) | rules file | commit reminder: `crates/agent/src/daemon/owner/commit_reminder.rs:299,331,418` |
| `[commit_reminder] context_percent` | `crates/agent-core/src/config/commit_reminder.rs:35` | 80 (0–100; 0 = off) | rules file | session: `crates/agent/src/daemon/owner/context_reminder.rs:108` |
| `[serena] remind_after` | `crates/agent-core/src/config.rs:1493` (accessor `:1507`) | 40 (0 = off) | rules file | Serena: `crates/agent-runtime/src/run.rs:777,1266,1720` |
| `[session] max_context` | `crates/agent-core/src/config/session.rs:18` | 150000 (0 = off) | rules file | session: `crates/agent/src/daemon/owner/bound.rs:22,24,25`; other: `crates/agent-runtime/src/debug/collect.rs:857,860,865` |
| `[restart] session` | `crates/agent-core/src/config/restart.rs:21` | `"new"` | rules file | restart: `crates/agent/src/daemon/owner.rs:1496,4214` |
| `[investigations] answer_minutes` | `crates/agent-core/src/config/investigations.rs:9` (accessor `:19`) | 30 (10–1440) | rules file | investigations: `crates/agent/src/daemon/owner/investigations.rs:648` |

`[security] paths` and `[security] document` fit the rules file: they name one repository's own paths and threat
document, and their defaults are this repository's paths and `AGENTS_HOME/security/security-threats.md` only because
the base commit is this repository.

`[security] level` and `[security] reader_programs` stay machine-wide, because they name machine-wide confinement
settings that apply to all agents regardless of repository.

## Keys of project sections that name an agent, an investigator or an account

These keys of the project sections above stay machine-wide, because their value names an agent, an investigator or an
account:

- `[replacement] agents` — a list of agent and investigator names (`crates/agent-core/src/config/replacement.rs:19`).
- `[security] agents` — a list of investigator names (`crates/agent-core/src/config/security.rs:34`).
`[security] level` — confinement level (`crates/agent-core/src/config/security.rs:40`).
`[security] reader_programs` — program names or paths for strict policies (`crates/agent-core/src/config/security.rs:42`).

No other key of `[repo]`, `[limits]`, `[workers]`, `[replacement]`, `[security]`, `[review]`, `[merge]`, `[publish]`,
`[plan]`, `[split]`, `[findings]`, `[commit_reminder]`, `[serena]`, `[session]`, `[restart]` or `[investigations]`
names an agent, an investigator or an account today. `[workers]` has no key naming an agent in this tree.

## Constants of A-01 to A-06, A-08, A-32 and A-33

| Key or constant | Read at | Default | Column | Call sites |
|---|---|---|---|---|
| A-01 `agent/rust-developer.md` | `crates/agent-core/src/prompt.rs:452,477` | fixed prompt for `Role::Solo`/`Coordinator`/`Member`/`Worker` of tier `Normal` | constant | `crates/agent-runtime/src/run/compose/mod.rs:446-458` (`rules_prompt`), rendered at `:257` |
| A-02 `investigator/code-review.md` | `crates/agent-core/src/prompt.rs:458,480` | fixed prompt for `Role::Reviewer` | constant | `crates/agent-runtime/src/run/compose/mod.rs:448`, rendered at `:257` |
| A-03 gate line `fmt, clippy, test, doc` and `cargo test` in the review report | `prompts/investigator/code-review.md:285-304` | fixed prompt text | constant | `crates/agent-runtime/src/run/compose/mod.rs:448,257` (the prompt only) |
| A-04 `investigator/rust-developer.md` and `worker-agent/rust-developer.md` | `crates/agent-core/src/prompt.rs:454,456,478,479` | fixed copies for worker tier, investigator tier and security checker | constant | `crates/agent-runtime/src/run/compose/mod.rs:449-456`, rendered at `:257` |
| A-05 precedence paragraph in the Rust rules; `Context` step of the review procedure | `prompts/agent/rust-developer.md:7`; `prompts/investigator/rust-developer.md:7`; `prompts/worker-agent/rust-developer.md:7` (precedence paragraphs); `prompts/investigator/code-review.md:19` (step 1, `Context`, of the review procedure; the review rules have no precedence paragraph) | fixed prompt text | constant | `crates/agent-runtime/src/run/compose/mod.rs:446-458,257` |
| A-06 fallback Rust gate commands | `prompts/agent/rust-developer.md:44-53`; `prompts/worker-agent/rust-developer.md:44-53`; `prompts/investigator/rust-developer.md:44-53` | fixed prompt text (`cargo fmt`, `cargo clippy`, `cargo test`, `cargo doc`) | constant | `crates/agent-runtime/src/run/compose/mod.rs:446-458,257` |
| A-08 PR size exclusions | `crates/agent-runtime/src/git/size.rs:44-51` (the `:!` pathspecs) | `*Cargo.lock`, `*.snap`, `tests/*`, `tests.rs`, `*/tests/*`, `*/tests.rs`, `benches/*`, `*/benches/*`, plus `[repo.checks] test_paths` | constant | `crates/agent-runtime/src/git/size.rs:21-52` (`pull_request_size_excluding`), called at `crates/agent/src/daemon/owner/rounds/publish.rs:2013,2059` |
| A-32 `[plan] check_refuse` default list | `crates/agent-core/src/config.rs:1152-1154` | `["agent gate","make gate"]` | constant (key `[plan] check_refuse` above) | `crates/agent-runtime/src/plan/check.rs:961,1217`; `crates/agent/src/daemon/owner/plan.rs:1621`; `crates/agent/src/daemon/owner/worker_result.rs:1038,1198`; `crates/agent/src/main.rs:1085` |
| A-33 build directory removed | `crates/agent-runtime/src/disk.rs:271-280,312` (`target/`) | fixed `target/` | constant | `crates/agent/src/daemon/owner/disk.rs:155-161`; other: `crates/agent-runtime/src/verification.rs:636,656,719,741`, `crates/agent/src/daemon/owner.rs:2488`, `crates/agent/src/daemon/owner/rounds/cleanup.rs:89,166` |

## Other sections — machine-wide only

No key of these sections may appear in a rules file. They are listed with their read site, default and primary call
sites so that the table covers every section of the rules-file table's last row.

| Key or constant | Read at | Default | Column | Call sites |
|---|---|---|---|---|
| `language` | `crates/agent-core/src/config.rs:1541` (accessor `:1958`) | `"English"` | machine-wide | other: `crates/agent/src/daemon/mod.rs:357`, `crates/agent/src/commands/guard.rs:726`, `crates/agent/src/daemon/owner/rounds/security/request.rs:25,107` |
| `[agents.NAME] cli` | `crates/agent-core/src/config.rs:324` | required | machine-wide | other: `crates/agent/src/daemon/owner/start.rs:199,206`, `crates/agent/src/daemon/owner/worker_result/again.rs:187` |
| `[agents.NAME] model` | `crates/agent-core/src/config.rs:327` | CLI default | machine-wide | other: `crates/agent/src/daemon/owner/start.rs:200,207` |
| `[agents.NAME] args` | `crates/agent-core/src/config.rs:330` | `[]` | machine-wide | other: `crates/agent/src/daemon/owner/start.rs:201,208` |
| `[agents.NAME] max_context` | `crates/agent-core/src/config.rs:333` | `[session] max_context` | machine-wide | session: `crates/agent/src/daemon/owner/bound.rs:24` |
| `[agents.NAME] context` | `crates/agent-core/src/config.rs:337` | none | machine-wide | other: `crates/agent/src/daemon/owner/start.rs:202,209` |
| `[agents.NAME] output` | `crates/agent-core/src/config.rs:341` | none | machine-wide | other: `crates/agent/src/daemon/owner/start.rs:203,210` |
| `[agents.NAME] capabilities` | `crates/agent-core/src/config.rs:344` | `[]` | machine-wide | workers: `crates/agent/src/daemon/owner/teams.rs:1694,1798`, `crates/agent/src/daemon/owner/worker_result/again.rs:113` |
| `[agents.NAME] account` | `crates/agent-core/src/config.rs:347` | none | machine-wide | other: `crates/agent/src/daemon/owner/accounts.rs:44,85,106,111` |
| `[agents.NAME] sandbox` | `crates/agent-core/src/config.rs:350` | `[sandbox] mode` | machine-wide | other: `crates/agent-runtime/src/run/launch/sandbox.rs:158,559` |
| `[investigators.NAME]` keys | `crates/agent-core/src/config.rs:358-384` | same as `[agents.NAME]` | machine-wide | review: `crates/agent/src/daemon/review.rs:168,262`; investigations: `crates/agent/src/daemon/owner/investigations.rs:40,432` |
| `[accounts.NAME] owner` | `crates/agent-core/src/config/accounts.rs:100` | required | machine-wide | other: `crates/agent-core/src/config/accounts.rs:366` (checked at load), `crates/agent/src/daemon/owner/accounts.rs:106,111` |
| `[accounts.NAME] env` | `crates/agent-core/src/config/accounts.rs:102` | `{}` | machine-wide | other: `crates/agent-runtime/src/run/launch.rs:670` |
| `[accounts.NAME] max_runs` | `crates/agent-core/src/config/accounts.rs:104` (accessor `:161`) | none (no limit) | machine-wide | other: `crates/agent-core/src/decide/account_slot.rs:73` |
| `[accounts.NAME] hold_at` | `crates/agent-core/src/config/accounts.rs:106` (accessor `:168`) | none (off) | machine-wide | other: `crates/agent-core/src/decide/account_hold.rs:64,89` |
| `[tiers] normal` and `[tiers] workers` | `crates/agent-core/src/config.rs:1529,1531` | `[]` | machine-wide | other: `crates/agent-core/src/config.rs:1982`, `crates/agent/src/daemon/owner/takeover.rs:370,373` |
| `[build] incremental` | `crates/agent-core/src/config.rs:98` | false | machine-wide | other: `crates/agent-runtime/src/run/launch.rs:533`, `crates/agent/src/daemon/gate.rs:1592`, `crates/agent/src/daemon/owner/plan.rs:1784` |
| `[binaries] claude`, `codex`, `agy`, `opencode`, `agentbus` | `crates/agent-core/src/config.rs:591-599` | `"claude"`, `"codex"`, `"agy"`, `"opencode"`, `"agentbus"` | machine-wide | other: `crates/agent/src/daemon/bus_host.rs:290`, `crates/agent/src/commands/status.rs:757`, `crates/agent/src/main.rs:1153`, `crates/agent/src/commands/guard.rs:687`, `crates/agent/src/daemon/owner/plan.rs:1775`, `crates/agent-runtime/src/run/launch.rs:473` |
| `[binaries] serena` | `crates/agent-core/src/config.rs:601` | none | machine-wide | other: `crates/agent-runtime/src/run/launch.rs:473` |
| `[binaries] agent_path` | `crates/agent-core/src/config.rs:605` | `["/usr/local/bin","/usr/bin","/bin"]` | machine-wide | other: `crates/agent/src/daemon/mod.rs:511`, `crates/agent/src/daemon/owner/plan.rs:1775`, `crates/agent/src/daemon/owner/worker_result.rs:1212` |
| `[watchdog] hang_minutes` | `crates/agent-core/src/config.rs:643` | 30 | machine-wide | rounds: `crates/agent-runtime/src/run.rs:102`, `crates/agent/src/daemon/owner/start.rs:786`, `crates/agent/src/daemon/owner.rs:4182` |
| `[watchdog] hang_strikes` | `crates/agent-core/src/config.rs:645` | 3 | machine-wide | rounds: `crates/agent-core/src/decide/ladder.rs:100`, `crates/agent-core/src/decide/outcome.rs:882`, `crates/agent/src/daemon/owner.rs:4183` |
| `[watchdog] loop_failures` | `crates/agent-core/src/config.rs:647` | 30 (0 = off) | machine-wide | other: `crates/agent-runtime/src/run.rs:1270,1427` |
| `[watchdog] asleep_minutes` | `crates/agent-core/src/config.rs:649` | 5 | machine-wide | rounds: `crates/agent/src/daemon/owner/rounds/asleep.rs:397`, `crates/agent/src/daemon/owner/rounds/stuck.rs:417` |
| `[watchdog] nothing_wake_minutes` | `crates/agent-core/src/config.rs:651` | 5 | machine-wide | rounds: `crates/agent/src/daemon/owner/rounds/waiting.rs:353` |
| `[disk] low_free_gb` | `crates/agent-core/src/config.rs:795` | 100 | machine-wide | other: `crates/agent/src/daemon/owner/disk.rs:138`, `crates/agent/src/daemon/owner.rs:2482`, `crates/agent/src/commands/status.rs:156` |
| `[disk] min_free_gb` | `crates/agent-core/src/config.rs:797` | 20 | machine-wide | other: `crates/agent/src/daemon/owner/disk.rs:147`, `crates/agent/src/daemon/owner.rs:1891`, `crates/agent/src/daemon/owner/teams.rs:202` |
| `[snapshot] warn_mb` | `crates/agent-core/src/config.rs:820` | 200 | machine-wide | other: `crates/agent/src/daemon/owner/snapshots.rs:47`, `crates/agent/src/daemon/owner/briefing.rs:871` |
| `[snapshot] keep` | `crates/agent-core/src/config.rs:822` (accessor `:835`) | 3 (0 refused) | machine-wide | other: `crates/agent/src/daemon/owner/snapshots.rs:164`, `crates/agent/src/daemon/owner/merged_snapshots.rs:63` |
| `[git] name` | `crates/agent-core/src/config.rs:1172` | `"{agent} (team-agents)"` | machine-wide | other: `crates/agent-runtime/src/git.rs:114` |
| `[git] email` | `crates/agent-core/src/config.rs:1174` | `"{agent}@team-agents.invalid"` | machine-wide | other: `crates/agent-runtime/src/git.rs:115` |
| `[git] signing_key` | `crates/agent-core/src/config.rs:1176` | none | machine-wide | other: `crates/agent-runtime/src/git.rs:116` |
| `[github] agent_access` | `crates/agent-core/src/config.rs:1212` | `"inherit"` | machine-wide | other: `crates/agent/src/daemon/owner/worker_result.rs:1216`, `crates/agent/src/daemon/owner/plan.rs:1779` |
| `[github] trusted_accounts` | `crates/agent-core/src/config.rs:1214` | `[]` | machine-wide | other: `crates/agent/src/daemon/owner/rounds.rs:116`, `crates/agent-web/src/info.rs:520` |
| `[github] api_base` | `crates/agent-core/src/config.rs:1216` | public API | machine-wide | other: `crates/agent/src/daemon/owner/rounds.rs:104`, `crates/agent-web/src/info.rs:497` |
| `[notifications] command` | `crates/agent-core/src/config.rs:1237` | none (files only) | machine-wide | other: `crates/agent-runtime/src/notify.rs:220`, `crates/agent/src/daemon/mod.rs:459` |
| `[notifications] directory` | `crates/agent-core/src/config.rs:1239` | `notifications/` in home | machine-wide | other: `crates/agent-runtime/src/notify.rs:216`, `crates/agent/src/daemon/mod.rs:459` |
| `[questions] open` | `crates/agent-core/src/config.rs:1288` | `"off"` | machine-wide | other: `crates/agent/src/daemon/mod.rs:925` |
| `[questions] vscode_server_dirs` | `crates/agent-core/src/config.rs:1291` | usual dirs in home | machine-wide | other: `crates/agent/src/daemon/mod.rs:943` |
| `[questions] editor` | `crates/agent-core/src/config.rs:1294` | `$VISUAL`, then `$EDITOR` | machine-wide | other: `crates/agent/src/environment.rs:310` |
| `[history] keep_days` | `crates/agent-core/src/config.rs:1302` | 0 (keep all) | machine-wide | other: `crates/agent/src/daemon/history.rs:184` |
| `[history] enabled` | `crates/agent-core/src/config.rs:1304` | true | machine-wide | other: `crates/agent/src/daemon/history.rs:33` |
| `[history] max_text_bytes` | `crates/agent-core/src/config.rs:1306` | 1048576 | machine-wide | other: `crates/agent/src/daemon/history.rs:41`, `crates/agent/src/daemon/owner/briefing.rs:664` |
| `[log] keep_days` | `crates/agent-core/src/config.rs:1324` | 0 | machine-wide | other: `crates/agent/src/daemon/history.rs:185` |
| `[log] level` | `crates/agent-core/src/config.rs:1326` | `"info"` | machine-wide | other: `crates/agent/src/daemon/mod.rs:827,833` |
| `[log] call_output_bytes` | `crates/agent-core/src/config.rs:1329` (accessor `:1338`) | 4096 | machine-wide | other: `crates/agent-runtime/src/history/log.rs:155` |
| `[log] calls_keep_days` | `crates/agent-core/src/config.rs:1332` (accessor `:1343`) | 14 | machine-wide | other: `crates/agent/src/daemon/history.rs:208` |
| `[web] listen` | `crates/agent-core/src/config.rs:1382` | loopback `127.0.0.1:8787` | machine-wide | other: `crates/agent-web/src/server.rs:113,136` |
| `[web] allowed_logins` | `crates/agent-core/src/config.rs:1384` | `[]` | machine-wide | other: `crates/agent-web/src/server.rs:141` |
| `[sandbox] mode` | `crates/agent-core/src/config/sandbox.rs:181` (accessor `:191`) | `"off"` | machine-wide | other: `crates/agent-runtime/src/run/launch/sandbox.rs:158,559`, `crates/agent/src/daemon/owner.rs:2320` |
| `[sandbox] extra_writable` | `crates/agent-core/src/config/sandbox.rs:183` (accessor `:197`) | `[]` | machine-wide | other: `crates/agent-runtime/src/run/launch/sandbox.rs:186`, `crates/agent-runtime/src/settings.rs:180`, `crates/agent/src/daemon/bus_host.rs:273` |
| `[sandbox] extra_readable` | `crates/agent-core/src/config/sandbox.rs:185` (accessor `:203`) | `[]` | machine-wide | other: `crates/agent-runtime/src/run/launch/sandbox.rs:187`, `crates/agent-runtime/src/settings.rs:181` |
| `[verify] sandbox` | `crates/agent-core/src/config/verify.rs:10` (accessor `:89`) | true | machine-wide | other: `crates/agent-runtime/src/verification.rs:188`, `crates/agent-runtime/src/debug.rs:772` |
| `[verify] keep_target` | `crates/agent-core/src/config/verify.rs:12` (accessor `:95`) | false | machine-wide | other: `crates/agent-runtime/src/verification.rs:245`, `crates/agent-runtime/src/debug.rs:773` |
| `[verify] census` | `crates/agent-core/src/config/verify.rs:14` (accessor `:77`) | `"off"` | machine-wide | rounds: `crates/agent/src/daemon/owner/rounds/checks.rs:628`; other: `crates/agent/src/daemon/gate.rs:1154,1307`, `crates/agent-runtime/src/debug.rs:766` |
| `[verify] gates_at_once` | `crates/agent-core/src/config/verify.rs:16` (accessor `:83`) | 1 (1 to 3) | machine-wide | other: `crates/agent/src/daemon/gate.rs:787,1959` |
| `[control] require_token` | `crates/agent-core/src/config/control.rs:10` (accessor `:16`) | false | machine-wide | other: `crates/agent/src/daemon/mod.rs:402` |
| `secrets.toml`: `github_token`, `github_read_token`, `agent_env`, `account_env`, `notification_env` | `crates/agent-core/src/config/secrets.rs:242-271` | none | machine-wide | other: `crates/agent/src/daemon/owner/rounds.rs:100`, `crates/agent-runtime/src/run/launch.rs:671,729`, `crates/agent-runtime/src/notify.rs:221`, `crates/agent-runtime/src/git/task.rs:137` |
