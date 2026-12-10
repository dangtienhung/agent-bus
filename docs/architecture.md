# Architecture

agent-bus has no daemon. Each agent (the Claude lead and every Codex, Claude, Gemini or generic worker) spawns its own `agent-bus mcp` process over stdio. Those processes share one SQLite database, `<repo>/.agent-bus/bus.db`, and wake each other up through tmux notices or turn-end hooks.

## Source layout

```text
Cargo.toml          crate metadata and version
src/
  main.rs           binary entry: argv dispatch, help, error and hook-panic handling
  commands/         user commands (up, run, config check, status, view, down) and internal ones (hook, register-lead, mark-stopped)
  core/             session state and domain logic
    db.rs             SQLite schema, types and queries (rusqlite)
    context.rs        per-process session context and state-directory paths
    delivery.rs       waking agents up: one-line notices typed into idle panes
    workers.rs        worker lifecycle: worktree, pane, reuse, restart, stop
    adapters.rs       Codex/Claude/Gemini/generic launch scripts and per-worker CLI configuration
    turns.rs          shared turn-end logic: idle, reminders, worker_stalled
    acceptance.rs     string/object criteria and sequential acceptance command runner
    config.rs         agent-bus.toml loader, validation and metadata mapping
    tasks.rs          task operations shared by tools (cancel)
    reviews.rs        structured independent findings and review decision log
  mcp/              rmcp server and tools
    server.rs         picks the tool set from AGENT_NAME
    lead_tools.rs     delegate_task, wait_for_tasks, get_task_diff, request_review, request_changes, approve_task, cancel_task, restart_worker, ...
    worker_tools.rs   get_task, report_done, report_review, report_blocked
    shared_tools.rs   send_message, read_inbox, list_status
    params.rs         tool input types and descriptions
    result.rs         result helpers and formatting
    tools_reference.json  normalized tool schema fixture
  hooks/            Codex notify, Claude Stop/UserPromptSubmit, Gemini BeforeAgent/AfterAgent and generic worker-stop/worker-busy hooks
  prompts/          lead system prompt, worker start prompt and rules
  infra/            thin wrappers around external tools: git, tmux, child processes
tests/
  e2e.rs            end-to-end scenario with real tmux, git and MCP and fake agents
```

Rust unit tests live in `#[cfg(test)]` modules beside the implementation.

Dependencies point one way: `commands`, `mcp`, `hooks` → `core` → `infra`; `prompts` has no dependencies.

## State directory

`agent-bus up` creates `.agent-bus/` at the repo root and adds it to `.git/info/exclude`:

| Path | Content |
|---|---|
| `bus.db` | SQLite: `meta`, `agents`, `tasks`, `messages` |
| `worktrees/<name>/` | one git worktree per worker (`codex-N`, `claude-N`, `gemini-N` or `<generic name>-N`), on branch `agent/<name>`; detached during review and planner tasks |
| `run/lead.sh`, `run/<name>.sh` | generated launch scripts |
| `run/<name>-mcp.json`, `run/<name>-settings.json` | per-worker MCP configuration and hooks for Claude/Gemini workers; generic workers get `-mcp.json` from their `mcp_config` table |
| `lead-prompt.md`, `claude-mcp.json`, `claude-settings.json` | generated Claude flags |
| `logs/hooks.log` | errors raised inside hooks |
| `logs/reviews.jsonl` | append-only approve / request_changes decisions and independent review verdicts/counts |

The `meta` table holds the session configuration written once by `up`: repo root, main branch, worker and review limits, the absolute path of the running binary (`context::self_exe()`, stored as `meta.cli`), Codex arguments, `PATH`, the project check command, and the tmux socket. Processes started by Codex run with a filtered environment and without `$TMUX`, so they read everything from `meta` and talk to tmux through the saved socket. Generated scripts, hook commands and MCP clients invoke the binary directly.

