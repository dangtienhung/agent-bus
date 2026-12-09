# Harness roadmap

agent-bus today is an orchestration harness that a person drives: a Claude Code lead in an interactive
session delegates to Codex workers, reviews their diffs and merges them. The goal of this roadmap is a
harness that owns the whole loop: it takes a goal, plans it into tasks with checkable acceptance criteria,
runs workers in parallel, makes them prove their work, reviews independently, merges behind a gate, and
calls a person only when a decision is needed or a budget runs out.

```
goal / issue / SPEC.md
  → plan (tasks with checkable acceptance criteria)
  → delegate in parallel (workers in their own worktrees)
  → workers verify (project check + evidence)        ← done in 0.2.0
  → independent read-only review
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

- `agent-bus.toml` declares roles (`planner`, `implementer`, `reviewer`, `tester`) and which agent CLI
  fills each one (Codex, Claude, Gemini, ...). `core/workers.rs` becomes an adapter interface instead of
  being Codex-specific.
- The reviewer is a real read-only worker, so the lead no longer grades work alone.
- Acceptance criteria may carry a command (`{ text, cmd }`) that the bus runs itself.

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
