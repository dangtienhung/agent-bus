# Harness roadmap

agent-bus today is an orchestration harness that a person drives: a lead in an interactive session
(Claude Code by default, or Codex CLI or Gemini CLI) delegates to Codex, Claude or Gemini workers, reviews
their diffs and merges them. The goal of this roadmap is a harness that owns the whole loop: it takes a goal,
plans tasks with checkable acceptance criteria, runs workers in parallel, makes them prove their work,
reviews independently, merges behind a gate, and calls a person only when a decision is needed or a budget
runs out.

```
goal / issue / SPEC.md
  → plan (tasks with checkable acceptance criteria)
  → delegate in parallel (workers in their own worktrees)
  → workers verify (project check + evidence)        ← done in 0.2.0
  → independent read-only review                     ← done in Unreleased
  → merge gate (merge locally, or one pull request per run)
  → lessons, decision log, cost                       ← decision log done in 0.2.0
  → stop: all criteria met | budget exhausted | a person is needed
```

Positioning: an open, local, git-native and verifiable harness for teams of coding agents from more
than one vendor.

## Phase 1: unattended runs

Phase 1 items are implemented in Unreleased.

A run is one goal pursued until it is done, fails, or needs a person. Nobody has to sit in the lead pane.

- `agent-bus run "<goal>"` or `agent-bus run --spec SPEC.md` starts a session like `up` and gives the lead
  the goal as its first prompt. The lead prompt gains a run-mode section: do not wait for the user,
  decide with sensible defaults, record assumptions, and end with `finish_run`.
- Run state lives in the `meta` table: `run_goal`, `run_status` (`running` | `succeeded` | `failed` |
  `needs_human`), `run_started_at`, `run_budget_min`, `run_mode` (`merge` | `pr`), `run_base_branch`.
  The goal is also written to `.agent-bus/run/goal.md`.
- Stop conditions: the lead calls `finish_run` with a status and summary. `succeeded` is refused while
  tasks are still open. A run budget (`--run-budget-min`, default 240, 0 disables) makes
  `wait_for_tasks` tell the lead once that the run is over budget, so it wraps up with `needs_human`.
- PR mode (`--pr`): the run works on a new branch `agent-bus/run-<timestamp>` created from the current
  branch; tasks merge into it; `finish_run` pushes it and opens one pull request with the run report.
  Nothing lands on the original branch without review.
- Report: `finish_run` writes `.agent-bus/run/report.md` (goal, status, summary, tasks with status and
  review rounds, review decisions).
- Progress: `.agent-bus/run/progress.md` is regenerated from the database after every lead turn, and
  `agent-bus run --resume` restarts the lead with the goal and the progress file, so a crashed or closed
  lead continues where it stopped. `agent-bus status --progress` prints it.

## Phase 2: roles and agent adapters

### Implemented in Unreleased

- `core/adapters.rs` supports Codex, Claude Code and Gemini CLI workers. `delegate_task` accepts `agent`
  (`codex`, `claude` or `gemini`, defaulting to `roles.implementer` or Codex when unset), with per-kind names `codex-N` / `claude-N` / `gemini-N` and a shared worker
  limit. `restart_worker` keeps the kind. Claude launches use `claude_bin` and `claude_worker_args`;
  busy Claude and Gemini workers are never steered and receive queued notices through their turn-end hook. Gemini launches use `gemini_bin`, `gemini_worker_args` and a generated system-settings file for MCP and BeforeAgent/AfterAgent hooks.
- `delegate_task.role` supports implementer, planner and tester, configured with `roles.planner` /
  `roles.tester` and implementer fallback. Planners investigate read-only snapshots and return plans through
  `report_done`; approval accepts without merging. Testers write tests only and follow the normal merge lifecycle.
- Acceptance criteria can mix strings and `{text, cmd}` objects. Commands run in the worker's
  worktree at reporting and approval; `skip_check` at approval skips them along with the project check.
- `up` and `run` load `agent-bus.toml` from the git root with CLI > environment > file > default
  precedence. Session limits, checks, budgets, layout, permissions and agent binaries/worker arguments
  configure new sessions. `roles.implementer` sets `delegate_task`'s default worker kind;
  `roles.reviewer` selects review workers when `agent` and `worker` are omitted. Removed overrides
  reset to defaults. Resume retains its existing session-flag restoration and run budget/start time; binaries, worker arguments and roles
  resolve afresh from environment > file > default. `agent-bus config check`
  validates and prints explicit settings without starting agents or modifying the bus database.
- `request_review` launches a real read-only reviewer on an exact detached snapshot, using
  `agent` > named worker's kind > `roles.reviewer` > Claude for Codex/Gemini implementations or Codex for Claude implementations.
  `report_review` stores structured findings, logs verdict/counts and restores the reviewer's branch.
  `get_task_diff` shows the latest open/completed reviews and stale-snapshot notes; the lead verifies
  findings and makes the final decision on the implementation task.
- A generic worker adapter adds an MCP-capable interactive CLI from `agent-bus.toml` without Rust code:
  `[agents.<name>]` with `adapter = "generic"`, a `command` argv, optional `env` and an optional
  `mcp_config` table written as JSON to `run/<worker>-mcp.json`, with `{cli}`, `{agent}`, `{bus_dir}`,
  `{worktree}`, `{mcp_config}`, `{prompt}`, `{rules}`, `{hook_stop}` and `{hook_busy}` placeholders.
  Turn end comes from `agent-bus hook worker-stop` (`turn_end = "hook"`) or from a pane unchanged for
  `idle_after_sec` (`turn_end = "idle"`, the default). Generic workers are named `<name>-N`, accepted by
  `delegate_task.agent`, `request_review.agent` and `roles.*`, and never steered. Codex, Claude and Gemini
  stay built-in adapters.
- A lead other than Claude Code: `up --lead codex|claude|gemini` (also `run --lead`, `AGENT_BUS_LEAD`,
  `[session] lead`; default `claude`) launches Codex CLI or Gemini CLI as the lead. A Codex lead gets the
  lead prompt as `developer_instructions`, ends turns through `notify` with `--agent lead` and is marked busy
  by its own lead tool calls; a Gemini lead gets the rules in its first `-i` prompt and BeforeAgent/AfterAgent
  lead hooks. Both share `lead_turn_end` (progress, idle, delivery of queued notices).

## Phase 3: measurement

- An eval set of 20–50 tasks with known answers, run after every harness change: success rate, review
  rounds, tokens, wall time. Harness changes are judged by these numbers.
- Cost per task (tokens, time) in `bus.db`.
- Rules for AGENTS.md proposed from repeated problems in `reviews.jsonl`.

## Phase 4: background operation

- Tasks from GitHub issues with an `agent-bus` label, pull requests as output, CI as the gate.
- Scheduled or event-triggered runs; a dashboard or TUI to follow and replay runs.

## Cautions

- Multi-agent runs cost several times more tokens than one agent. Size the team to the work.
- Measure before adding large features: without evals it is not clear whether the harness improved.