`core/adapters.rs` selects the launcher from `agents.kind`, an additive nullable `TEXT` column; `NULL` means Codex for existing workers. Codex uses process-local `-c` overrides. Claude uses its own MCP/settings files and worker Stop/UserPromptSubmit hooks, separate from the lead's files. `up` saves `claude_bin` from environment > project file > `claude`, for both the lead and workers. It also writes `claude_worker_args` from `agents.claude.args` or safe-dependent defaults. For older sessions the adapter reads optional `claude_worker_args`, falling back to `--dangerously-skip-permissions`, or `--permission-mode acceptEdits` when `permission_mode` is `safe`; the lead's extra `AGENT_BUS_CLAUDE_ARGS` are not worker arguments.

Generic workers are defined in `agent-bus.toml` as `[agents.<name>]` with `adapter = "generic"`; `agents.kind` then holds that name. `core/config.rs` validates the definition (name `[a-z][a-z0-9_]*` up to 32 characters, `lead`/`bus` reserved; `command` with `{prompt}` exactly once; `env` keys `[A-Z_][A-Z0-9_]*` without `AGENT_NAME`/`AGENT_BUS_DIR`; `turn_end` `idle` or `hook`; `idle_after_sec` 1–3600 in idle mode only; known placeholders only) and `up` writes every definition, unsubstituted, to `meta.generic_agents` (`{}` when none). At launch `adapters.rs` substitutes `{cli}`, `{agent}`, `{bus_dir}`, `{worktree}`, `{mcp_config}`, `{prompt}`, `{rules}`, `{hook_stop}` and `{hook_busy}` in `command` elements, `env` values and the keys and strings of `mcp_config`, writes `mcp_config` as JSON to `run/<name>-mcp.json`, and generates a script that exports `AGENT_NAME` and each `env` entry, then runs the argv with every element `shq`-quoted. `{prompt}` carries the worker rules before the start prompt unless the command uses `{rules}` separately. Paths containing `$` are refused. `AgentKind::resolve` accepts a name present in `meta.generic_agents`, so `delegate_task.agent`, `request_review.agent` and `roles.*` accept it; a worker whose definition has gone cannot be launched, restarted or selected by name.

`up` and `run` load `agent-bus.toml` from the git root for new sessions (after the existing-session attachment path), reject unknown keys, invalid types, non-positive worker/review limits, invalid budgets, layouts or agent kinds, and print `Using agent-bus.toml.` when loaded. The pure `commands/up.rs::session_settings` resolves CLI > environment > file > default; the optional tables are illustrated in `agent-bus.example.toml`. `AGENT_BUS_MAX_WORKERS` and `AGENT_BUS_MAX_ROUNDS` provide environment overrides for the limits. Explicit `AGENT_BUS_SAFE_MODE` values override the file (`1` enables safe mode, every other set value disables it), while `--safe` always enables it. Check commands are trimmed consistently across sources. Each new session writes resolved binaries, arguments, limits, permissions and budgets, plus `role_implementer` (default `codex`) and `role_reviewer`, `role_planner`, `role_tester` (empty when unset) and `generic_agents`. `role_implementer` selects `delegate_task`'s default kind when `agent` and `worker` are omitted; `role_reviewer` selects `request_review`'s default kind when `agent` and `worker` are omitted, falling back to Claude for Codex/Gemini implementations or Codex for Claude implementations when unset. The role, worker-argument and `generic_agents` keys are always written so removing file entries clears stale overrides. `agent-bus config check` uses the same loader to print only explicit metadata contributions without opening the bus database or starting agents.

### Run mode

`agent-bus run "<goal>"` or `agent-bus run --spec FILE` starts the same session as `up`, with the goal as the lead's first prompt. The run prompt tells the lead to continue without user questions, record assumptions, and finish with `finish_run`. The `meta` table stores `run_goal`, `run_status` (`running`, `succeeded`, `failed`, `needs_human`), `run_started_at`, `run_budget_min`, `run_mode` (`merge` or `pr`) and `run_base_branch`.

