# agent-bus

[![CI](https://github.com/dangtienhung/agent-bus/actions/workflows/ci.yml/badge.svg)](https://github.com/dangtienhung/agent-bus/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)

**Claude Code as the lead, Codex CLI as the workers.** You type a request; Claude plans it, spawns Codex workers (each in its own tmux pane and git worktree), hands out tasks, waits for them, **reviews every diff**, asks for fixes or approves and merges. You watch every agent's terminal live.

```
┌──────────────── tmux: agents-<repo> ────────────────┐
│ lead (claude)              │ codex-1  (agent/codex-1)│
│ you type requests here     ├─────────────────────────┤
│                            │ codex-2  (agent/codex-2)│
└──────────────┬─────────────┴────────────┬────────────┘
               │  MCP stdio               │  MCP stdio
               └────────► agent-bus ◄─────┘
                    (.agent-bus/bus.db, SQLite)
```

> **Status: early MVP.** The full flow is covered by an end-to-end test with real tmux, git and MCP, but with fake agents. See [Limitations](#limitations).

## How it works

1. You type a request into the **lead** pane.
2. Claude reads the code, splits the work into independent tasks and calls `delegate_task`. When no worker is free, agent-bus opens a new pane running `codex` in the worktree `.agent-bus/worktrees/codex-N` (branch `agent/codex-N`).
3. Codex calls `get_task`, does the work, then `report_done` (or `report_blocked` to ask the lead a question).
4. The bus notifies Claude. Claude calls `get_task_diff`, reads files and runs tests in the worktree, then either:
   - `request_changes`: the feedback is typed into the Codex pane; Codex fixes it and reports again (3 rounds max by default), or
   - `approve_task`: your project check runs (if you set one with `--check`), then the changes are committed on the worker branch and merged with `git merge --no-ff` into the branch you are on.

   `get_task_diff` also says whether the task still merges cleanly, since other tasks may have been merged in the meantime. If it would conflict, Claude calls `request_changes` with `update_base: true`: the bus moves the worker's changes onto the latest branch, and the worker resolves the conflict markers before anything is committed.
5. Claude sums up for you.

**Changed your mind while a worker is busy?** Just type the addition into the lead pane. The lead sees it within about two minutes (when its current `wait_for_tasks` returns) and either amends the running task (`amend_task`: the update is typed into the worker's pane at once, and Codex takes it into the turn it is running; the worker cannot report done before reading it), folds it into its review feedback, or cancels and re-delegates the task.

Agents share structured data (tasks, feedback, messages) through one MCP server backed by SQLite, and are woken up by a one-line `[agent-bus] ...` notice typed into their pane when they are idle. See [docs/architecture.md](docs/architecture.md) for the details.

## Requirements

- macOS or Linux (Windows: use **WSL**)
- Node.js ≥ 22, `git` (≥ 2.38 for the conflict check), `tmux` (`brew install tmux` / `apt install tmux`)
- [Claude Code](https://docs.anthropic.com/en/docs/claude-code) CLI (`claude`), signed in
- [Codex CLI](https://github.com/openai/codex) (`npm i -g @openai/codex`), signed in with `codex login`. Tested with Codex 0.174.

## Install

From source:

```bash
git clone https://github.com/dangtienhung/agent-bus.git
cd agent-bus
npm install
npm run build
npm link          # puts the `agent-bus` command on your PATH
```

## Try it on a sample project

```bash
git clone https://github.com/dangtienhung/agent-bus.git && cd agent-bus
npm run demo
```

`npm run demo` checks the requirements, builds agent-bus, creates a small sample repo in `~/agent-bus-demo` (two modules with `node --test` tests, no dependencies) and opens the tmux session there, with `--check "npm test"` and 2 workers. It prints a request to paste into the lead pane. The agents only work inside that folder.

```bash
npm run demo -- --reset          # start again from a fresh sample repo
npm run demo -- ~/elsewhere      # put the sample repo somewhere else
npm run demo -- --safe           # other flags go to `agent-bus up`
```

If `claude` is a shell alias or function on your machine, the script looks for the real binary; set `AGENT_BUS_CLAUDE_BIN=/path/to/claude` if it picks the wrong one.

## Usage

```bash
cd ~/code/your-project       # a git repo with at least one commit, on a branch
agent-bus up                 # opens tmux with the Claude lead on the left
```

Type a request into the lead pane, for example:

> Add CRUD API routes for the orders table (Next.js route handlers + Prisma), with validation and tests. Split it between 2 workers.

Other commands:

```bash
agent-bus status                     # agents and tasks (run from another terminal)
agent-bus down                       # close the tmux session, keep worktrees
agent-bus down --remove-worktrees    # close and clean up worktrees and merged branches
agent-bus up --max-workers 2 --max-rounds 2
agent-bus up --safe                  # keep permission prompts and the Codex sandbox
agent-bus up --check "npm ci && npm test"   # must pass in the worker's worktree before a merge
```

The `--check` command runs with `bash -c` in the worker's worktree. A worktree is a fresh checkout: it has no `node_modules`, build output or other ignored files, so install what the check needs in the command itself. When the check fails, `approve_task` commits nothing and gives the lead the end of the output (about 4,000 characters), which it sends back to the worker.

## Claude Code skill: `/worker-codex`

The lead's system prompt already tells Claude to delegate code changes. The `worker-codex` skill spells out the whole workflow (investigate, split, brief, review, merge), so Claude follows it on its own whenever you ask for a code change in an agent-bus session, or when you type `/worker-codex <request>`. Install it once for your user:

```bash
mkdir -p ~/.claude/skills && ln -s "$PWD/skills/worker-codex" ~/.claude/skills/worker-codex   # run in the agent-bus folder
```

In a Claude session without agent-bus, the skill only tells you to run `agent-bus up`.

## Permissions

Agents run unattended, and an approval prompt in a pane nobody watches would stall the whole team. So by default **neither agent asks for permission**:

- Claude lead: `--dangerously-skip-permissions`
- Codex workers: `--dangerously-bypass-approvals-and-sandbox` (no approvals, **no sandbox**, network allowed)

Only run this on a machine and a repository you are willing to let the agents change. Good to know:

- The first time, Claude shows a warning dialog in the lead pane. Accept it once; Claude remembers it.
- Claude refuses this mode when run as root or with `sudo`.
- Nothing is pushed: approved work is merged into your local branch, and you review it before pushing.

`agent-bus up --safe` (or `AGENT_BUS_SAFE_MODE=1`) brings back Claude's permission prompts and runs Codex with `-s workspace-write -a never`: writes only inside its worktree, no network, never asks.

Inside tmux the mouse is on (click to switch panes). `Ctrl-b z` zooms a pane in and out, `Ctrl-b d` detaches (agents keep running; run `agent-bus up` again to reattach).

## Configuration

Environment variables read by `agent-bus up`:

| Variable | Default | Notes |
|---|---|---|
| `AGENT_BUS_SAFE_MODE` | `0` | `1` is the same as `up --safe` (see [Permissions](#permissions)) |
| `AGENT_BUS_CODEX_ARGS` | `--dangerously-bypass-approvals-and-sandbox` (`-s workspace-write -a never` with `--safe`) | Replaces the default Codex flags. Never combine the bypass flag with `-a`: Codex exits with an error. Add e.g. `-m <model>` |
| `AGENT_BUS_CLAUDE_ARGS` | (empty) | Extra Claude flags, e.g. `--model opus`. `--dangerously-skip-permissions` is added unless `--safe` |
| `AGENT_BUS_CODEX_BIN` / `AGENT_BUS_CLAUDE_BIN` | `codex` / `claude` | |
| `AGENT_BUS_CODEX_TRUST` | `1` | Mark worker worktrees as trusted so Codex does not prompt at startup |
| `AGENT_BUS_CODEX_STEER` | `1` | Type task updates, cancellations and lead messages into a busy worker's pane at once (Codex injects them into the running turn). `0` holds them until the turn ends |
| `AGENT_BUS_ENTER_DELAY_MS` | `700` | Pause before Enter when typing into a pane. Raise it if a TUI swallows the Enter |
| `AGENT_BUS_CHECK_CMD` | (none) | Same as `up --check`: shell command that must pass before `approve_task` merges |
| `AGENT_BUS_CHECK_TIMEOUT_SEC` | `600` | The check is killed (and the approval refused) after this many seconds |

agent-bus **never edits your config files**. Everything is passed as launch flags:

- Claude: `--mcp-config`, `--settings` (hooks and the `mcp__agent-bus` permission), `--append-system-prompt`.
- Codex: `-c mcp_servers.agent_bus.*`, `-c notify=...`.

The `.agent-bus/` folder is added to `.git/info/exclude`, so it never ends up in a commit.

## MCP tools

| Lead (Claude) | Worker (Codex) | Both |
|---|---|---|
| `delegate_task`, `wait_for_tasks`, `get_task_diff`, `request_changes`, `approve_task`, `amend_task`, `cancel_task`, `peek_worker`, `stop_worker` | `get_task`, `report_done`, `report_blocked` | `send_message`, `read_inbox`, `list_status` |

## Limitations

- **Tested end to end with real tmux, git and MCP**, but with Claude and Codex replaced by fake agents (`npm test`). The `-c` overrides have been parsed successfully by a real Codex. On your first run with real agents, check that the `[agent-bus] ...` line typed into a TUI is submitted; if not, raise `AGENT_BUS_ENTER_DELAY_MS`.
- If you are typing into a worker pane at the moment the bus types a notice, the two texts get mixed. Type into the lead pane, not into workers. Notices can reach a worker at any time, not only between turns.
- Mid-turn updates rely on Codex's TUI: Enter while it works adds the text to the running turn (Codex 0.166 does this by default). An older Codex that queues the text instead still gets it, at the end of the turn.
- `-c notify=...` overrides the `notify` in your `~/.codex/config.toml`, **only for worker sessions**.
- With `--safe`, workers have no network (`workspace-write` sandbox). Commands that need the network fail and Codex sees the error; they do not hang.
- Conflicts are detected before approval (needs git ≥ 2.38) and sent back to the worker. If a merge still fails (e.g. you committed to the branch in the meantime), the bus runs `merge --abort` and tells the lead. The lead refuses to merge while your main repo is on a different branch than the one `agent-bus up` started on.
- The project check runs on the worker's changes on top of the commit the task started from, not on the merged result. When `get_task_diff` says the branch moved, the lead can have the worker update first (`update_base`).
- If a worker dies mid-task, the lead is told once and can `cancel_task` (which discards that worker's uncommitted changes) and delegate again.
- One task per worker at a time; 3 workers max by default.

## Contributing

Issues and pull requests are welcome. See [CONTRIBUTING.md](CONTRIBUTING.md) for the dev setup and test workflow, and [SECURITY.md](SECURITY.md) to report a vulnerability.

## License

[MIT](LICENSE)
