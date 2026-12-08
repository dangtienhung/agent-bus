# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## What this is

`agent-bus` is an open-source Node/TypeScript CLI. Claude Code acts as the **lead**: it spawns **Codex CLI** workers (each in its own tmux pane and git worktree on branch `agent/codex-N`), delegates tasks, reviews diffs and merges. The lead and all workers talk through one MCP server (`agent-bus mcp`) backed by SQLite at `<repo>/.agent-bus/bus.db`. User docs: README.md. Design: docs/architecture.md.

The project is in English: code, comments, CLI output, tool results, prompts and docs.

## Commands

```bash
npm install
npm run build        # clean dist/, tsc, chmod +x dist/cli.js
npm run typecheck    # tsc --noEmit
npm test             # build, then unit tests, then e2e
npm run test:unit    # node --test test/unit.test.mjs (needs a build: it imports dist/)
npm run test:e2e     # node test/e2e.mjs (needs a build)
node --test --test-name-pattern="summarize" test/unit.test.mjs   # one unit test
REAL_CODEX=$(command -v codex) npm test   # also checks a real Codex accepts the generated -c overrides
```

- No linter. Unit tests cover pure helpers only. `test/e2e.mjs` is **one sequential scenario** (individual steps cannot be run alone). It needs `tmux` and `git`, uses a private tmux server (`TMUX_TMPDIR`), real git and real MCP; Claude and Codex are fake scripts that echo what is typed into their pane, and the test plays both agents through MCP clients.
- The test asserts on **exact strings**: tool results (`is done`, `Task #2 assigned to codex-1`, `merged`) and pane notices (`[agent-bus] codex-1 finished task #1`, `review feedback for task #1. Call get_task now.`). Changing wording in `src/mcp/` or `src/core/delivery.ts` means updating the test.
- Node ≥ 22 (`better-sqlite3` 13). ESM with `NodeNext`: relative imports end in `.js`.

## Layout

`src/cli.ts` is the bin entry (dispatch only). `commands/` (up, status, down, internal hook/register-lead/mark-stopped), `mcp/` (server + lead/worker/shared tools), `hooks/` (Codex notify, Claude Stop/UserPromptSubmit) depend on `core/` (db, context, delivery, workers, tasks), which depends on `infra/` (git, tmux, shell). `prompts/` is text only. Keep dependencies pointing that way.

## Architecture: things that span several files

**One MCP process per agent, no daemon.** Claude and each Codex spawn their own `node dist/cli.js mcp`. `AGENT_NAME` selects the tool set (`mcp/server.ts`); `AGENT_BUS_DIR` points at `.agent-bus/`. Shared state goes **only** through SQLite (WAL + `busy_timeout`). The caches in `core/context.ts` and `core/db.ts` are per process: never keep state in memory that another agent needs.

**The `meta` table is the session config**, written once by `commands/up.ts`: `root`, `main_branch`, absolute `node` and `cli` paths, `codex_args`, `path_env`, `tmux_socket`, `lead_pane`, etc. Code running under Codex (MCP server, `notify` hook) has a filtered env and no `$TMUX`, so it reads `meta`, and `infra/tmux.ts` always talks to the saved socket (`-S`).

**`meta.cli` must be `dist/cli.js`.** It is baked into `run/lead.sh`, `run/codex-N.sh`, `claude-mcp.json` and the hook commands. `up.ts` computes it as `new URL("../cli.js", import.meta.url)`; moving `up.ts` or `cli.ts` breaks that (the e2e test checks it). After any code change, rebuild: running agents keep the old build until they restart.

**User config is never modified.** The lead gets `--mcp-config`, `--settings` (Stop/UserPromptSubmit hooks, `mcp__agent-bus` permission) and `--append-system-prompt`; workers get `-c` overrides built in `core/workers.ts` (`codexOverrides`, quoted with `tomlStr`/`shq` from `infra/shell.ts`).