The goal is copied to `.agent-bus/run/goal.md`. The Claude Stop hook regenerates `.agent-bus/run/progress.md` from database state after every lead turn; the existing message handling blocks stopping when notices need attention. `agent-bus status --progress` prints that progress file. `agent-bus run --resume` restarts the last run's lead with the saved goal and progress, keeping its original start time and budget. The existing restoration of limits, session name, check, layout, task budget and permission mode as CLI arguments remains unchanged. Binaries, worker arguments and roles resolve afresh from environment > file > default. Attaching to the running session skips file/settings validation.

`--run-budget-min N` > `AGENT_BUS_RUN_BUDGET_MIN` > file `session.run_budget_min` > 240 minutes determines each new run's budget; `0` disables it. Once elapsed time exceeds the budget, `wait_for_tasks` posts one unread notice asking the lead to wrap up with `needs_human`. This uses the existing edge-triggered wait: the unread notice returns control to the lead once, rather than making every subsequent wait return because the run remains over budget.

`finish_run` takes `status` (`succeeded`, `failed` or `needs_human`) and `summary`, refuses success while tasks are open, updates `run_status`, and writes `.agent-bus/run/report.md`. In default `merge` mode, approved tasks merge into the current branch. `--pr` requires a clean working tree and creates `agent-bus/run-<UTC timestamp>` from the current branch; approved tasks merge there. On `succeeded`, `finish_run` pushes that branch and opens one pull request using `gh`, requiring a git remote.

## tmux layout

`up --layout background|split` (or `AGENT_BUS_LAYOUT`) saves `meta.layout`, defaulting to `background`. Missing layout metadata means `split` for older sessions. The lead starts in a window named `lead`. In background mode, workers use detached `new-window` / `split-window` calls in a separate `workers` window with a tiled layout; launches never select that window. Split mode keeps workers beside the lead with the `main-vertical` layout. A missing workers window is recreated on the next launch. Window and session names use exact tmux targets.

Sessions have `@agent_bus=1`. F2 is bound only when unbound or already owned by agent-bus, and toggles between `lead` and `workers` (showing a message when no workers exist). The server-wide binding checks `@agent_bus` and sends F2 through in other sessions. User tmux config files are never changed. `agent-bus view [lead|workers]` selects a window through the saved socket, then attaches or switches the client. In split mode there is no separate workers window.

The session's status bar runs the absolute binary with `AGENT_BUS_DIR` and `status --line` every two seconds. This command opens the existing database read-only with a short busy timeout, queries live panes once, and prints compact worker states and task numbers. Missing state or read errors produce no output and exit 0; plain `status` keeps its detailed output.

## Waking agents up

An agent only reacts while it is in a turn, so every agent has a status: `idle`, `busy` or `stopped`.

- `deliver(name)` claims undelivered messages in an `IMMEDIATE` transaction. If the agent is idle, it marks them delivered, sets the agent busy and types one line, `[agent-bus] ...`, into its pane. A busy agent keeps its messages queued, with one exception: a busy **Codex worker** gets `STEER_KINDS` (`task_amended`, `task_cancelled`, lead `message`) at once. In Codex's TUI, Enter during a running turn injects the text into that turn, so the worker reacts at its next step instead of finishing the old version first. `AGENT_BUS_CODEX_STEER=0` (`meta.codex_steer`) turns this off. The lead and busy Claude, Gemini and generic workers are never steered.
- **Codex** runs `hook codex-notify` at the end of each turn (`agent-turn-complete`). The hook marks the worker idle and delivers what is queued. If the worker ended its turn without `report_done` (`report_review` for review tasks) / `report_blocked`, the bus sends a reminder (twice at most), then tells the lead with a `worker_stalled` message. A lead `send_message` or `amend_task` for the task starts that count again (`resume_after_lead_message`), so a worker that stalls after being nudged is reminded and reported again.
- **Claude lead**: `UserPromptSubmit` marks the lead busy. `Stop` either blocks the stop with `{"decision":"block","reason":"[agent-bus] ..."}` when messages are waiting, so Claude keeps working, or marks the lead idle.
- **Claude workers**: `claude_worker_busy` handles UserPromptSubmit; `claude_worker_stop` runs the shared `hooks/worker.rs` turn-end logic, including the same reminders and stall notice as Codex. It delivers queued notices through a blocking Stop-hook response instead of typing into the busy pane; delivery does not mark messages read. With nothing pending it leaves the worker idle.
- Hooks never fail the agent's session: errors are logged to `logs/hooks.log` and the process exits 0.

