# Changelog

All notable changes to this project are documented here. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project uses [Semantic Versioning](https://semver.org/).

## [Unreleased]

## [0.3.0] - 2026-12-10

### Added

- Independent read-only reviewer workers: `request_review` snapshots a done implementation into a different worker's detached worktree; `report_review` stores structured findings, marks the review `reviewed`, logs verdict/counts and notifies the lead. Reviewer kind selection is `agent` > named worker's kind > `roles.reviewer` > opposite implementer kind. Edits are refused/discarded at reporting; report/cancel/stop restore the reviewer worktree, and detached or wrong-branch workers cannot be reused. `get_task_diff` shows latest open/completed reviews and stale-snapshot notes, ignoring cancellations; the lead still decides on the implementation task.
- Lead prompt and bundled `worker-codex` skill prefer `request_review` when a worker slot is free, or a fresh subagent, for non-trivial diffs; findings must be verified before acting on them.
- Claude Code workers via `delegate_task`'s `agent: "claude"` (default kind comes from `roles.implementer`, or `"codex"` when unset), with `claude-N` naming and the shared worker limit. `restart_worker` preserves the kind. Launches use `claude_bin` (saved from `AGENT_BUS_CLAUDE_BIN`) and optional `claude_worker_args`, defaulting to `--dangerously-skip-permissions` or `--permission-mode acceptEdits` in safe mode. Busy Claude workers are never steered; their Stop hook delivers queued notices at turn end.
- `delegate_task` acceptance criteria can mix strings and `{text, cmd}` objects. Commands run in the worker's worktree at `report_done` and `approve_task`, sharing a total acceptance timeout of min(check timeout, 270 s). Failure refuses the operation; timeout allows reporting but refuses approval. `skip_check` at approval skips both project and acceptance checks; successful command runs report counts such as `Acceptance commands: 1/1 passed.`
- `up` and `run` read repository-root `agent-bus.toml` with CLI > environment > file > default precedence for session settings, agent binaries and worker arguments. `AGENT_BUS_MAX_WORKERS` / `AGENT_BUS_MAX_ROUNDS` override file limits. Every new session writes role and Claude-argument defaults when file entries are removed; resumed runs retain the existing CLI restoration of limits, session, check, layout, task budget and permission mode plus their original budget/start time, while binaries, worker arguments and roles resolve afresh from environment > file > default. `roles.implementer` sets `delegate_task`'s default worker kind; `roles.reviewer` sets `request_review`'s default worker kind when `agent` and `worker` are omitted. Existing-session attachment skips file/settings validation. Example argument overrides are commented out, and safe mode warns when explicit worker arguments contain bypass flags. Includes file/key validation, an example file, and `agent-bus config check` to validate and print explicit settings without starting agents or modifying the bus database.
- `agent-bus run "<goal>"` / `agent-bus run --spec FILE` starts an unattended run; `agent-bus run --resume` restarts its lead with the saved goal and progress, keeping the original start time and budget.
- `--pr` run mode requires a clean working tree, merges approved tasks into a new `agent-bus/run-<UTC timestamp>` branch, and pushes it and opens one pull request on success (requires a git remote and `gh`).
- `--run-budget-min N` / `AGENT_BUS_RUN_BUDGET_MIN` (default 240, `0` disables): `wait_for_tasks` tells the lead once to wrap up with `needs_human` when the run exceeds its budget.
- `finish_run` lead tool records `succeeded`, `failed` or `needs_human` with a summary and writes `.agent-bus/run/report.md`; success is refused while tasks are open.
- `.agent-bus/run/goal.md` saves the goal; `.agent-bus/run/progress.md` is regenerated after every lead turn and printed by `agent-bus status --progress`.
- `wait_for_tasks` reports a busy worker whose pane has not changed for `AGENT_BUS_WORKER_SILENT_SEC` (default 600, `0` disables) with one `worker_silent` message and the pane tail, marks the worker idle and types the notices that were held for the end of its turn. Busy used to last until a turn-end hook fired, which never happens after an interrupted turn, an API error or a usage limit.
- Generic worker adapter: `[agents.<name>]` with `adapter = "generic"` in `agent-bus.toml` adds an MCP-capable interactive CLI as a worker without Rust code. `command` is the argv (`{prompt}` exactly once), with optional `env` and an optional `mcp_config` table written as JSON to `run/<worker>-mcp.json`. Placeholders are `{cli}`, `{agent}`, `{bus_dir}`, `{worktree}`, `{mcp_config}`, `{prompt}`, `{rules}`, `{hook_stop}` and `{hook_busy}`. Definitions are validated at load and stored as raw templates in `meta.generic_agents`, written by every session (`{}` when none). Generic workers are named `<name>-N`, accepted by `delegate_task.agent`, `request_review.agent` and `roles.*`, share the worker limit, and are never steered. Turn end comes from a CLI hook or, by default, from a pane unchanged for `idle_after_sec` (30), which runs the shared reminder/stall logic.
- `agent-bus hook worker-stop [--agent NAME] [--output-field FIELD]` and `hook worker-busy [--agent NAME]`: agent-agnostic turn hooks for generic workers. `--agent` defaults to `AGENT_NAME`; stdin is read only with `--output-field`; they print nothing.
- Lead selection: `up --lead claude|codex|gemini` / `run --lead`, `AGENT_BUS_LEAD` or `[session] lead` in `agent-bus.toml` (CLI > environment > file > `claude`) launches Codex CLI or Gemini CLI as the lead instead of Claude Code. Every new session writes `meta.lead_kind`; `run --resume` restores it unless `--lead` or `AGENT_BUS_LEAD` is given (a database from before this change restores nothing, so `AGENT_BUS_LEAD` > `[session] lead` > `claude` applies). A Codex lead gets the lead prompt as `-c developer_instructions=...` (verified with codex-cli 0.166), bus MCP with a 1800 s tool timeout, and `notify` with `--agent lead`; it has no turn-start hook, so each lead tool call marks it busy. A Gemini lead gets `run/lead-settings.json` via `GEMINI_CLI_SYSTEM_SETTINGS_PATH` (trusted bus MCP, 1800000 ms timeout) and its rules at the start of its first `-i` prompt; new `hook gemini-lead-busy` / `gemini-lead-stop` handle BeforeAgent/AfterAgent. Both leads share one turn end: regenerate run progress, mark the lead idle, type queued notices. Permission defaults: Codex `--dangerously-bypass-approvals-and-sandbox` (safe: `-s workspace-write -a on-request`), Gemini `--yolo` (safe: none). `AGENT_BUS_LEAD_ARGS` adds flags for any lead kind; `AGENT_BUS_CLAUDE_ARGS` still applies to a Claude lead only; worker arguments never apply to the lead. The Claude lead launch is unchanged. With a Gemini lead, typed messages wait until its turn ends: press Esc to cancel the running `wait_for_tasks`, then type.

### Changed

- Merged approvals, accepted plans and `down` now remove worker worktrees and merged branches when clean and free of open tasks; approval also cleans up idle reviewers. Freed worker names are reused. Set `[session] keep_worktrees = true`, `AGENT_BUS_KEEP_WORKTREES=1` or `down --keep-worktrees` to keep build caches; `down --remove-worktrees` still forces removal.
- `request_changes` with `update_base: true` no longer uses a review round and is allowed after the `max_rounds` limit: moving the work onto a main branch that moved is not review feedback. `get_task` shows such feedback as "Feedback from the lead" when the task has no review round yet.
- `approve_task` moves the worker's changes onto the main branch first when it moved and the change merges cleanly (git ≥ 2.38), so the project check and acceptance commands run on the tree that is merged. Two tasks that pass alone but break together are no longer merged. A failed check then leaves the worktree on the new base; if the main branch moves again while the checks run, nothing is committed.

### Fixed

- A lead `send_message` or `amend_task` restarts a working task's reminders. After the first `worker_stalled`, later turns that ended without a report were silent.
- A notice that could not be typed into a pane is no longer marked delivered.
- The project check and acceptance commands end when their shell exits. A background job that kept the output pipes open made a passing check wait for it, or count as timed out; one that had left the process group could hang the call.
- `request_changes` with `update_base` no longer fails on a conflict in a file that is not UTF-8 (Latin-1 text, binaries). It failed after the worktree had been reset, leaving the task on its old base.
- `wait_for_tasks` names tasks whose worker has stopped and points to `restart_worker` / `cancel_task`. It used to return at once with "Ns passed with no new event. Call wait_for_tasks again".
- `report_blocked` is refused on a task that is no longer in progress or blocked, so a worker that has not seen a cancellation yet cannot reopen a cancelled, done, approved or merged task. `cancel_task` discards a worktree only while its worker still holds that task.
- `approve_task` merges the worker branch when the worker committed its own work: such a task was recorded as `merged` with "Nothing to commit" while the commit stayed on `agent/<worker>`.
- The lead's Stop hook reads waiting notices and marks the lead idle in one `IMMEDIATE` transaction. A message posted between the two steps could be left undelivered with the lead idle.

## [0.2.0] - 2026-12-10

### Added

- `report_done` requires `verification` (commands run and last output lines) and runs the configured `--check` in the worker's worktree first. Failures refuse reporting; timeouts (min(check timeout, 270 s)) allow it, and `approve_task` runs the check again. Workers run tests once on the clean worktree before edits.
- Optional `acceptance` criteria on `delegate_task`, numbered after the brief and repeated by `get_task_diff`, which also warns when two open tasks change the same file. Criteria include at least one thing that must NOT happen.
- Optional `rationale` on `approve_task`; every approve / `request_changes` decision is appended to `.agent-bus/logs/reviews.jsonl` and shown by `agent-bus status --reviews [N]`. From round 2, review feedback reminds the lead to add a one-line rule to AGENTS.md / CLAUDE.md for recurring problems.
- `agent-bus up --task-budget-min N` / `AGENT_BUS_TASK_BUDGET_MIN` (default 60, `0` disables): `wait_for_tasks` warns the lead once when a task has been open longer than its budget.
- Lead prompt and bundled `worker-codex` skill require stated acceptance criteria, verification output, independent read-only review of non-trivial diffs, approval rationale and lessons from repeated feedback.

### Changed

- The npm package is `harness-agent-bus` (npm rejected `agent-bus` as too similar to an existing package). The command is still `agent-bus`.

## [0.1.0] - 2026-12-09

First release.

### Added

- Claude Code lead, Codex CLI workers in tmux panes and git worktrees, SQLite-backed MCP bus, review rounds, merge on approval.
- `agent-bus install-skill` installs the bundled `/worker-codex` skill; `--force` updates it or replaces an old symlink install.
- Prebuilt binaries via the shell installer, Homebrew and npm, built by dist on tagged releases.
- `worker-codex` Claude Code skill (`skills/worker-codex`): the full delegate-review-merge workflow, so the lead hands code changes to Codex instead of writing them. The lead prompt now says code changes go to workers and asks the lead to say why when it does a request itself.
- `bash scripts/demo.sh`: builds agent-bus, creates a sample repo and opens a session on it, to try the tool with real agents.
- **Workers get task updates mid-turn.** `amend_task`, `cancel_task` and lead messages are typed into a busy worker's pane at once; Codex injects them into the turn it is running instead of the worker finishing the old version first. `AGENT_BUS_CODEX_STEER=0` restores the old behaviour.
- **Conflicts are found before approval.** `get_task_diff` reports whether the task still merges cleanly into the main branch (`git merge-tree`, git ≥ 2.38). `request_changes` with `update_base: true` moves the worker's changes onto the latest main branch and leaves conflict markers for the worker to resolve. `approve_task` refuses, without committing, when the merge would conflict.
- **Project check before merging.** `agent-bus up --check "<cmd>"` (or `AGENT_BUS_CHECK_CMD`) runs the command in the worker's worktree on `approve_task`; a failure refuses the approval and returns the end of the output. `skip_check` overrides it. Timeout: `AGENT_BUS_CHECK_TIMEOUT_SEC` (600 s).
- `amend_task` lead tool: adds requirements to a running task. `get_task` shows the updates after the brief, and `report_done` is refused until the worker has read them. The lead prompt says when to amend, fold into review feedback, or cancel and re-delegate.
- `cancel_task` lead tool: frees the worker, discards its uncommitted changes and tells it to stop.
- The lead is told (once) when a worker exits or its pane disappears mid-task.
- Rust unit and integration tests (`cargo test`).
- Lightweight schema migration: columns added in later versions are created in an existing `bus.db`.
- `agent-bus --version`.
- `--max-workers` and `--max-rounds` reject values that are not positive integers.

### Changed

- End-to-end test ported to Rust (`tests/e2e.rs`); Node.js is no longer needed for development, and the demo sample is a Rust crate.
- Rewritten in Rust as a single binary; install with `cargo install --git https://github.com/dangtienhung/agent-bus`.
- `wait_for_tasks` defaults to a 110 s timeout (was 600 s), so what the user types while the lead waits reaches it within about two minutes.
- **`get_task_diff` uses far fewer tokens on large changes.** It lists changed files with line counts and only includes the patch when it is small (≤ 12,000 characters); otherwise the lead asks for specific `files`. After `request_changes`, it shows only what changed since the lead's last review (`scope: "full"` for everything).
- `get_task_diff` no longer modifies the worker's git index (it used `git add --intent-to-add`); it diffs snapshots built in a temporary index.
- **Agents run without permission prompts by default:** Claude with `--dangerously-skip-permissions`, Codex with `--dangerously-bypass-approvals-and-sandbox`. Use `agent-bus up --safe` (or `AGENT_BUS_SAFE_MODE=1`) for the previous behaviour.
- `wait_for_tasks` only returns on new events. Previously a task waiting for review made every later call return at once, so the lead could not wait for its other tasks.
- `stop_worker` cancels the worker's open task, so `wait_for_tasks` no longer keeps reporting it.
- All user-facing text, comments and docs are now in English.
- Source split into `commands/`, `core/`, `mcp/`, `hooks/`, `prompts/` and `infra/`.

### Fixed

- Cancelling a `wait_for_tasks` call (e.g. Esc) could make the server consume events later, so the lead never saw a finished task or a worker's question.
- `approve_task` refuses to merge when the main repo is no longer on the branch `agent-bus up` started on.
- `delegate_task` cleans up the new worktree, branch and task when the worker's pane cannot be opened.

[Unreleased]: https://github.com/dangtienhung/agent-bus/compare/v0.3.0...HEAD
[0.3.0]: https://github.com/dangtienhung/agent-bus/compare/v0.2.0...v0.3.0
[0.2.0]: https://github.com/dangtienhung/agent-bus/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/dangtienhung/agent-bus/releases/tag/v0.1.0
