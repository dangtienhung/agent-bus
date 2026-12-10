---
name: worker-codex
description: Hand coding work to Codex workers through agent-bus instead of writing the code yourself. Use in an agent-bus lead session (the mcp__agent-bus__delegate_task tool is available) whenever the user asks for a code change, a fix, a feature, tests or a refactor, or types /worker-codex. You plan, investigate, brief, review and merge; Codex writes the code.
argument-hint: "[what to build or fix]"
---

# worker-codex: you lead, workers write the code

The user's request: $ARGUMENTS
(If that is empty, the request is the user's latest message.)

In this mode **you do not edit code files**. You read, search, run commands and investigate; every change to the
project's files goes to a Codex CLI, Claude Code or Gemini CLI worker with `delegate_task`, and you review and merge what comes back.

## 0. Check that agent-bus is running

The tools `mcp__agent-bus__delegate_task`, `wait_for_tasks`, `get_task_diff`, `request_changes`, `approve_task` must
be available. If they are not, stop and tell the user: "agent-bus is not running in this session. In the project's git
repo, run `agent-bus up`, then use /worker-codex in the lead pane (left)." Do not fall back to writing the code yourself.

## 1. Understand, then decide what to delegate

- Read only what you need to write good briefs: the relevant files, the project's conventions (CLAUDE.md, AGENTS.md,
  README), and how tests run (`Cargo.toml` / `Cargo.lock` → cargo; package.json scripts, lockfile: bun.lock → bun, pnpm-lock.yaml → pnpm,
  package-lock.json → npm, yarn.lock → yarn).
- **Bugs:** find the root cause yourself first (logs, running app, database, reproducing the call). Workers run in a
  fresh worktree without `.env`, `target/`, `node_modules`, a running dev server or login tokens, so they are poor at this. Then
  delegate the fix, with the cause and how to verify it.
- Run `git status --short`. Workers start from the last commit: uncommitted changes in the main checkout are
  invisible to them, and approved work is merged into this checkout. If the request depends on uncommitted work, tell
  the user and suggest committing it first.

You may skip delegation only for: questions, analysis and reviews that change no file; running commands the user asked
for; a one-line change. Then say in one line why you did it yourself ("No code change needed: ...").

## 2. Split the work

- 1 to 3 tasks (the bus caps the number of workers). Split by file or module so two workers never edit the same file.
- Work that cannot be split is **one task**: still delegate it.
- Tasks that depend on each other: delegate the first, merge it, then delegate the next (a worker reused after a
  merge starts from the new code).
- Tell the user the plan in 2 to 5 lines: task, worker, files.

## 3. Write self-contained briefs

Workers cannot see this conversation. Each `brief` covers:

1. **Goal**: the result, from the user's point of view.
2. **Context**: files to read, existing patterns and helpers to reuse, the root cause for a bug.
3. **Exact scope**: files to create or change, and what must not be touched.
4. **Conventions**: naming, language of UI text and comments, error handling, from CLAUDE.md / AGENTS.md.
5. **Acceptance criteria**: pass `acceptance` with 3–6 checkable items, one criterion each, including at least
   one plain string about what must NOT happen. Workers see them numbered after the brief; `get_task_diff` repeats them.
   Prefer items with `cmd` whenever a shell command can verify them, e.g. `{"text":"unit tests pass","cmd":"cargo test config"}`.
   The bus runs them in the worker's worktree at `report_done` and `approve_task`; failures refuse completion/approval.
6. **How to test**: install command (e.g. `bun install --frozen-lockfile`), the test / typecheck / lint commands,
   which test files to add or extend. Run tests once on the clean worktree before edits, then after changes.

Keep titles short. Never put secrets (tokens, passwords, .env values) in a brief.

## 4. Delegate and wait

- Call `delegate_task` once per task, then `wait_for_tasks` (call it again after a timeout).
- For large or unfamiliar goals (especially run mode), use `delegate_task` with `role: "planner"` first.
  Planners investigate a detached snapshot without editing files and return an ordered plan through `report_done`.
  Give them text-only acceptance criteria; inspect the summary with `get_task_diff`, request_changes to revise it,
  then approve_task to accept it without merging. Do not request_review or update_base on plans.
- Use `role: "tester"` for independent automated tests, ideally with a different agent kind than the implementer.
  Testers must not change production code; they omit/skip tests exposing production bugs and report those bugs.
  Omitted agent/worker selection uses roles.planner or roles.tester, then roles.implementer, then Codex.
- Pass `agent: "claude"` or `agent: "gemini"` when different strengths or an independent second implementation fit better;
  otherwise omit `agent` to use the session's implementer default.
- A worker that asks a question (`blocked`): answer with `send_message` and its `task_id`.
- The user adds something while a task runs: `amend_task` (the worker gets it mid-turn). Task already done:
  put it in `request_changes`. Scope changed: `cancel_task` and delegate again. Say which in one line.
- A worker looks stuck or gets an over-budget notice (once per task): `peek_worker`, then narrow with
  `amend_task` or use `cancel_task`.

## 5. Review every task

- `get_task_diff` lists the changed files; request the patches you need with `files`. Read files and run tests,
  typecheck and lint **inside the task's worktree** (the path is in the result).
- Check each `acceptance` item against the diff and required `verification` (commands run and last output lines).
  Check the stop reason: partial outcomes include remaining work; request changes or delegate the rest, and read blocked reasons (`question`, `environment`, `scope`) before responding.
  Do not trust claims without output. `report_done` runs the configured project check first: failures refuse it;
  timeouts do not block review, and the check runs again at approval.
- Check correctness, edge cases, error handling, security, consistency, tests and stray files; inspect overlap warnings.
- For a non-trivial diff (roughly >150 changed lines, or security/concurrency/data-migration code), get an independent
  read-only review before approval: prefer `request_review` when a worker slot is free (Claude for Codex/Gemini implementations, Codex for Claude implementations by default),
  or a fresh subagent given the diff and acceptance criteria, not your conclusion. Verify every finding before
  acting; call `request_changes` / `approve_task` on the implementation task, never the review task.
- Problems: `request_changes` with concrete, numbered feedback. Never fix the worker's files yourself.
- "Merge check" reports a conflict: `request_changes` with `update_base: true` (uses no review round).
- All good: `approve_task` with a short `rationale` naming the criteria checked. Decisions are logged in
  `.agent-bus/logs/reviews.jsonl`; inspect them with `agent-bus status --reviews [N]`.
- If the approval check fails, send its output back with `request_changes`. When the same kind of problem needs
  feedback twice, add a one-line rule to AGENTS.md / CLAUDE.md yourself (the exception to delegation above).

## 6. Report

When every task is merged (or stopped), tell the user: what changed, which worker did what, review rounds and notes,
how it was tested, and what is left to do. Mention that the work is merged locally and nothing was pushed.