Gemini workers use the same shared turn-end logic through `gemini-worker-stop` (AfterAgent), committing the worker as idle with notices still unclaimed, printing nothing, then calling `deliver(worker)` and, when needed, `deliver(LEAD)`. Gemini queues the typed notice while the final response is still streaming and submits it once idle as a fresh top-level turn; BeforeAgent marks busy and AfterAgent runs again, even for a text-only response. Do not return `decision: deny`: Gemini CLI 0.29.5 recursively retries with the same prompt ID and suppresses AfterAgent in that nested call, leaving the worker busy indefinitely. Delivery failures use the normal hook error log and exit 0. Last output comes from `prompt_response`. Gemini launch settings trust the bus MCP server (`mcpServers.agent-bus.trust = true`) and combine MCP and hooks in `run/<name>-settings.json`, passed through `GEMINI_CLI_SYSTEM_SETTINGS_PATH`; `hooksConfig.enabled = true` and `security.folderTrust.enabled = false` prevent disabled hooks and folder-trust prompts. Worker rules are included in the initial `-i` prompt. `gemini_bin` resolves from `AGENT_BUS_GEMINI_BIN` > `agents.gemini.bin` > `gemini`; `gemini_worker_args` uses `agents.gemini.args`, or `--yolo` / safe `--approval-mode auto_edit`. Gemini is not required at `up`. Gemini launches reject bus, CLI and worktree paths containing `$` because Gemini expands environment variables in every settings string. Generated configuration never writes to user settings or the worktree.

Generic workers end a turn in one of two ways. With `turn_end = "hook"`, the CLI's own hook runs `agent-bus hook worker-stop [--agent NAME] [--output-field FIELD]` (the `{hook_stop}` placeholder): `--agent` defaults to `AGENT_NAME`, stdin is read only when `--output-field` names the JSON field holding the turn's output, and nothing is printed. It commits the shared turn end (`core/turns.rs`), then calls `deliver(worker)` and, when needed, `deliver(LEAD)`; `hook worker-busy` marks the worker busy. With `turn_end = "idle"` (the default), `wait_for_tasks` treats a busy worker whose pane has not changed for `idle_after_sec` (default 30) as having ended its turn: it runs the same turn-end logic (reminders, then `worker_stalled`) instead of posting `worker_silent`, then delivers the held notices. Busy idle-mode workers without a working task are swept the same way, and `cancel_task` marks such a worker idle before delivering so the cancellation is typed at once. Idle detection runs only while the lead waits.

## Task lifecycle

```
assigned ──get_task──► in_progress ──report_done──► done ──approve_task──► merged / approved
                            ▲   │                     │
                            │   └─report_blocked─► blocked
                            │                         │
                            └──── get_task ◄── changes_requested ◄── request_changes

review task: assigned ──get_task──► in_progress ──report_review──► reviewed

any open status ──cancel_task / stop_worker──► cancelled
```

