# Architecture

agent-bus has no daemon. Each agent (the Claude lead and every Codex worker) spawns its own `agent-bus mcp` process over stdio. Those processes share one SQLite database, `<repo>/.agent-bus/bus.db`, and wake each other up by typing into tmux panes.

## Source layout

```
src/
  cli.ts            entry point (the `agent-bus` bin): argv dispatch, help, error handling
  version.ts        package version, read from package.json
  commands/         user commands (up, status, down) and internal ones (hook, register-lead, mark-stopped)
  core/             session state and domain logic
    db.ts             SQLite schema, types and queries
    context.ts        per-process session context and state-directory paths
    delivery.ts       waking agents up: one-line notices typed into idle panes
    workers.ts        worker lifecycle: worktree, Codex launch script, pane, reuse, stop
  mcp/              MCP server and tools
    server.ts         picks the tool set from AGENT_NAME
    lead-tools.ts     delegate_task, wait_for_tasks, get_task_diff, request_changes, approve_task, ...
    worker-tools.ts   get_task, report_done, report_blocked
    shared-tools.ts   send_message, read_inbox, list_status
    result.ts         result helpers and formatting
  hooks/            Codex `notify` and Claude Code Stop / UserPromptSubmit hooks
  prompts/          lead system prompt, worker start prompt and rules
  infra/            thin wrappers around external tools: git, tmux, child processes
test/
  e2e.mjs           end-to-end scenario with fake agents
```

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

The `meta` table holds the session configuration written once by `up`: repo root, main branch, worker and review limits, absolute paths of `node` and `dist/cli.js`, Codex arguments, `PATH`, and the tmux socket. Processes started by Codex run with a filtered environment and without `$TMUX`, so they read everything from `meta` and talk to tmux through the saved socket.

## Waking agents up

An agent only reacts while it is in a turn, so every agent has a status: `idle`, `busy` or `stopped`.

- `deliver(name)` claims undelivered messages in an `IMMEDIATE` transaction. If the agent is idle, it marks them delivered, sets the agent busy and types one line, `[agent-bus] ...`, into its pane. A busy agent keeps its messages queued.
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
```

- `request_changes` is limited by `--max-rounds` (3 by default).
- The lead answering a blocked task with `send_message` (with `task_id`) moves it back to `in_progress`.
- `wait_for_tasks` polls the database every 2.5 s and returns when a task is `done` or `blocked`, a worker dies, a message arrives, or the timeout passes.

## Git

- Workers never commit. The lead reviews uncommitted changes: `get_task_diff` marks new files with `git add --intent-to-add` so that `git diff <base_commit>` shows them.
- `approve_task` commits everything in the worktree on the worker branch, then runs `git merge --no-ff` into the branch checked out in the main repo. On conflict it runs `git merge --abort` and reports the conflicting files.
- A worker is reused only when its pane is alive, it holds no task, its worktree is clean and its branch is already merged into `HEAD`. Before a new task, its worktree is hard-reset to the main repo's `HEAD`.
