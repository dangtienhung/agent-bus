# Architecture

agent-bus has no daemon. Each agent (the Claude lead and every Codex worker) spawns its own `agent-bus mcp` process over stdio. Those processes share one SQLite database, `<repo>/.agent-bus/bus.db`, and wake each other up by typing into tmux panes.

## Source layout

```text
Cargo.toml          crate metadata and version
src/
  main.rs           binary entry: argv dispatch, help, error and hook-panic handling
  commands/         user commands (up, status, view, down) and internal ones (hook, register-lead, mark-stopped)
  core/             session state and domain logic
    db.rs             SQLite schema, types and queries (rusqlite)
    context.rs        per-process session context and state-directory paths
    delivery.rs       waking agents up: one-line notices typed into idle panes
    workers.rs        worker lifecycle: worktree, Codex launch script, pane, reuse, stop
    tasks.rs          task operations shared by tools (cancel)
  mcp/              rmcp server and tools
    server.rs         picks the tool set from AGENT_NAME
    lead_tools.rs     delegate_task, wait_for_tasks, get_task_diff, request_changes, approve_task, cancel_task, restart_worker, ...
    worker_tools.rs   get_task, report_done, report_blocked
    shared_tools.rs   send_message, read_inbox, list_status
    params.rs         tool input types and descriptions
    result.rs         result helpers and formatting
    tools_reference.json  normalized tool schema fixture
  hooks/            Codex notify and Claude Code Stop / UserPromptSubmit hooks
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
| `worktrees/codex-N/` | one git worktree per worker, on branch `agent/codex-N` |
| `run/lead.sh`, `run/codex-N.sh` | generated launch scripts |
| `lead-prompt.md`, `claude-mcp.json`, `claude-settings.json` | generated Claude flags |
| `logs/hooks.log` | errors raised inside hooks |
| `logs/reviews.jsonl` | append-only approve / request_changes decisions |

The `meta` table holds the session configuration written once by `up`: repo root, main branch, worker and review limits, the absolute path of the running binary (`context::self_exe()`, stored as `meta.cli`), Codex arguments, `PATH`, the project check command, and the tmux socket. Processes started by Codex run with a filtered environment and without `$TMUX`, so they read everything from `meta` and talk to tmux through the saved socket. Generated scripts, hook commands and MCP clients invoke the binary directly.

### Run mode

`agent-bus run "<goal>"` or `agent-bus run --spec FILE` starts the same session as `up`, with the goal as the lead's first prompt. The run prompt tells the lead to continue without user questions, record assumptions, and finish with `finish_run`. The `meta` table stores `run_goal`, `run_status` (`running`, `succeeded`, `failed`, `needs_human`), `run_started_at`, `run_budget_min`, `run_mode` (`merge` or `pr`) and `run_base_branch`.

The goal is copied to `.agent-bus/run/goal.md`. The Claude Stop hook regenerates `.agent-bus/run/progress.md` from database state after every lead turn; the existing message handling blocks stopping when notices need attention. `agent-bus status --progress` prints that progress file. `agent-bus run --resume` restarts the last run's lead with the saved goal and progress, keeping its original start time and budget.

`--run-budget-min N` / `AGENT_BUS_RUN_BUDGET_MIN` defaults to 240 minutes; `0` disables it. Once elapsed time exceeds the budget, `wait_for_tasks` posts one unread notice asking the lead to wrap up with `needs_human`. This uses the existing edge-triggered wait: the unread notice returns control to the lead once, rather than making every subsequent wait return because the run remains over budget.

`finish_run` takes `status` (`succeeded`, `failed` or `needs_human`) and `summary`, refuses success while tasks are open, updates `run_status`, and writes `.agent-bus/run/report.md`. In default `merge` mode, approved tasks merge into the current branch. `--pr` requires a clean working tree and creates `agent-bus/run-<UTC timestamp>` from the current branch; approved tasks merge there. On `succeeded`, `finish_run` pushes that branch and opens one pull request using `gh`, requiring a git remote.

## tmux layout

`up --layout background|split` (or `AGENT_BUS_LAYOUT`) saves `meta.layout`, defaulting to `background`. Missing layout metadata means `split` for older sessions. The lead starts in a window named `lead`. In background mode, workers use detached `new-window` / `split-window` calls in a separate `workers` window with a tiled layout; launches never select that window. Split mode keeps workers beside the lead with the `main-vertical` layout. A missing workers window is recreated on the next launch. Window and session names use exact tmux targets.

Sessions have `@agent_bus=1`. F2 is bound only when unbound or already owned by agent-bus, and toggles between `lead` and `workers` (showing a message when no workers exist). The server-wide binding checks `@agent_bus` and sends F2 through in other sessions. User tmux config files are never changed. `agent-bus view [lead|workers]` selects a window through the saved socket, then attaches or switches the client. In split mode there is no separate workers window.

The session's status bar runs the absolute binary with `AGENT_BUS_DIR` and `status --line` every two seconds. This command opens the existing database read-only with a short busy timeout, queries live panes once, and prints compact worker states and task numbers. Missing state or read errors produce no output and exit 0; plain `status` keeps its detailed output.

## Waking agents up

An agent only reacts while it is in a turn, so every agent has a status: `idle`, `busy` or `stopped`.

- `deliver(name)` claims undelivered messages in an `IMMEDIATE` transaction. If the agent is idle, it marks them delivered, sets the agent busy and types one line, `[agent-bus] ...`, into its pane. A busy agent keeps its messages queued, with one exception: a busy **worker** gets `STEER_KINDS` (`task_amended`, `task_cancelled`, lead `message`) at once. In Codex's TUI, Enter during a running turn injects the text into that turn, so the worker reacts at its next step instead of finishing the old version first. `AGENT_BUS_CODEX_STEER=0` (`meta.codex_steer`) turns this off. The lead is never typed into while busy: that pane is where the user types.
- **Codex** runs `hook codex-notify` at the end of each turn (`agent-turn-complete`). The hook marks the worker idle and delivers what is queued. If the worker ended its turn without `report_done` / `report_blocked`, the bus sends a reminder (twice at most), then tells the lead with a `worker_stalled` message.
- **Claude**: `UserPromptSubmit` marks the lead busy. `Stop` either blocks the stop with `{"decision":"block","reason":"[agent-bus] ..."}` when messages are waiting, so Claude keeps working, or marks the lead idle.
- Hooks never fail the agent's session: errors are logged to `logs/hooks.log` and the process exits 0.

## Task lifecycle

```
assigned ──get_task──► in_progress ──report_done──► done ──approve_task──► merged / approved
                            ▲   │                     │
                            │   └─report_blocked─► blocked
                            │                         │
                            └──── get_task ◄── changes_requested ◄── request_changes