- `delegate_task` accepts `agent: "codex"`, `agent: "claude"`, `agent: "gemini"` or a generic agent name (defaulting to `role_implementer`, then Codex when unset); names are numbered independently as `codex-N`, `claude-N`, `gemini-N` and `<name>-N`. A supplied `worker` without `agent` uses that worker's kind; when both are supplied they must match. Reuse and revival select the requested kind, while all kinds share `max_workers`. When idle workers of another kind fill the limit, the response includes `worker slots are used` and asks the lead to stop one or use that kind.
- `restart_worker` preserves the worker kind, task, branch, worktree and index, resets `stall_nudges`, regenerates the launch script from current meta, and uses `respawn-pane -k` when the pane exists and is still owned by that worker. Otherwise it creates a pane in the background `workers` window, or splits from the lead in split mode. Optional `codex_args` updates meta for later Codex launches.
- `request_changes` is limited by `--max-rounds` (3 by default).
- The lead answering a blocked task with `send_message` (with `task_id`) moves it back to `in_progress`.
- `cancel_task` frees the worker, discards its uncommitted changes (`git reset --hard <base> && git clean -fd`) so it can be reused, and tells it to stop. The worktree is discarded only while the worker still holds that task. `stop_worker` cancels the worker's open implementation task but keeps its changes. For review tasks, both tools restore the reviewer's worktree before releasing it.
- Worker stop reasons are stored separately from status in `tasks.stop_reason` / `stop_detail`: `report_done.outcome` is `completed` (default), `partial` (requires remaining work and why, at least 10 characters), or `no_change` (snapshot equals `base_commit`; refused for planners), validated before checks. `report_blocked.reason` stores `blocked:question` (default), `blocked:environment`, or `blocked:scope`; cancellation stores `cancelled`. `request_changes` (including `update_base`) and lead messages that unblock a task clear both fields. Lead messages, task diffs, status/progress and run reports show the reason; partial approval adds a note without refusing. Review verdicts are unchanged.
- `report_blocked` is accepted only for a task that is assigned, in progress, changes requested or already blocked; a closed task stays closed.

### Verification and review loop

Workers run tests once on the clean worktree before edits. `report_done` requires `verification`: commands run and their last output lines, so workers prove their work before review. When `meta.check_cmd` is set by `agent-bus up --check "<cmd>"`, reporting first runs it in the worker's worktree with a timeout of min(check timeout, 270 s). A failure refuses `report_done` for the worker to fix; a timeout allows reporting. `approve_task` runs the check again.

`delegate_task` accepts an optional `acceptance` list of checkable criteria: strings or objects `{text, cmd}` (with `cmd` optional), including at least one thing that must NOT happen. `get_task` numbers them after the brief, and `get_task_diff` repeats them so the lead checks the diff and evidence against stated criteria. When two open tasks change the same file, the diff includes `Overlap: <path> is also changed by task #N`. The lead prompt and skill call for an independent read-only review of non-trivial diffs, with findings verified before use.

`core/acceptance.rs` runs command criteria sequentially with `bash -c` in the worker's worktree at both `report_done` and `approve_task`, even without `check_cmd`. All commands in one run share a total timeout of min(check timeout, 270 s), separate from the project check. It stops at the first failure and includes the criterion, command and output tail. Failure refuses reporting; timeout allows reporting with a note. Failure or timeout at approval commits nothing. Cancellation also refuses the operation. Successful command runs append counts such as `Acceptance commands: 1/1 passed.`; text-only criteria remain manual. `approve_task`'s `skip_check` skips both the project check and acceptance commands.

`approve_task` accepts an optional `rationale`. Every approve / `request_changes` decision is appended to `.agent-bus/logs/reviews.jsonl`; `agent-bus status --reviews [N]` shows the last N. From review round 2, `request_changes` reminds the lead to add a one-line rule to AGENTS.md / CLAUDE.md when the problem is a pattern, so repeated feedback becomes a shared lesson.

`agent-bus up --task-budget-min N` / `AGENT_BUS_TASK_BUDGET_MIN` defaults to 60 minutes; `0` disables it. `wait_for_tasks` tells the lead once when a task has been open longer than the budget, catching runaway work. The lead inspects it with `peek_worker`, then narrows it with `amend_task` or uses `cancel_task`.

## Planner and tester tasks

`delegate_task.role` is `implementer` (default), `planner` or `tester`. Kinds resolve from explicit `agent`, then the named worker's kind, then meta `role_<role>` (project `roles.<role>`), then `role_implementer`, then Codex. Every new session writes `role_planner` and `role_tester`, including empty defaults so removed settings cannot linger. No schema additions are needed: `tasks.kind` is NULL for implementations, `plan` for planners, `test` for testers, or `review` for independent reviews.

