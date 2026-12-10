# agent-bus

[![CI](https://github.com/dangtienhung/agent-bus/actions/workflows/ci.yml/badge.svg)](https://github.com/dangtienhung/agent-bus/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)

**Claude Code leads by default; Codex CLI or Gemini CLI can lead too. Codex CLI, Claude Code or Gemini CLI workers write the code.** Watch every agent's terminal live.

agent-bus is a Rust CLI distributed as a single binary that runs a coding team in tmux. You type a request; the lead (Claude Code unless you pick [another lead](#choosing-the-lead)) plans the work, delegates to workers in separate git worktrees, reviews every diff, requests fixes and merges approved changes into your local branch. Workers use Codex by default; the lead can select Claude Code or Gemini CLI per task.

> **Status: early MVP.** The full flow is covered by an end-to-end test with real tmux, git and MCP, but with fake agents. See [Limitations](#limitations).

## Installation

Have these prerequisites installed before starting:

```text
tmux
git >= 2.38
Claude Code CLI (claude), signed in
Codex CLI (codex), signed in
```

Install Codex using its [installation instructions](https://github.com/openai/codex#installation), then sign in with `codex login`.

Install agent-bus using one of these methods:

Shell installer (macOS/Linux):

```bash
curl --proto '=https' --tlsv1.2 -LsSf https://github.com/dangtienhung/agent-bus/releases/latest/download/agent-bus-installer.sh | sh
```

Homebrew:

```bash
brew install dangtienhung/tap/agent-bus
```

npm:

```bash
npm install -g harness-agent-bus
```

The installed command is `agent-bus`.

Build from source with the [Rust toolchain](https://rustup.rs/):

```bash
cargo install --locked agent-bus
# Or install from git:
cargo install --git https://github.com/dangtienhung/agent-bus
```

`npx harness-agent-bus up` works for a quick try, but a global install is recommended. agent-bus writes its binary's absolute path into session scripts (`run/*.sh`), `claude-mcp.json` and hooks. npx's cache path can be cleaned or change between versions, breaking a running session.

Check the installed version:

```bash
agent-bus --version
```

### Install the `/worker-codex` skill

The lead's system prompt already tells Claude to delegate code changes. The `worker-codex` skill spells out the workflow: investigate, split, brief, review and merge. Once installed, Claude follows it whenever you ask for a code change in an agent-bus session, or when you type `/worker-codex <request>`.

Install it once for your user:

```bash
agent-bus install-skill
```

This installs to `~/.claude/skills/worker-codex/`, or under `CLAUDE_CONFIG_DIR` when set. After upgrading agent-bus, or to replace an old symlink install, run:

```bash
agent-bus install-skill --force
```

In a Claude session without agent-bus, the skill only tells you to run `agent-bus up`.

## Requirements

| Dependency | Purpose | Install |
|---|---|---|
| tmux | Live terminal panes for the lead and workers | `brew install tmux` / `apt install tmux` |
| git ≥ 2.38 | Isolated worktrees, conflict checks and merges | `brew install git` / `apt install git` |
| Gemini CLI | Optional coding and review workers; optional lead (`--lead gemini`) | [Gemini CLI](https://geminicli.com/), signed in |
| Claude Code | Default lead agent for planning, delegation and review; optional coding workers | [Claude Code CLI](https://docs.anthropic.com/en/docs/claude-code), signed in |
| Codex CLI | Coding workers; optional lead (`--lead codex`) | [Install Codex](https://github.com/openai/codex#installation), then `codex login`; tested with Codex 0.174 |

Runs on **macOS and Linux**. On Windows, use **WSL**.

## Why?

Splitting work across coding agents also creates coordination work: assigning tasks, keeping changes separate and reviewing the result. agent-bus gives the lead agent that workflow while keeping each worker's terminal visible to you.

- **Watch live.** Every agent runs in its own tmux pane.
- **Every diff reviewed.** The lead reads the changes and runs tests before approving or requesting fixes.
- **Isolated worktrees.** Each worker gets its own checkout and `agent/codex-N`, `agent/claude-N` or `agent/gemini-N` branch.
- **Change your mind mid-task.** Tell the lead; `amend_task` delivers the update to the running worker.
- **Local merges by default.** Approved work is merged locally. Unattended runs with `--pr` push a run branch and open a pull request.

The lead (Claude Code by default, or Codex CLI or Gemini CLI) handles planning and review; Codex, Claude or Gemini workers write the code.

## Quick Start

Start from a git repository with at least one commit and a branch checked out:

```bash
cd your-project && agent-bus up
```

The lead (Claude unless you chose [another lead](#choosing-the-lead)) opens full width in the `lead` window. Workers start in a background `workers` window, tiled together, so delegation keeps your view on the lead. Press F2 to toggle between the windows, or run `agent-bus view` from another terminal. Type a request into the lead pane:

> Add CRUD API routes for the orders table (Next.js route handlers + Prisma), with validation and tests. Split it between 2 workers.

To try a sample project, run this from the agent-bus source folder:

```bash
bash scripts/demo.sh
```

The demo checks prerequisites, builds agent-bus with Cargo, creates a sample Rust crate in `~/agent-bus-demo` and opens the tmux session there. The sample has two modules, unit tests and no dependencies. The demo starts with `--check "cargo test"` and 2 workers, and prints a request to paste into the lead pane. The agents only work inside that folder.

```bash
bash scripts/demo.sh --reset          # start again from a fresh sample repo
bash scripts/demo.sh ~/elsewhere      # put the sample repo somewhere else
bash scripts/demo.sh --safe           # other flags go to agent-bus up
```

If `claude` is a shell alias or function, the script looks for the real binary. Set `AGENT_BUS_CLAUDE_BIN=/path/to/claude` if it picks the wrong one.

### Choosing the lead

Claude Code is the default lead. Codex CLI or Gemini CLI can lead instead:

```bash
agent-bus up --lead codex
AGENT_BUS_LEAD=gemini agent-bus run "Add a --json flag to status"
```

The lead is chosen by `--lead claude|codex|gemini` (on `up` and `run`), then `AGENT_BUS_LEAD`, then `lead` under `[session]` in [`agent-bus.toml`](#project-file), then `claude`. Every lead gets the lead prompt, the lead MCP tools and the `[agent-bus]` wake-up notices:

- **Codex lead:** the lead prompt is passed as `-c developer_instructions=...`, so use a Codex that knows that key (verified with codex-cli 0.166). The bus MCP server gets a 1800-second tool timeout, and Codex's `notify` ends each lead turn. Codex has no turn-start hook here, so the lead counts as busy from its first bus tool call in a turn.
- **Gemini lead:** Gemini has no system-prompt flag, so the lead prompt opens its first `-i` prompt; interactive `up` asks it to reply that it is ready. The rules can fade after Gemini compresses a long history. Gemini holds what you type until its turn ends, and the lead keeps calling `wait_for_tasks` while workers are busy: **press Esc to cancel the running `wait_for_tasks`, then type**.

Extra lead flags go in `AGENT_BUS_LEAD_ARGS`, for any lead kind. Worker arguments (`AGENT_BUS_CODEX_ARGS`, `agents.<kind>.args`) never apply to the lead. To change the lead of a session, close it with `agent-bus down` and start again, or use `agent-bus run --resume --lead KIND`; a running lead cannot be switched.

## Unattended runs

Use `agent-bus run "<goal>"` for a goal the lead can pursue without further user input, or `agent-bus run --spec FILE` to read the goal from a file. It starts a session like `up`, accepts all `up` options, and gives the lead the goal as its first prompt. The lead works without asking the user questions, records assumptions, and ends the run with the `finish_run` MCP tool.

```bash
agent-bus run --pr --check "cargo test" "Add a --json flag to status"
agent-bus run --spec SPEC.md
```

With `--pr`, start with a clean working tree, a git remote and the `gh` CLI available. The run creates `agent-bus/run-<UTC timestamp>` from the current branch, and approved tasks merge into that new branch. When `finish_run` reports `succeeded`, it pushes the branch and opens one pull request. Without `--pr`, approved tasks merge into the current branch as with `up`.

Follow the workers or read progress from another terminal:

```bash
agent-bus view
agent-bus status --progress
```

The goal is saved in `.agent-bus/run/goal.md`. `.agent-bus/run/progress.md` is regenerated after every lead turn. `finish_run` takes `status` (`succeeded`, `failed` or `needs_human`) and `summary`, refuses `succeeded` while tasks are open, and writes `.agent-bus/run/report.md`. The bus database keeps `run_status` as `running` until the run ends with one of those three outcomes.

If the lead closes or crashes, `agent-bus run --resume` restarts the lead of the last run with its saved goal and progress. The original start time, budget and lead kind are kept; `--lead` or `AGENT_BUS_LEAD` overrides the kind.

`--run-budget-min N` or `AGENT_BUS_RUN_BUDGET_MIN` sets the run budget in minutes (default `240`; `0` disables it). Once the run exceeds the budget, `wait_for_tasks` tells the lead once to wrap up with `needs_human`. See the [harness roadmap](docs/harness-roadmap.md) for the Phase 1 design and later phases.

## Commands

Run these from your project's git repository:

| Command | Purpose |
|---|---|
| `agent-bus up` | Open the tmux session, or reattach to an existing one |
| `agent-bus run "<goal>"` / `agent-bus run --spec FILE` | Start an unattended run with a goal or spec file |
| `agent-bus run --resume` | Restart the lead of the last run with its goal and progress |
| `agent-bus status` | Show agents and tasks; use from another terminal |
| `agent-bus status --progress` | Print `.agent-bus/run/progress.md` |
| `agent-bus status --reviews [N]` | Show the last N review decisions from `.agent-bus/logs/reviews.jsonl` |
| `agent-bus status --line` | Print compact worker states and task numbers for the tmux status bar |
| `agent-bus view [lead\|workers]` | Select and attach to a window; defaults to `workers` |
| `agent-bus config check` | Validate the repository-root `agent-bus.toml` and print its configured values; no session or database changes |
| `agent-bus down` | Close the session; remove clean, merged worker worktrees without open tasks and print why others were kept |
| `agent-bus down --keep-worktrees` | Close the session and keep all worker worktrees and build caches |
| `agent-bus down --remove-worktrees` | Close the session and remove worker worktrees and merged branches |
| `agent-bus --version` | Print the version |

### Options for `up`

| Option | Default | Purpose |
|---|---|---|
| `--lead claude\|codex\|gemini` | `AGENT_BUS_LEAD`, or `claude` | The CLI that runs the lead; see [Choosing the lead](#choosing-the-lead) |
| `--max-workers N` | `3` | Maximum number of workers |
| `--max-rounds N` | `3` | Maximum review rounds for requested changes |
| `--task-budget-min N` | `AGENT_BUS_TASK_BUDGET_MIN`, or `60` | Warn the lead once when a task has been open longer than N minutes; `0` disables |
| `--session NAME` | `agents-<repo>` | tmux session name; characters outside letters, digits, `_` and `-` in the repo name become `_` |
| `--no-attach` | Off | Start the session without attaching to it |
| `--layout background\|split` | `AGENT_BUS_LAYOUT`, or `background` | Keep workers in a background window, or put their panes on the right of the lead |
| `--safe` | Off, unless `AGENT_BUS_SAFE_MODE=1` | Keep the lead's permission prompts and use safer worker modes; see [Permissions](#permissions) |
| `--check CMD` | `AGENT_BUS_CHECK_CMD`, or none | Self-check before `report_done` and required check before merging |

The `--check` command runs with `bash -c` in the worker's worktree, before `report_done` and again at `approve_task`. A worktree is a fresh checkout: it has no `node_modules`, build output or other ignored files. Install what the check needs in the command itself, for example `--check "npm ci && npm test"`. A failing self-check refuses `report_done`, so the worker fixes it before review. Its timeout is the smaller of `AGENT_BUS_CHECK_TIMEOUT_SEC` and 270 seconds; a timeout allows reporting, and approval runs the check again. When the approval check fails, `approve_task` commits nothing and gives the lead the end of the output (about 4,000 characters), which it sends back to the worker.

`run` accepts every `up` option above, plus:

| Option | Default | Purpose |
|---|---|---|
| `--spec FILE` | None | Read the goal from a file instead of a positional goal |
| `--resume` | Off | Restart the last run's lead, retaining its start time and budget |
| `--pr` | Off | Require a clean tree, merge into a new run branch, then push and open one pull request on success; requires a git remote and `gh` |
| `--run-budget-min N` | `AGENT_BUS_RUN_BUDGET_MIN`, or `240` | Warn the lead once to finish with `needs_human` after N minutes; `0` disables |

## Examples

Split a feature between two workers and require tests before each merge:

```bash
agent-bus up --max-workers 2 --max-rounds 2 --check "npm ci && npm test"
```

In the lead pane:

> Add order search to the API and the dashboard. Give one worker the API and its tests, and the other the dashboard and its tests.

Keep the lead's permission prompts and sandbox Codex workers:

```bash
agent-bus up --safe
```

Codex workers have no network in this mode. See [Permissions](#permissions) for Claude worker permissions.

Add to a request while a worker is busy by typing into the lead pane:

> Also reject empty order IDs and add a regression test.

The lead sees the addition within about two minutes, when its current `wait_for_tasks` returns (with a Gemini lead, press Esc first; see [Choosing the lead](#choosing-the-lead)). It can amend the running task, include the addition in review feedback, or cancel and re-delegate it.

## How It Works

```text
tmux session agents-<repo>
┌─ window `lead` ─────────────────────┐  ┌─ window `workers` (tiled) ─────────┐
│ lead (claude)                       │  │ codex-1          │ claude-1        │
│ you type requests here              │  │ agent/codex-1    │ agent/claude-1  │
│                                     │  ├──────────────────┴─────────────────┤
│                                     │  │ codex-2  (agent/codex-2)           │
└──────────────────┬──────────────────┘  └──────────────────┬─────────────────┘
                   │ MCP stdio     F2 / agent-bus view      │ MCP stdio
                   └───────────────► agent-bus ◄────────────┘
                              (.agent-bus/bus.db, SQLite)
```

The lead pane is labelled `lead (<kind>)`, e.g. `lead (codex)` with `--lead codex`. With `--layout split`, worker panes sit on the right of the lead in one window instead.

1. **Request.** You type into the lead pane. The lead reads the code, splits the work into independent tasks and calls `delegate_task` with an optional `acceptance` list. Items can be strings or objects `{text, cmd}`; the bus runs each `cmd` during reporting and approval. The lead prompt asks for 3–6 checkable items, including one thing that must NOT happen; workers see them numbered after the brief. For large or unfamiliar goals the lead can first delegate `role: "planner"`: the planner investigates read-only and returns an ordered plan through `report_done`, which the lead accepts with `approve_task` without merging anything. `role: "tester"` asks for independent automated tests: the tester changes tests only and reports production bugs instead of fixing them. See [Independent reviews](#independent-reviews) for both roles.
2. **Delegate.** The worker kind is `agent` (`"codex"`, `"claude"`, `"gemini"` or a [generic agent](#generic-workers) name from `agent-bus.toml`) > the named `worker`'s kind > `roles.<role>` > `roles.implementer` > Codex. `delegate_task` reuses a free worker of that kind (no open task, clean worktree, branch merged) or opens a new pane in the background `workers` window. Names are `codex-N`, `claude-N`, `gemini-N` or `<name>-N`, with worktrees in `.agent-bus/worktrees/<name>` and branches `agent/<name>`. All kinds share `--max-workers`. After a merged approval (or an accepted plan), workers and idle reviewers are stopped and their clean, merged worktrees and branches are removed when they hold no open task. The next delegation reuses the lowest freed name of the same kind. `merge: false` keeps the worktree and branch. Set `session.keep_worktrees = true` or `AGENT_BUS_KEEP_WORKTREES=1` to keep workers and their build caches.
3. **Work.** The worker calls `get_task`, runs tests once on the clean worktree, makes changes and calls `report_done` with required `verification`: commands run and their last output lines. `report_done.outcome` is `completed` (default), `partial` (with `remaining`: what is left and why) or `no_change`. `report_blocked` asks the lead for a decision, with `reason` `question` (default), `environment` or `scope`. The lead sees these stop reasons in its messages, `get_task_diff` and `list_status`. The configured self-check and acceptance commands must pass or time out before review. `amend_task` updates reach busy Codex workers mid-turn. Busy Claude, Gemini and generic workers are never steered; queued notices are delivered when their turn ends. A worker cannot report done before reading task updates.
4. **Wait.** The lead calls `wait_for_tasks`. It returns when a task is done or blocked, a worker sends a message or stops, nothing is left in flight, or after about 110 seconds, so that what you type reaches the lead. A worker that ends a turn without reporting gets two reminders, then the lead gets `worker_stalled`. A busy worker whose pane has not changed for `AGENT_BUS_WORKER_SILENT_SEC` produces `worker_silent`, and an assigned worker that never calls `get_task` produces `worker_not_started`. The lead inspects a worker with `peek_worker` and relaunches it with `restart_worker`, which keeps its worktree, branch, task and uncommitted changes, in the same pane when it still exists.
5. **Review.** The lead calls `get_task_diff`, which repeats the acceptance criteria and the stop reason, and warns `Overlap with task #N (<worker>): <files>` when two open tasks change the same file. The lead checks each criterion against the diff and verification output, reads files and runs tests in the worktree. For a non-trivial diff it calls `request_review` for an [independent read-only review](#independent-reviews) by another worker. It then calls `request_changes` (3 rounds max by default) or `approve_task` with an optional `rationale` naming the criteria checked. Every decision is appended to `.agent-bus/logs/reviews.jsonl`; from review round 2, `request_changes` reminds the lead to add a one-line rule to AGENTS.md / CLAUDE.md when the problem is a pattern.
6. **Check and merge.** `get_task_diff` checks whether the changes still merge cleanly after other tasks have merged. If they conflict, the lead calls `request_changes` with `update_base: true`: the bus moves the worker's changes onto the latest branch, and the worker resolves conflict markers before anything is committed. This uses no review round. On approval, if the branch moved and the change merges cleanly, the bus first moves the worker's changes onto it, so the project check (if configured with `--check`) and acceptance commands run on the result that will be merged; then the changes are committed on the worker branch and merged with `git merge --no-ff` into the branch you started on. The lead then sums up the result for you.

Agents share structured tasks, feedback and messages through the MCP server backed by SQLite. One-line `[agent-bus] ...` notices typed into idle panes wake them up; task updates can also reach busy Codex workers. `wait_for_tasks` warns the lead once when a task exceeds `--task-budget-min`; the lead inspects it with `peek_worker`, then narrows it with `amend_task` or cancels it with `cancel_task`. See [docs/architecture.md](docs/architecture.md) for details.

### Independent reviews

`delegate_task` also accepts `role: "planner"` or `role: "tester"` (default: `implementer`). Kind selection is `agent` > named worker's kind > `roles.<role>` > `roles.implementer` > Codex. Use planners for large or unfamiliar goals, including run mode, and testers for independent coverage, ideally from a different agent kind.

Planner tasks investigate a detached snapshot of the main branch without editing files and return an ordered plan in `report_done.summary`. Acceptance criteria must be text only; bus checks are skipped. `get_task_diff` shows the plan with no patch or merge check. `request_changes` revises the plan at the same snapshot (`update_base` is refused); `approve_task` accepts it without checking, committing or merging, and restores the worker's branch. `request_review` is refused. Reporting edits discards them and refuses completion; cancelling or stopping a planner also restores its worktree. Ignored build output is allowed.

Tester tasks write or extend automated tests and follow the usual check, independent review and merge lifecycle. They must not change production code. If a test exposes a production bug, leave it out or skip it using the project's convention, and describe the bug precisely in the report.

For a non-trivial diff, the lead can call `request_review` on a `done` implementation task. `task_id` is required; optional `focus` supplies review guidance, `agent` selects `codex`, `claude`, `gemini` or a generic agent name, and `worker` names an existing reviewer. Kind selection is `agent` > the named worker's kind > `roles.reviewer` in `agent-bus.toml` > Claude for Codex, Gemini and generic implementations or Codex for Claude implementations. When both `agent` and `worker` are supplied, they must agree. The implementer is never its own reviewer; only one review per implementation task may be open, and reviewers share the worker limit.

```json
{"task_id": 12, "focus": "Check cancellation and concurrent updates."}
```

The reviewer gets a separate worktree detached at an exact snapshot commit, whose parent is the task's base commit. The implementer's files and index stay untouched. Reviewers inspect `git diff HEAD^` and run checks without changing files. At `report_review`, the bus compares the worktree with the snapshot: edits to tracked or untracked files cause refusal and are discarded; ignored build output is kept.

`report_review` takes `verdict` (`approve` or `request_changes`), `summary`, `findings` and `verification`. Each finding has `severity` (`blocking`, `should_fix` or `nit`) and `issue`, with optional `file`, `line` and `scenario`. It reports the worker's current review task, which ends as `reviewed`; the result is logged to `.agent-bus/logs/reviews.jsonl` and the reviewer returns to its branch at the main repo's HEAD.

`wait_for_tasks` returns on completion. `get_task_diff` on the implementation task shows the latest open review and latest completed findings, flags an older snapshot, and ignores cancelled reviews. The lead verifies each finding and makes the final decision with `request_changes` or `approve_task` on the implementation task. Review tasks reject those tools, `amend_task` and `report_done`; answer a blocked reviewer with `send_message` and its `task_id`, or use `cancel_task`. Cancellation and `stop_worker` also restore the reviewer's worktree.

## Permissions

Agents run unattended, and an approval prompt in a pane nobody watches would stall the team. By default, **neither agent asks for permission**:

- Claude lead and workers: `--dangerously-skip-permissions`
- Gemini lead and workers: `--yolo`
- Codex lead and workers: `--dangerously-bypass-approvals-and-sandbox` (no approvals, **no sandbox**, network allowed)

Only run this on a machine and a repository you are willing to let the agents change.

- The first time, Claude shows a warning dialog in the lead pane. Accept it once; Claude remembers it.
- Claude refuses this mode when run as root or with `sudo`.
- With `up` or `run` without `--pr`, approved work is merged into your local branch for you to review before pushing. A successful `run --pr` pushes its run branch and opens a pull request.

`agent-bus up --safe` (or `AGENT_BUS_SAFE_MODE=1`) brings back the lead's permission prompts: a Claude lead runs without the bypass flag, a Codex lead uses `-s workspace-write -a on-request` (sandboxed, asks you in the lead pane), and a Gemini lead uses Gemini's normal prompts. Bus tools stay approved for every lead. Claude workers use `--permission-mode acceptEdits`, which permits edits but can still prompt for other actions. Codex uses `-s workspace-write -a never`: writes only inside its worktree, no network, never asks. Gemini workers use `--approval-mode auto_edit`. Claude and Gemini workers do not use the Codex sandbox. [Generic workers](#generic-workers) run their `command` verbatim in both modes; safe mode only warns on stderr when it contains a known bypass flag. The same warning covers `AGENT_BUS_LEAD_ARGS`.

## Configuration

Environment variables read by `agent-bus up` and `agent-bus run` (run budget applies only to `run`):

| Variable | Default | Notes |
|---|---|---|
| `AGENT_BUS_KEEP_WORKTREES` | `0` | `1` keeps worker worktrees and build caches after approval and shutdown |
| `AGENT_BUS_SAFE_MODE` | `0` | `1` is the same as `up --safe` (see [Permissions](#permissions)) |
| `AGENT_BUS_MAX_WORKERS` / `AGENT_BUS_MAX_ROUNDS` | `3` / `3` | Same as `--max-workers` / `--max-rounds`; positive integers |
| `AGENT_BUS_LEAD` | `claude` | Same as `--lead claude\|codex\|gemini`: the CLI that runs the lead |
| `AGENT_BUS_LEAD_ARGS` | (empty) | Extra lead flags for any lead kind, added after the lead's permission default |
| `AGENT_BUS_LAYOUT` | `background` | Same as `up --layout background\|split`; sessions created by older versions keep `split` |
| `AGENT_BUS_CODEX_ARGS` | `--dangerously-bypass-approvals-and-sandbox` (`-s workspace-write -a never` with `--safe`) | Replaces the default Codex flags. Never combine the bypass flag with `-a`: Codex exits with an error. Add e.g. `-m <model>` |
| `AGENT_BUS_CLAUDE_ARGS` | (empty) | Extra flags for a Claude lead only, e.g. `--model opus`. `--dangerously-skip-permissions` is added unless `--safe`; these extras are not used for workers or other lead kinds |
| `AGENT_BUS_CODEX_BIN` / `AGENT_BUS_CLAUDE_BIN` / `AGENT_BUS_GEMINI_BIN` | `codex` / `claude` / `gemini` | Worker executables; each also runs the lead of that kind |
| `AGENT_BUS_CODEX_TRUST` | `1` | Mark worker worktrees as trusted so Codex does not prompt at startup |
| `AGENT_BUS_CODEX_STEER` | `1` | Type task updates, cancellations and lead messages into busy Codex workers' panes at once. `0` holds them until turn end; busy Claude, Gemini and generic workers always wait for their turn end |
| `AGENT_BUS_ENTER_DELAY_MS` | `700` | Pause before Enter when typing into a pane. Raise it if a TUI swallows the Enter |
| `AGENT_BUS_CHECK_CMD` | (none) | Same as `up --check`: self-check before `report_done` and required check before `approve_task` merges |
| `AGENT_BUS_TASK_BUDGET_MIN` | `60` | Same as `up --task-budget-min N`: warn once per task after N minutes open; `0` disables |
| `AGENT_BUS_RUN_BUDGET_MIN` | `240` | Same as `run --run-budget-min N`: warn once per run to finish with `needs_human` after N minutes; `0` disables |
| `AGENT_BUS_STARTUP_STALL_SEC` | `90` | Warn once per launch when an assigned worker has not called `get_task`; `0` disables |
| `AGENT_BUS_WORKER_SILENT_SEC` | `600` | Warn when a busy worker's pane has not changed for this long, mark it idle and type the notices held for it; `0` disables |
| `AGENT_BUS_CHECK_TIMEOUT_SEC` | `600` | Approval check timeout in seconds; `report_done` uses the smaller of this and 270 seconds and allows reporting on timeout |

agent-bus **never edits your config files**. Configuration is supplied at launch:

- Gemini: generated `run/<name>-settings.json` via `GEMINI_CLI_SYSTEM_SETTINGS_PATH`, with trusted bus MCP (`mcpServers.agent-bus.trust = true`) and BeforeAgent/AfterAgent hooks; worker rules are included in the initial prompt. Hooks are enabled and folder trust is disabled in this generated file. No user settings or worktree files are written. AfterAgent marks the worker idle and types queued notices; Gemini submits them as a fresh turn once its response finishes. Gemini launches reject bus, CLI and worktree paths containing `$`, which Gemini expands in settings.
- Claude: `--mcp-config`, `--settings` (hooks and the `mcp__agent-bus` permission), `--append-system-prompt`.
- Codex: `-c mcp_servers.agent_bus.*`, `-c notify=...`; a Codex lead also gets `-c developer_instructions=...`.
- Gemini lead: generated `run/lead-settings.json` via `GEMINI_CLI_SYSTEM_SETTINGS_PATH`, with the bus MCP server trusted and BeforeAgent/AfterAgent lead hooks; only the selected lead's files are written.
- Generic workers: the optional `mcp_config` table is written as JSON to `run/<name>-mcp.json` and handed over through `env` or `command` placeholders; worker rules are part of the initial prompt unless `{rules}` is passed separately.

The `.agent-bus/` folder is added to `.git/info/exclude`, so it never ends up in a commit.

### Project file

`agent-bus up` and `agent-bus run` load `agent-bus.toml` from the git repository root, including when invoked from a subdirectory. Copy [agent-bus.example.toml](agent-bus.example.toml) there to share settings with your team. Every key is optional. Settings follow **CLI flag > environment variable > project file > built-in default** wherever those overrides exist. A loaded file prints `Using agent-bus.toml.`; invalid values abort before starting new agents. Attaching to an already running session skips file/settings validation.

| Project key | CLI override | Environment override | Default |
|---|---|---|---|
| `session.max_workers` | `--max-workers` | `AGENT_BUS_MAX_WORKERS` | `3` |
| `session.max_rounds` | `--max-rounds` | `AGENT_BUS_MAX_ROUNDS` | `3` |
| `session.check` | `--check` | `AGENT_BUS_CHECK_CMD` | Empty (no project check) |
| `session.task_budget_min` | `--task-budget-min` | `AGENT_BUS_TASK_BUDGET_MIN` | `60` |
| `session.run_budget_min` | `run --run-budget-min` | `AGENT_BUS_RUN_BUDGET_MIN` | `240`, applies to new runs |
| `session.lead` | `--lead` | `AGENT_BUS_LEAD` | `claude`; one of `claude`, `codex`, `gemini` |
| `session.layout` | `--layout` | `AGENT_BUS_LAYOUT` | `background` |
| `session.keep_worktrees` | — | `AGENT_BUS_KEEP_WORKTREES` | `false` |
| `session.safe` | `--safe` | `AGENT_BUS_SAFE_MODE` | `false` |
| `agents.codex.bin` | — | `AGENT_BUS_CODEX_BIN` | `codex` |
| `agents.codex.args` | — | `AGENT_BUS_CODEX_ARGS` | Permission flags described above |
| `agents.claude.bin` | — | `AGENT_BUS_CLAUDE_BIN` | `claude`, for a Claude lead and Claude workers |
| `agents.gemini.bin` | — | `AGENT_BUS_GEMINI_BIN` | `gemini`, checked only when launched or selected as the lead |
| `agents.gemini.args` | — | — | `--yolo`, or `--approval-mode auto_edit` in safe mode |
| `agents.claude.args` | — | — | `--dangerously-skip-permissions`, or `--permission-mode acceptEdits` in safe mode; workers only |
| `agents.<name>` with `adapter = "generic"` | — | — | None; see [Generic workers](#generic-workers) |
| `roles.implementer` | — | — | `codex`; sets `delegate_task`'s default worker kind when `agent` and `worker` are omitted |
| `roles.planner` / `roles.tester` | — | — | Unset; falls back to `roles.implementer`, then Codex |
| `roles.reviewer` | — | — | Unset; default kind for `request_review` when `agent` and `worker` are omitted; falls back to Claude for Codex, Gemini and generic implementations or Codex for Claude implementations |

`session.keep_worktrees` defaults to `false`. A set `AGENT_BUS_KEEP_WORKTREES` overrides the file: only `1` enables it. `down --remove-worktrees` overrides this setting; `down --keep-worktrees` keeps all worktrees.

`--safe` always enables safe mode. Otherwise, a set `AGENT_BUS_SAFE_MODE` enables it only when its value is `1`; `0` or an empty value overrides `safe = true` in the file. Explicit Codex, Claude or Gemini worker arguments replace their defaults, including permission flags. The example file leaves argument overrides commented out; safe mode warns on stderr if resolved worker arguments still contain bypass flags. `agents.<kind>.args` never apply to the lead, and the file has no lead arguments; use `AGENT_BUS_LEAD_ARGS`.

Worker/review limits must be positive integers; time budgets are non-negative integers (`0` disables), layout is `background` or `split`, and roles name `codex`, `claude`, `gemini` or a generic agent defined in the same file. Unknown keys and invalid types or values produce an error naming the file and key. `agent-bus config check` validates and prints explicit settings without starting agents or modifying the bus database; it prints `No agent-bus.toml found.` when absent.

Each new session writes resolved values, including empty defaults for removed planner/tester/reviewer roles and defaults for worker-argument keys, so old overrides do not linger in `bus.db`. `run --resume` keeps its original budget/start time and the existing saved limits, session name, check, layout, task budget, lead kind and permission-mode restoration through CLI arguments, with the same override rules as before. Binaries, worker arguments and roles are resolved again from environment > file > defaults, exactly as for a new session.

### Generic workers

A generic worker adds another agent CLI from `agent-bus.toml` alone. The CLI qualifies only if it supports MCP tools and runs interactively in a terminal. Codex, Claude and Gemini stay built-in. This example is illustrative; check the CLI's own docs for its MCP configuration format and its initial-prompt flag:

```toml
[agents.opencode]
adapter = "generic"
command = ["opencode", "--prompt", "{prompt}"]
env = { OPENCODE_CONFIG = "{mcp_config}" }
turn_end = "idle"
idle_after_sec = 30

[agents.opencode.mcp_config]
mcp.agent-bus = { type = "local", command = ["{cli}", "mcp"], environment = { AGENT_NAME = "{agent}", AGENT_BUS_DIR = "{bus_dir}" } }
```

| Key | Meaning |
|---|---|
| `adapter` | Must be `"generic"`. Built-in sections refuse it and every key below. |
| `command` | Required argv; `command[0]` is the executable. Each element is one argument, shell-quoted by the bus. `{prompt}` must appear exactly once. |
| `env` | Optional variables exported before launch. Keys match `[A-Z_][A-Z0-9_]*`; `AGENT_NAME` and `AGENT_BUS_DIR` are reserved. |
| `mcp_config` | Optional table, written as JSON to `.agent-bus/run/<worker>-mcp.json` at each launch. |
| `turn_end` | `idle` (default) or `hook`. |
| `idle_after_sec` | Idle mode only: seconds of unchanged pane that end a busy turn, `1` to `3600`, default `30`. |

Placeholders are replaced in `command` elements, `env` values and the keys and string values of `mcp_config`:

| Placeholder | Value |
|---|---|
| `{cli}` | Absolute path of the `agent-bus` binary |
| `{agent}` | Worker name, e.g. `opencode-1` |
| `{bus_dir}` / `{worktree}` | The `.agent-bus` directory / the worker's worktree |
| `{mcp_config}` | Path of the generated JSON file; requires `mcp_config` |
| `{prompt}` | Worker start prompt, preceded by the worker rules unless `{rules}` is also used |
| `{rules}` | Worker rules alone, e.g. for a system-prompt flag |
| `{hook_stop}` / `{hook_busy}` | Shell commands running `agent-bus hook worker-stop` / `worker-busy` for this worker |

Section names match `[a-z][a-z0-9_]*` (32 characters at most; `lead` and `bus` are reserved). Generic sections refuse `bin` and `args`, and unknown `{placeholders}` are errors. Workers are named `<name>-N` and can be selected with `delegate_task.agent`, `request_review.agent` and `roles.*`. There are no CLI or environment overrides; definitions are read again by every `up` and `run --resume`. The run script exports `AGENT_NAME`, and launches refuse bus, CLI and worktree paths containing `$`. If a later session drops a definition, its existing workers cannot be relaunched or selected by name until the section is restored.

Turn end:

- `turn_end = "hook"`: the CLI runs `{hook_stop}` (`agent-bus hook worker-stop`) when a turn ends, and optionally `{hook_busy}` when one starts. Both take `--agent NAME`, defaulting to `AGENT_NAME`, so a hook in the CLI's own config can call them too. `worker-stop --output-field FIELD` reads JSON from stdin and records that field as the turn's output; without it stdin is not read. The hooks print nothing and always exit 0, logging errors to `.agent-bus/logs/hooks.log`. The usual `AGENT_BUS_WORKER_SILENT_SEC` safety net still applies.
- `turn_end = "idle"`: while the lead is in `wait_for_tasks`, a busy worker whose pane has not changed for `idle_after_sec` is treated as having ended its turn. It is marked idle, gets the usual reminders when it has not reported, and receives its held notices. `cancel_task` marks such a worker idle at once so the cancellation is typed immediately. A CLI that shows no activity while working can be marked idle too early; raise `idle_after_sec` or use hook mode.

## MCP tools

| Lead (Claude, Codex or Gemini) | Worker (Codex, Claude, Gemini or generic) | Both |
|---|---|---|
| `delegate_task`, `wait_for_tasks`, `get_task_diff`, `request_review`, `request_changes`, `approve_task`, `amend_task`, `cancel_task`, `peek_worker`, `restart_worker`, `stop_worker`, `finish_run` | `get_task`, `report_done`, `report_review`, `report_blocked` | `send_message`, `read_inbox`, `list_status` |

`report_done.outcome` is `completed` (default), `partial` (requires `remaining` explaining what is unfinished and why, at least 10 characters), or `no_change` (already satisfied / not reproducible, with no file changes from the task base; refused for planners). `report_blocked.reason` is `question` (default), `environment` (a tool/dependency/permission/network failure the worker cannot fix), or `scope` (work outside the brief or a contradiction with the code). Stop reasons appear in task messages, diffs, status/progress and run reports; approving a partial outcome includes a reminder of the remaining work.

`delegate_task` accepts `agent: "codex"`, `agent: "claude"`, `agent: "gemini"` or a generic agent name. If `worker` names an existing worker and `agent` is omitted, that worker's kind is used; if both are provided, they must match. When neither is supplied, `roles.implementer` sets the default worker kind (Codex when unset). `roles.reviewer` sets the default kind for `request_review` when `agent` and `worker` are omitted. All kinds share the worker limit: if idle workers of another kind occupy all slots, the response includes `worker slots are used`; stop one with `stop_worker` or delegate to its kind.

An `acceptance` list can mix plain text and commands:

```json
{"agent": "claude", "title": "Fix order search", "brief": "Fix order search and add a regression test.", "acceptance": ["No unrelated files change", {"text": "Tests pass", "cmd": "cargo test"}]}
```

Commands run sequentially with `bash -c` in the worker's worktree at `report_done` and again at `approve_task`, even without a project check. Each acceptance run has one total timeout of min(`AGENT_BUS_CHECK_TIMEOUT_SEC`, 270 seconds), separate from the project check. A failed command refuses reporting or approval; a timeout allows reporting but refuses approval. Successful runs report counts such as `Acceptance commands: 1/1 passed.` Set `approve_task`'s `skip_check` only for failures unrelated to the task: it skips both the project check and acceptance commands. Text-only criteria remain for the lead to review; `cmd` is optional on objects.

`restart_worker` relaunches a stopped or stuck worker in its existing pane (or replaces a missing pane), keeping its kind, task, branch, worktree and uncommitted changes. Optional `codex_args` updates the session arguments for later Codex launches; `""` clears them. Automatic delegation also revives stopped workers of the requested kind with no open task and either a clean, merged worktree or a removed worktree and branch. Removed worktrees and branches are recreated from `HEAD` under the same name.

## Limitations

- **Tested end to end with real tmux, git and MCP**, but with Claude and Codex replaced by fake agents (`cargo test --test e2e -- --nocapture`). The `-c` overrides have been parsed successfully by a real Codex. On your first run with real agents, check that the `[agent-bus] ...` line typed into a TUI is submitted; if not, raise `AGENT_BUS_ENTER_DELAY_MS`.
- If you are typing into a worker pane at the moment the bus types a notice, the two texts get mixed. Type into the lead pane, not into workers. Notices can reach a worker at any time, not only between turns.
- Mid-turn updates rely on Codex's TUI: Enter while it works adds the text to the running turn (Codex 0.166 does this by default). An older Codex that queues the text instead still gets it, at the end of the turn.
- `-c notify=...` overrides the `notify` in your `~/.codex/config.toml`, **only for agent-bus Codex workers and a Codex lead**.
- Whether Esc cancels a running `wait_for_tasks` in a Codex or Gemini lead is not verified; a wait dropped without cancellation can consume its events, but task state survives and `list_status` still shows it.
- Claude workers can show a folder-trust or bypass-confirmation prompt in a new worktree. The startup-stall notice reports that a worker has not started and includes a pane tail, but cannot answer the prompt; a person must handle it in that pane.
- With `--safe`, Codex workers have no network (`workspace-write` sandbox). Commands that need the network fail and Codex sees the error; they do not hang. Claude workers use `acceptEdits`, not this sandbox.
- Conflicts are detected before approval (needs git ≥ 2.38) and sent back to the worker. If a merge still fails (e.g. you committed to the branch in the meantime), the bus runs `merge --abort` and tells the lead. The lead refuses to merge while your main repo is on a different branch than the one `agent-bus up` started on.
- At approval the project check and acceptance commands run on the worker's changes on top of the latest branch (needs git ≥ 2.38; with an older git they run on the commit the task started from). A failure there leaves the worktree on the new base, and nothing is committed or merged. `report_done` still checks the task on the commit it started from.
- A worker whose turn ends without its hook firing (interrupted, an API error, a usage limit) stays busy for the bus. The lead is told when its pane has not changed for `AGENT_BUS_WORKER_SILENT_SEC`, but only while the lead is in `wait_for_tasks`.
- If a worker dies mid-task, the lead is told once and can `cancel_task` (which discards that worker's uncommitted changes) and delegate again.
- One task per worker at a time; 3 workers max by default.

## Tips

- Type requests and follow-ups into the lead pane. Bus notices can arrive in worker panes at any time and mix with text you type there.
- Use `--check` to require your project's checks before a merge. Include dependency installation in the command when needed.
- Commit or stash local edits before starting: workers begin from the last commit and do not see uncommitted changes.
- Press F2 to toggle `lead` / `workers`, or use `agent-bus view lead` / `agent-bus view workers`. If F2 already has your own binding, agent-bus leaves it alone. The status bar shows each worker's state and task number.
- In `workers`, click a pane to focus it; the tmux mouse is enabled. Use `Ctrl-b z` to zoom that worker in or out. With `--layout split`, click and zoom worker panes beside the lead.
- Use `Ctrl-b d` to detach while agents keep running. Run `agent-bus up` again to reattach.
- Raise `AGENT_BUS_ENTER_DELAY_MS` if a TUI swallows the Enter after a bus notice.
- Review the merged changes on your local branch before pushing.

## Contributing

Issues and pull requests are welcome. See [CONTRIBUTING.md](CONTRIBUTING.md) for the dev setup and test workflow, and [SECURITY.md](SECURITY.md) to report a vulnerability.

## License

[MIT](LICENSE)