any open status ──cancel_task / stop_worker──► cancelled
```

- `restart_worker` preserves the task, branch, worktree and index, resets `stall_nudges`, regenerates the launch script from current meta, and uses `respawn-pane -k` when the pane exists and is still owned by that worker. Otherwise it creates a pane in the background `workers` window, or splits from the lead in split mode. Optional `codex_args` updates meta for all later launches.
- `request_changes` is limited by `--max-rounds` (3 by default).
- The lead answering a blocked task with `send_message` (with `task_id`) moves it back to `in_progress`.
- `cancel_task` frees the worker, discards its uncommitted changes (`git reset --hard <base> && git clean -fd`) so it can be reused, and tells it to stop. `stop_worker` cancels the worker's open task but keeps its changes.

### Verification and review loop

Workers run tests once on the clean worktree before edits. `report_done` requires `verification`: commands run and their last output lines, so workers prove their work before review. When `meta.check_cmd` is set by `agent-bus up --check "<cmd>"`, reporting first runs it in the worker's worktree with a timeout of min(check timeout, 270 s). A failure refuses `report_done` for the worker to fix; a timeout allows reporting. `approve_task` runs the check again.

`delegate_task` accepts an optional `acceptance` list of checkable criteria, one criterion per item, including at least one thing that must NOT happen. `get_task` numbers them after the brief, and `get_task_diff` repeats them so the lead checks the diff and evidence against stated criteria. When two open tasks change the same file, the diff includes `Overlap: <path> is also changed by task #N`. The lead prompt and skill call for an independent read-only review of non-trivial diffs, with findings verified before use.

`approve_task` accepts an optional `rationale`. Every approve / `request_changes` decision is appended to `.agent-bus/logs/reviews.jsonl`; `agent-bus status --reviews [N]` shows the last N. From review round 2, `request_changes` reminds the lead to add a one-line rule to AGENTS.md / CLAUDE.md when the problem is a pattern, so repeated feedback becomes a shared lesson.

`agent-bus up --task-budget-min N` / `AGENT_BUS_TASK_BUDGET_MIN` defaults to 60 minutes; `0` disables it. `wait_for_tasks` tells the lead once when a task has been open longer than the budget, catching runaway work. The lead inspects it with `peek_worker`, then narrows it with `amend_task` or uses `cancel_task`.

## Updating a running task

`amend_task` stores the lead's note as a `task_amended` message for the worker and types a notice into the worker's pane at once, even mid-turn (see above). `get_task` lists every such note after the brief ("Updates from the lead"), and reading the task marks them read. `report_done` is refused while the worker has unread updates for that task: a safety net for a notice that got lost (e.g. typed while Codex was still starting) or a Codex that only queues it, so the update is applied before the lead reviews anything.

A Codex `PostToolUse` hook returning `additionalContext` would be another way in, but non-managed hooks need manual trust, and skipping it (`--dangerously-bypass-hook-trust`) would also run any untrusted hook that the repository itself ships. agent-bus does not use Codex hooks.