**Waking agents (`core/delivery.ts`, `hooks/`).** Agents have status `idle|busy|stopped`. `deliver()` claims undelivered messages in an `IMMEDIATE` transaction and, if the agent is idle, types one `[agent-bus] ...` line into its pane (`AGENT_BUS_ENTER_DELAY_MS` before Enter). A busy *worker* also gets `STEER_KINDS` at once (Codex's Enter injects text into the running turn); the lead pane is never typed into while busy. Codex `notify` → idle + deliver, plus reminders (`MAX_REMINDERS = 2`) then `worker_stalled` to the lead when a worker ends a turn without reporting. Claude `Stop` → `{"decision":"block","reason":...}` if messages wait, else idle; `UserPromptSubmit` → busy. Hooks must never fail the agent: errors go to `.agent-bus/logs/hooks.log`, exit 0 (bottom of `cli.ts`).

**Task lifecycle** (`tasks.status`): `assigned` → `in_progress` (worker `get_task`) → `done` | `blocked` → `changes_requested` (lead, capped by `max_rounds`) → … → `approved` | `merged`; any open status → `cancelled` (`cancel_task`, `stop_worker`). Status groups live in `core/db.ts` (`OPEN_TASK_STATUSES`, `WORKING_TASK_STATUSES`). `send_message` from the lead with `task_id` unblocks a `blocked` task.

**`amend_task`** stores notes as `task_amended` messages; `get_task` shows them after the brief, and `report_done` refuses while any is unread for that task. Kinds that `get_task` consumes are `TASK_NOTICE_KINDS` in `core/db.ts` (also drives the worker's "call get_task" notice).

**`wait_for_tasks` is edge-triggered**: it returns on an unread lead message, when no task of a live worker is in flight, or on timeout (default `WAIT_TIMEOUT_SEC` = 110 s, kept short because Claude Code only hands the lead the user's typed messages after the tool call returns). It honours the request's abort signal (`safe()` passes the SDK's `extra` as `call`) and must check it before `readInbox`. "New" = unread, so readInbox inside it is what makes an event fire once. Dead workers become a one-time `worker_stopped` message (`reportWorkerStopped`, guarded by `hasMessage`). Do not reintroduce level-triggered checks (e.g. "any task is done"), which made the lead busy-loop.

**Permissions:** by default the lead gets `--dangerously-skip-permissions` and workers `--dangerously-bypass-approvals-and-sandbox` (constants in `commands/up.ts`); `up --safe` / `AGENT_BUS_SAFE_MODE=1` switches to `-s workspace-write -a never`. Codex exits if the bypass flag is combined with `-a`.

**Git (`infra/git.ts`, `core/workers.ts`).** Workers never commit. Reviews diff *snapshots*: `snapshotTree` runs `git add -A` + `write-tree` on a temporary copy of the index (`GIT_INDEX_FILE`), so the worker's index is never modified — keep it that way. `get_task_diff` returns the file list and inlines the patch only up to `INLINE_DIFF_CHARS`; `request_changes` stores `tasks.review_tree` so later rounds diff from the last review (token saving is the point of this design). `get_task_diff` and `approve_task` run a merge check (`mergePreview`: snapshot wrapped by `commit-tree`, then `merge-tree --write-tree`, object store only); `request_changes` with `update_base` uses `moveChangesOnto` and updates `tasks.base_commit`. `approve_task` = merge check, project check (`meta.check_cmd`, async `runShell` in `infra/shell.ts`, never `spawnSync`: a long check must not block the server), `commitAll` on the worker branch + `merge --no-ff` into the checked-out branch, `merge --abort` on conflict. A worker is reused only if `reusable()` (pane alive, no task, clean worktree, branch merged into HEAD); `refreshWorktree` then hard-resets it to the main repo's HEAD.

**Schema changes:** add a new column to `SCHEMA` *and* append it to `COLUMNS_ADDED` in `core/db.ts`; `migrate()` adds missing columns to an existing `bus.db` (tolerating another process adding it first). Anything beyond adding columns needs real migration code.
