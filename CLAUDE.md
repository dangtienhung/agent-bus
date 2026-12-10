# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## What this is

`agent-bus` is an open-source Rust CLI. Claude Code acts as the **lead**: it spawns **Codex CLI or Claude Code** workers (each in its own tmux pane and git worktree on branch `agent/codex-N` or `agent/claude-N`), delegates tasks, reviews diffs and merges. The lead and all workers talk through one MCP server (`agent-bus mcp`) backed by SQLite at `<repo>/.agent-bus/bus.db`. User docs: README.md. Design: docs/architecture.md.

The project is in English: code, comments, CLI output, tool results, prompts and docs.

## Commands

```bash
cargo build
cargo test
cargo clippy --all-targets -- -D warnings
cargo test --test e2e -- --nocapture  # show the end-to-end scenario steps
cargo test notices # filter Rust unit tests by name
REAL_CODEX=$(command -v codex) cargo test --test e2e  # also validate generated -c overrides with Codex
```

- `cargo test` runs unit tests beside the implementation in `#[cfg(test)]` modules, including MCP cancellation and schema checks, and the end-to-end test in `tests/e2e.rs`. That test is **one sequential scenario** (individual steps cannot be run alone). It uses a private tmux server (`TMUX_TMPDIR`), real git and real MCP; Claude and Codex are fake scripts that echo what is typed into their pane, and the test plays both agents through MCP clients. The scenario is skipped with a message when `tmux` is not installed. Set `AGENT_BUS_BIN=/path/to/agent-bus` to test another binary.
- The test asserts on **exact strings**: tool results (`is done`, `Task #2 assigned to codex-1`, `merged`) and pane notices (`[agent-bus] codex-1 finished task #1`, `review feedback for task #1. Call get_task now.`). Changing wording in `src/mcp/` or `src/core/delivery.rs` means updating `tests/e2e.rs`.

## Layout

`src/main.rs` is the binary entry (dispatch, help and error handling); `Cargo.toml` supplies its version. `commands/` (up, run, config check, status, down, install-skill, internal hook/register-lead/mark-stopped; install-skill embeds `skills/worker-codex/SKILL.md` with `include_str!`), `mcp/` (server + lead/worker/shared tools), `hooks/` (Codex notify, Claude Stop/UserPromptSubmit) depend on `core/` (db, context, delivery, workers, adapters, acceptance, config, tasks), which depends on `infra/` (git, tmux, shell). `prompts/` is text only. Keep dependencies pointing that way.

## Architecture: things that span several files

**One MCP process per agent, no daemon.** The lead and each worker spawn their own `agent-bus mcp`. `AGENT_NAME` selects the tool set (`mcp/server.rs`); `AGENT_BUS_DIR` points at `.agent-bus/`. Shared state goes **only** through SQLite (WAL + `busy_timeout`). The context is cached per process with `OnceLock`; its database connection is behind a `Mutex`. Never keep state in memory that another agent needs, and never hold `Ctx::db()`'s guard across `.await`.

**The `meta` table is the session config**, written once by `commands/up.rs`: `root`, `main_branch`, the absolute `cli` path, `codex_args`, `path_env`, `tmux_socket`, `lead_pane`, `layout`, etc. Code running under Codex (MCP server, `notify` hook) has a filtered env and no `$TMUX`, so it reads `meta`, and `infra/tmux.rs` always talks to the saved socket (`-S`).

**Layouts:** `up --layout background|split` / `AGENT_BUS_LAYOUT` defaults to background: a full-width `lead` window and detached, tiled worker panes in `workers`; missing `meta.layout` means legacy split. F2 / `agent-bus view` selects windows; the status bar polls `status --line`.

**`meta.cli` is the absolute path of the running binary (`context::self_exe()`).** It is baked into `run/lead.sh`, `run/codex-N.sh`, `claude-mcp.json` and hook commands. Generated commands invoke the binary directly. After a code change, rebuild and restart running agents so they use the new build.

**User config is never modified.** The lead gets `--mcp-config`, `--settings` (Stop/UserPromptSubmit hooks, `mcp__agent-bus` permission) and `--append-system-prompt`; Codex workers get `-c` overrides built in `core/adapters.rs` (`codex_overrides`, quoted with `toml_str`/`shq` from `infra/shell.rs`). Claude workers get separate `run/<name>-mcp.json` and `run/<name>-settings.json` files from the same adapter, using `claude_bin` (saved by `up` from `AGENT_BUS_CLAUDE_BIN`, default `claude`) and optional `claude_worker_args`.

**Project config is validation only.** `agent-bus config check` loads repository-root `agent-bus.toml` through `core/config.rs`, validates it and prints explicit metadata contributions without touching the bus database. Neither `up` nor `run` reads it yet; wiring is planned.