A planner's prefixed brief requests read-only investigation and an ordered plan with files, actions, acceptance criteria/verification commands, dependencies, suggested agent kinds, risks and questions. Its worktree is detached at the main branch HEAD; `base_commit` holds that commit and `reviewed_tree` its tree. Planner acceptance criteria cannot contain commands. `report_done` skips project/acceptance checks and compares the detached worktree against the snapshot inside an IMMEDIATE transaction; edits are discarded and reporting refused, keeping ignored output. The summary holds the plan. The worker stays detached while the lead reviews it: `get_task_diff` returns the plan without a patch/merge check; `request_changes` uses normal rounds but refuses `update_base`; `request_review` is refused.

`approve_task` on a done plan saves `approved`, clears worker ownership and logs acceptance with `merged: false`, without checks, commits or merging. It then restores the worker to its branch at current main HEAD, preserving acceptance if restoration fails, as with completed reviews. Cancellation and stopping restore planner worktrees before releasing them. Shared status groups, progress/run reports and budget tracking include planners normally; their turn-end reminder says `report_done`, as for implementations.

Tester briefs require automated tests only and precise reports of production bugs; a failing test that exposes such a bug is omitted or skipped using the project's convention, without changing production code. Test tasks otherwise use every normal implementation path, including checks, command criteria, independent review, feedback, commits and merges.

## Updating a running task

`amend_task` stores the lead's note as a `task_amended` message for the worker. Busy Codex workers get a notice mid-turn when steering is enabled; busy Claude, Gemini and generic workers receive it at turn end. `get_task` lists every such note after the brief ("Updates from the lead"), and reading the task marks them read. `report_done` is refused while the worker has unread updates for that task: a safety net for a notice that got lost (e.g. typed while Codex was still starting) or a Codex that only queues it, so the update is applied before the lead reviews anything.

A Codex `PostToolUse` hook returning `additionalContext` would be another way in, but non-managed hooks need manual trust, and skipping it (`--dangerously-bypass-hook-trust`) would also run any untrusted hook that the repository itself ships. agent-bus does not use Codex hooks.

## Independent review tasks

`request_review {task_id, focus?, agent?, worker?}` accepts only a `done` implementation task and refuses a second open review of it. Reviewer kind selection is `agent` > the named worker's kind > meta `role_reviewer` (project `roles.reviewer`) > Claude for Codex, Gemini and generic implementations or Codex for Claude implementations. If both `agent` and `worker` are supplied, they must match. The shared `select_worker` path reuses, revives or prepares a worker within `max_workers`, excluding the implementer.

`snapshot_tree` includes the implementer's tracked and untracked changes using a temporary index; its files and real index stay untouched. `git commit-tree <tree> -p <task base_commit>` creates a review commit in the object store. `prepare_review_worktree` detaches the reviewer at it; the reviewer's branch remains untouched. `git diff HEAD^` shows the exact change. The generated brief includes the implementation brief, amendments, acceptance criteria, summary/verification and optional `focus`, with instructions to inspect and run checks without editing files.

Implementation tasks have `tasks.kind = NULL`. Reviews add `kind = "review"`, `review_of` (implementation id), `reviewed_tree` (snapshot tree) and `review_result` (JSON); all four columns are in both `SCHEMA` and `COLUMNS_ADDED`. The existing `base_commit` field stores the review commit. Reviews share assigned/in-progress/blocked states but finish at terminal `reviewed`, outside `OPEN_TASK_STATUSES` and `WORKING_TASK_STATUSES`. `report_review` takes `verdict` (`approve` or `request_changes`), `summary`, `findings` and `verification`. Findings require `severity` (`blocking`, `should_fix` or `nit`) and `issue`; `file`, `line` and `scenario` are optional.

`report_review` starts an `IMMEDIATE` database transaction and re-reads the task and current worker ownership. It requires a detached worktree and compares its snapshot with `reviewed_tree`. A mismatch refuses reporting and discards edits with `checkout --detach --force <review commit>` plus `clean -fd`, keeping ignored build output and leaving branches untouched. On success it stores the JSON report, marks `reviewed`, clears `current_task` and marks the worker idle, then commits **before** restoring the worktree to its branch at main repo HEAD. The result remains stored if restoration fails, and the lead message includes the error. The bus appends `independent_review` with verdict/counts to `logs/reviews.jsonl` and posts a `review_done` lead message, which wakes `wait_for_tasks`.