## Waiting for workers

`wait_for_tasks` polls the database every 2.5 s. Its default timeout is 110 s: Claude Code only hands the lead what the user typed once the running tool call returns, so a short wait keeps the user from waiting long to be heard. When the call is cancelled (the MCP request's cancellation token, e.g. Esc), the loop stops without reading the inbox, so no event is consumed by a result nobody receives. It is **edge-triggered**: it returns on a new event, that is an unread message for the lead (`task_done`, `task_blocked`, `worker_stopped`, `worker_not_started`, chat), or when nothing is left in flight, or on timeout. A task that was already reported and is still waiting for review is listed under "Still waiting for you" but does not make the next call return at once, so the lead can review one task while it waits for the others.

A worker that dies mid-task never reports. Its launch script runs `mark-stopped`, which posts a `worker_stopped` message once per task per launch; `wait_for_tasks` does the same when it finds the worker's pane gone (e.g. the pane was killed). Tasks of dead workers no longer count as in flight.

Each launch records `agents.launched_at` (an additive nullable column, migrated for existing databases). Launches and messages use fractional UTC timestamps so a quick restart can produce a new event on the same task. `has_message_since` suppresses lifecycle notices only at or after that launch; old rows without a launch time retain the once-per-task guard.

For a live worker still holding an `assigned` task, `wait_for_tasks` posts one `worker_not_started` lead message per launch after `AGENT_BUS_STARTUP_STALL_SEC` (default 90, `0` disables). `up` validates and saves it as `meta.startup_stall_sec`; old databases default to 90. SQL measures age from the later of task creation and launch. The message includes up to 15 final pane lines (1,500 characters); capture errors do not fail the wait. Dead workers get `worker_stopped` instead.

## Permissions

By default the lead runs with `--dangerously-skip-permissions` and workers with `--dangerously-bypass-approvals-and-sandbox` (must be used without `-a`, or Codex exits). `up --safe` switches to normal Claude prompts and `-s workspace-write -a never` for Codex. The mode is stored in `meta.permission_mode`.

## Git

- Workers never commit. The lead reviews uncommitted changes through **snapshots**: `snapshot_tree` copies the worker's index to a temporary file, runs `git add -A` and `git write-tree` against it (`GIT_INDEX_FILE`), and returns a tree hash. New files are included, ignored files are not, and the worker's own index and files are never touched.
- `get_task_diff` diffs two tree-ish objects. To keep the lead's context small, it returns the file list with line counts, and the patch only when it is at most 12,000 characters (`INLINE_DIFF_CHARS`, about 3k tokens). Otherwise the lead asks for specific `files`. `request_changes` stores a snapshot in `tasks.review_tree`; in later rounds the default scope (`auto`) diffs from that snapshot, so the lead only re-reads what the worker changed since its feedback. Snapshots are unreachable objects, kept until `git gc` prunes them (2 weeks by default); if one is gone, the full diff is used.
- **Merge check.** Other tasks may be merged while one is running. `get_task_diff` wraps the snapshot in a throwaway commit on top of the task's base (`commit-tree`) and runs `git merge-tree --write-tree` against the main branch: a merge computed in the object store only, with no worktree, index or ref touched (git ≥ 2.38). It reports a clean merge or the conflicting paths.
- **Updating a task's base.** `request_changes` with `update_base: true` moves the worker's changes onto the latest main branch (`move_changes_onto`): snapshot, `merge-tree`, `reset --hard` to the main branch, `read-tree -u --reset` of the merged tree, then `reset` so the work shows as uncommitted again. Conflicting files keep markers labelled with the branch name and "your changes". `tasks.base_commit` becomes the new base and `review_tree` is cleared, so later diffs show only the task's own work.
- `approve_task` refuses to merge when the main repo is no longer on the branch `up` started on, or when the merge check finds a conflict (nothing is committed, so the worker can still fix it). Then it runs the project check, if `up --check` / `AGENT_BUS_CHECK_CMD` set one: `bash -c` in the worktree, in its own process group, killed after `AGENT_BUS_CHECK_TIMEOUT_SEC` (600 s) or when the call is cancelled, without blocking the MCP server. A failure returns the last 4,000 characters of output and commits nothing. Otherwise it commits everything in the worktree on the worker branch, then runs `git merge --no-ff` into that branch. If that merge still conflicts, it runs `git merge --abort` and reports the conflicting files.
- A running worker is reused only when its pane is alive, it holds no task, its worktree is clean and its branch is already merged into `HEAD`. If none qualifies, delegation revives the lowest-numbered stopped worker with no open task, an existing clean worktree and a merged branch, subject to the same active-worker limit as a new launch. Before a new task, either reusable worktree is hard-reset to the main repo's `HEAD`; explicit `restart_worker` never resets it.