**Waking agents (`core/delivery.rs`, `hooks/`).** Startup stalls produce one `worker_not_started` lead message per task per launch, with a pane tail; `AGENT_BUS_STARTUP_STALL_SEC` (90, 0 disables) is validated by `up` and saved as `meta.startup_stall_sec` (old databases default to 90). Agents have status `idle|busy|stopped`. `deliver()` claims undelivered messages in an `IMMEDIATE` transaction and, if the agent is idle, types one `[agent-bus] ...` line into its pane (`AGENT_BUS_ENTER_DELAY_MS` before Enter). A busy *Codex worker* also gets `STEER_KINDS` at once (Codex's Enter injects text into the running turn); the lead and busy Claude workers are never steered. Codex `notify` → idle + deliver, plus reminders (`MAX_REMINDERS = 2`) then `worker_stalled` to the lead when a worker ends a turn without reporting. Claude worker Stop hooks use that shared turn-end logic in `hooks/worker.rs` and deliver queued notices in the blocking hook response. Claude `Stop` → `{"decision":"block","reason":...}` if messages wait, else idle; `UserPromptSubmit` → busy. Hooks must never fail the agent: errors go to `.agent-bus/logs/hooks.log`, exit 0 (error and panic handlers in `main.rs`).

**Task lifecycle**: `delegate_task` selects `agent: "codex"` (default) or `agent: "claude"`, with `codex-N` / `claude-N` naming and a shared worker limit. A supplied `worker` without `agent` keeps its kind; both parameters must agree when provided. `restart_worker` regenerates the script from current meta and relaunches in the same pane (or replaces a missing pane), preserving kind, worktree, index, branch and open task, resetting `stall_nudges`. Optional `codex_args` updates meta for later Codex launches.

**Acceptance commands (`core/acceptance.rs`).** `delegate_task.acceptance` mixes strings and `{text, cmd}` objects (`cmd` optional). Commands run in the worker's worktree at `report_done` and `approve_task`, with a total acceptance timeout of min(check timeout, 270 s), separate from the project check. Failure refuses either operation; timeout allows reporting but refuses approval. Approval's `skip_check` skips both check types. Text-only criteria still require review.

Task statuses (`tasks.status`): `assigned` → `in_progress` (worker `get_task`) → `done` | `blocked` → `changes_requested` (lead, capped by `max_rounds`) → … → `approved` | `merged`; any open status → `cancelled` (`cancel_task`, `stop_worker`). Status groups live in `core/db.rs` (`OPEN_TASK_STATUSES`, `WORKING_TASK_STATUSES`). `send_message` from the lead with `task_id` unblocks a `blocked` task.

**`amend_task`** stores notes as `task_amended` messages; `get_task` shows them after the brief, and `report_done` refuses while any is unread for that task. Kinds that `get_task` consumes are `TASK_NOTICE_KINDS` in `core/db.rs` (also drives the worker's "call get_task" notice).

**`wait_for_tasks` is edge-triggered**: it returns on an unread lead message, when no task of a live worker is in flight, or on timeout (default `WAIT_TIMEOUT_SEC` = 110 s, kept short because Claude Code only hands the lead the user's typed messages after the tool call returns). It honours rmcp's per-request cancellation token (`RequestContext.ct`) and must check it before `read_inbox`; `safe()` converts handler errors to tool results. "New" = unread, so read_inbox inside it is what makes an event fire once. Dead workers become a one-time `worker_stopped` message (`report_worker_stopped`, guarded by `has_message_since` and `agents.launched_at`, so a restarted worker can report another exit on the same task). Do not reintroduce level-triggered checks (e.g. "any task is done"), which made the lead busy-loop.

**Permissions:** by default the Claude lead and workers get `--dangerously-skip-permissions`, Codex workers `--dangerously-bypass-approvals-and-sandbox` (constants in `commands/up.rs`); `up --safe` / `AGENT_BUS_SAFE_MODE=1` switches Codex to `-s workspace-write -a never` and Claude workers to `--permission-mode acceptEdits`. Codex exits if the bypass flag is combined with `-a`.

**Git (`infra/git.rs`, `core/workers.rs`).** Workers never commit. Reviews diff *snapshots*: `snapshot_tree` runs `git add -A` + `write-tree` on a temporary copy of the index (`GIT_INDEX_FILE`), so the worker's index is never modified — keep it that way. `get_task_diff` returns the file list and inlines the patch only up to `INLINE_DIFF_CHARS`; `request_changes` stores `tasks.review_tree` so later rounds diff from the last review (token saving is the point of this design). `get_task_diff` and `approve_task` run a merge check (`merge_preview`: snapshot wrapped by `commit-tree`, then `merge-tree --write-tree`, object store only); `request_changes` with `update_base` uses `move_changes_onto` and updates `tasks.base_commit`. `approve_task` = merge check, project check (`meta.check_cmd`, async `run_shell` in `infra/shell.rs`: a long check must not block the server), `commit_all` on the worker branch + `merge --no-ff` into the checked-out branch, `merge --abort` on conflict. Delegation can also revive the lowest-numbered stopped worker with no open task, an existing clean worktree and a merged branch, under the new-worker limit. A running worker is reused only if `reusable()` (pane alive, no task, clean worktree, branch merged into HEAD); `refresh_worktree` then hard-resets it to the main repo's HEAD.

**Schema changes:** `agents.kind TEXT` selects `codex` / `claude` (`NULL` means legacy Codex). `agents.launched_at TEXT` records each launch; launch and message times use fractional UTC timestamps to distinguish quick restarts. For any new column, add it to `SCHEMA` *and* append it to `COLUMNS_ADDED` in `core/db.rs`; `open_db()` adds missing columns to an existing `bus.db` (tolerating another process adding it first). Anything beyond adding columns needs real migration code.