`get_task_diff` on the implementation task shows the latest open review and latest reviewed findings under **Independent review**, notes when the completed review covered an older snapshot, and ignores cancelled reviews. Findings inform the lead's decision; they do not approve the implementation. `report_done` rejects review tasks, and `report_review` rejects implementation tasks. `request_changes`, `approve_task` and `amend_task` reject review tasks: answer a blocked reviewer with `send_message` and `task_id`, or cancel it. `cancel_task` and `stop_worker` restore an existing review worktree before clearing the task and committing cancellation, so a restore failure leaves the task held. `restart_worker` preserves the detached snapshot while the review is open.

## Waiting for workers

`wait_for_tasks` polls the database every 2.5 s. Its default timeout is 110 s: Claude Code only hands the lead what the user typed once the running tool call returns, so a short wait keeps the user from waiting long to be heard. When the call is cancelled (the MCP request's cancellation token, e.g. Esc), the loop stops without reading the inbox, so no event is consumed by a result nobody receives. It is **edge-triggered**: it returns on a new event, that is an unread message for the lead (`task_done`, `review_done`, `task_blocked`, `worker_stopped`, `worker_not_started`, chat), or when nothing is left in flight, or on timeout. A task that was already reported and is still waiting for review is listed under "Still waiting for you" but does not make the next call return at once, so the lead can review one task while it waits for the others.

A worker that dies mid-task never reports. Its launch script runs `mark-stopped`, which posts a `worker_stopped` message once per task per launch; `wait_for_tasks` does the same when it finds the worker's pane gone (e.g. the pane was killed). Tasks of dead workers no longer count as in flight; `wait_for_tasks` names them and points to `restart_worker` / `cancel_task` instead of advising another wait, which would return at once.

Each launch records `agents.launched_at` (an additive nullable column, migrated for existing databases). Launches and messages use fractional UTC timestamps so a quick restart can produce a new event on the same task. `has_message_since` suppresses lifecycle notices only at or after that launch; old rows without a launch time retain the once-per-task guard.

For a live worker still holding an `assigned` task, `wait_for_tasks` posts one `worker_not_started` lead message per launch after `AGENT_BUS_STARTUP_STALL_SEC` (default 90, `0` disables). `up` validates and saves it as `meta.startup_stall_sec`; old databases default to 90. SQL measures age from the later of task creation and launch. The message includes up to 15 final pane lines (1,500 characters); capture errors do not fail the wait. Dead workers get `worker_stopped` instead.

Busy never expires by itself: only a turn-end hook makes a worker idle, and a turn that is interrupted or dies on an API error or usage limit fires none. `wait_for_tasks` therefore hashes the pane of every busy worker with a working task on each poll (`report_worker_silent`). A working Codex, Claude or Gemini redraws its pane constantly (generic idle-mode workers use `idle_after_sec` and the turn-end logic instead, see above), so a pane unchanged for `AGENT_BUS_WORKER_SILENT_SEC` (default 600, `0` disables; saved as `meta.worker_silent_sec`) produces one `worker_silent` lead message with the pane tail. The worker is marked idle and `deliver` types the notices that were held for the end of its turn. New pane content starts the clock again. The hashes live in the lead's MCP process only; no other agent needs them, and a restarted lead starts the clock afresh.

`deliver` claims messages before typing. If typing into the pane fails, `release_delivery` marks them undelivered again and restores an idle agent, so the next delivery retries.

## Permissions

By default the Claude lead and workers run with `--dangerously-skip-permissions`, Gemini workers with `--yolo`, and Codex workers with `--dangerously-bypass-approvals-and-sandbox` (must be used without `-a`, or Codex exits). `up --safe` switches the lead to normal Claude prompts, Claude workers to `--permission-mode acceptEdits`, Gemini workers to `--approval-mode auto_edit`, and Codex to `-s workspace-write -a never`. The mode is stored in `meta.permission_mode`. Explicit worker arguments replace permission defaults, including in safe mode; startup warns on stderr if they contain a bypass flag. Generic workers run their `command` verbatim in both modes, with the same warning. The example file keeps argument overrides commented out. Claude workers can still show worktree-trust or bypass-confirmation prompts; startup-stall notices expose the pane output but cannot answer them.

## Git

- Workers never commit. The lead reviews uncommitted changes through **snapshots**: `snapshot_tree` copies the worker's index to a temporary file, runs `git add -A` and `git write-tree` against it (`GIT_INDEX_FILE`), and returns a tree hash. New files are included, ignored files are not, and the worker's own index and files are never touched.
- `get_task_diff` diffs two tree-ish objects. To keep the lead's context small, it returns the file list with line counts, and the patch only when it is at most 12,000 characters (`INLINE_DIFF_CHARS`, about 3k tokens). Otherwise the lead asks for specific `files`. `request_changes` stores a snapshot in `tasks.review_tree`; in later rounds the default scope (`auto`) diffs from that snapshot, so the lead only re-reads what the worker changed since its feedback. Snapshots are unreachable objects, kept until `git gc` prunes them (2 weeks by default); if one is gone, the full diff is used.
- **Review commit.** `request_review` wraps the exact snapshot in a commit with the task base as parent and detaches a different worker at it; it never checks out or resets the implementing worker.
- **Merge check.** Other tasks may be merged while one is running. `get_task_diff` wraps the snapshot in a throwaway commit on top of the task's base (`commit-tree`) and runs `git merge-tree --write-tree` against the main branch: a merge computed in the object store only, with no worktree, index or ref touched (git ≥ 2.38). It reports a clean merge or the conflicting paths.
- **Updating a task's base.** `request_changes` with `update_base: true` moves the worker's changes onto the latest main branch (`move_changes_onto`): snapshot, `merge-tree`, `reset --hard` to the main branch, `read-tree -u --reset` of the merged tree, then `reset` so the work shows as uncommitted again. Conflicting files keep markers labelled with the branch name and "your changes"; relabelling works on bytes, so files that are not UTF-8 are handled too. `tasks.base_commit` becomes the new base and `review_tree` is cleared, so later diffs show only the task's own work. This is not review feedback: `review_round` stays as it is and the `max_rounds` limit does not apply.
- `approve_task` refuses to merge when the main repo is no longer on the branch `up` started on, or when the merge check finds a conflict (nothing is committed, so the worker can still fix it). When the main branch moved and the change merges cleanly, it first moves the worker's changes onto it with `move_changes_onto` (updating `tasks.base_commit`, clearing `review_tree`), so the checks run on the tree that will be merged; with git older than 2.38 they run on the task's original base. If the main branch moves again while the checks run, nothing is committed and the lead is asked to approve again. Then it runs the project check, if `up --check` / `AGENT_BUS_CHECK_CMD` set one: `bash -c` in the worktree, in its own process group, killed after `AGENT_BUS_CHECK_TIMEOUT_SEC` (600 s) or when the call is cancelled, without blocking the MCP server. The check ends when that shell exits: output already in the pipes is read for at most 250 ms more, so a background job that keeps them open cannot delay or hang the result. A failure returns the last 4,000 characters of output and commits nothing. Otherwise it commits everything in the worktree on the worker branch, then runs `git merge --no-ff` into that branch. If that merge still conflicts, it runs `git merge --abort` and reports the conflicting files.
- A running worker is reused only when its pane is alive, it holds no task, its worktree is clean and its branch is already merged into `HEAD`. If none qualifies, delegation revives the lowest-numbered stopped worker with no open task, an existing clean worktree and a merged branch, subject to the same active-worker limit as a new launch. `reusable`, `revivable` and `refresh_worktree` also require the worktree's current branch to equal `agent.branch`; detached or wrong-branch worktrees cannot receive implementation work. Before a new task, either reusable worktree is hard-reset to the main repo's `HEAD`; explicit `restart_worker` never resets it.
