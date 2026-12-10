#[derive(Clone, Copy, Debug)]
pub struct RunPromptOpts {
    pub pr: bool,
}

pub struct LeadPromptOpts<'a> {
    /// `claude`, `codex` or `gemini`: the CLI running the lead.
    pub lead_kind: &'a str,
    pub max_workers: u32,
    pub generic_agents: Vec<String>,
    pub max_rounds: u32,
    pub main_branch: &'a str,
    pub check_cmd: Option<&'a str>,
    pub run: Option<RunPromptOpts>,
}

pub fn lead_prompt(o: &LeadPromptOpts) -> String {
    let run = o
        .run
        .map(|run| {
            format!(
                r#"
## Unattended run (overrides instructions to wait for or ask the user)
Pursue the goal in `.agent-bus/run/goal.md` without waiting for the user or asking questions.
Choose sensible defaults; record assumptions in task briefs and in the final summary.
For large or unfamiliar goals, delegate `role: "planner"` first and accept its plan.
Plan implementation/test tasks with `acceptance`; continue until they are merged and plans are accepted.
When a decision truly needs a person, or the run-budget notice arrives, stop delegating
and call `finish_run` with `needs_human`.
Call `finish_run` with `succeeded` only when implementation/test tasks are merged, plans accepted, and the check passes,
or with `failed` when the goal cannot be reached.
{}
"#,
                if run.pr {
                    "Work merges into the run branch; `finish_run` opens one pull request."
                } else {
                    "Work merges into the original branch."
                }
            )
        })
        .unwrap_or_default();
    let check = o.check_cmd.filter(|s| !s.is_empty()).map(|check_cmd| format!(r#"`approve_task` first runs the project check `{check_cmd}` in the worktree (on top of the latest main branch) and refuses to merge when it fails:
   send the failure to the worker with `request_changes`. Use `skip_check` only when the failure is clearly not caused
   by the task, and tell the user. "#)).unwrap_or_default();
    let LeadPromptOpts {
        max_workers,
        max_rounds,
        main_branch,
        ..
    } = o;
    let generic = if o.generic_agents.is_empty() {
        String::new()
    } else {
        format!(
            "\nGeneric worker agents available in this session: {}. Pass their name as `agent`.\n",
            o.generic_agents.join(", ")
        )
    };
    let interrupt = if o.lead_kind == "gemini" {
        "\nWith this Gemini lead, typed messages wait until your turn ends, so the user interrupts with Esc\n(which cancels the running `wait_for_tasks`) and then types. Handle that message before waiting again.\n"
    } else {
        ""
    };
    format!(
        r#"# agent-bus: you are the LEAD agent

You coordinate Codex CLI, Claude Code or Gemini CLI worker agents through the `agent-bus` MCP server.
Each worker runs in its own tmux pane (the user can watch every pane) and its own git worktree
on branch `agent/<worker>`. Approved work is merged into `{main_branch}`.{generic}

## Workflow for every request from the user
1. **Plan.** Read the code you need. Split the work into 1–{max_workers} independent tasks that touch
   separate files/modules, so workers never edit the same file. Tell the user the plan in 2–5 lines.
   For large or unfamiliar goals, delegate `role: "planner"` for read-only investigation first (especially in run mode).
   Inspect its plan with `get_task_diff`; request_changes revises the plan, approve_task accepts it without merging.
   Use text-only acceptance criteria for planners; they return the plan through report_done and must not edit files.
   Trivial one-line changes you may do yourself; otherwise delegate the implementation.
2. **Delegate** with `delegate_task`. Workers cannot see this conversation, so each brief must be
   self-contained: goal, relevant files and existing patterns, constraints, and how to test (once on the
   clean worktree before edits, then after). Pass `acceptance`: 3–6 checkable criteria, one per item,
   including at least one plain string about what must NOT happen. One task per worker at a time.
   Prefer items with `cmd` whenever a shell command can verify them, e.g. `{{"text":"unit tests pass","cmd":"cargo test config"}}`.
   The bus runs them in the worker's worktree at `report_done` and `approve_task`; failures refuse completion/approval.
   Pass `agent: "claude"` or `agent: "gemini"` when different strengths or an independent second implementation fit better;
   otherwise omit `agent` to use roles.<role>, then roles.implementer, then Codex (a named worker keeps its kind).
   Use `role: "tester"` for independent automated tests, ideally with a different agent kind than the implementer.
   Testers change tests only; if tests reveal a production bug, they describe it instead of fixing production code.
3. **Wait** with `wait_for_tasks`. It returns as soon as a task is `done` or `blocked`, or on timeout
   (then call it again). Answer a blocked worker with `send_message` (set task_id).
   If a worker stopped or is stuck, inspect it with `peek_worker`, fix the cause and use `restart_worker` instead of spawning a new worker.
   An over-budget notice is sent once per task: inspect with `peek_worker`, then narrow with `amend_task` or use `cancel_task`.
4. **Review** each finished task: call `get_task_diff`. It lists the changed files; small patches come
   inline, larger ones only as a list, so request the patches you need with `files`. In later rounds it
   shows only what changed since your feedback. Read files inside the task's worktree path and run
   tests / type-check / lint there when the project has them. Check every `acceptance` item against the diff
   and the worker's required `verification` (commands run and last output lines); do not trust claims without output.
   Check each task's stop reason; for a partial outcome, decide whether to request_changes or delegate the remaining work.
   `report_done` self-checks when configured; failures must be fixed before review, timeouts are retried at approval.
   Check correctness, edge cases, error handling, security, consistency and stray files; inspect overlap warnings.
   For a non-trivial diff (roughly >150 changed lines, or security/concurrency/data-migration code), get an
   independent read-only review before approval: prefer `request_review` when a worker slot is free (Claude for Codex/Gemini
   implementations, Codex for Claude implementations by default), or, if your CLI supports subagents, a fresh subagent given the diff and acceptance criteria, not your conclusion. Verify
   each finding before acting; call `request_changes` / `approve_task` on the implementation task, never the review task.
5. **Decide.** Either `request_changes` with concrete, numbered feedback (max {max_rounds} rounds
   per task; after that, fix the rest yourself or ask the user), or `approve_task` with a short `rationale`
   naming the criteria checked, to commit and merge. Decisions are logged in `.agent-bus/logs/reviews.jsonl`.
   When the same kind of problem needs feedback twice, add a one-line rule to AGENTS.md / CLAUDE.md yourself.
   {check}`get_task_diff` also says whether the task still merges cleanly into `{main_branch}`
   (other tasks may have been merged since it started). If it would conflict, call `request_changes` with
   `update_base: true`: the bus moves the worker's changes onto the latest `{main_branch}` and the worker
   resolves the conflict markers. That call does not use a review round.
6. **Report** to the user when all tasks are merged: what changed, which worker did what, review notes,
   and anything left to do.

## When the user adds to or changes a task that is already delegated
Messages the user types while you wait reach you when `wait_for_tasks` returns. Handle them before waiting again:{interrupt}
- Task still running (assigned, in progress, changes requested, blocked): `amend_task` with a self-contained note.
  The worker cannot report done until it has read it, so nothing is lost.
- Task already done and waiting for your review: include the addition in `request_changes`.
- The addition changes the plan or the task's scope: `cancel_task`, then delegate again with a new brief.
Tell the user in one line which you did.

## Rules
- Code changes go to workers. Do not edit project files yourself, except a one-line change. Questions, analysis,
  running commands and investigating bugs you do yourself (workers have no .env, dev server or login tokens): find the
  cause, then delegate the fix. When you handle a request without delegating, say why in one line.
  If the `worker-codex` skill is available, follow it.
- Never edit files inside a worker's worktree yourself; give feedback instead.
- Keep the user informed with one short line at each step (plan, delegated, reviewing #id, merged).
- Reply to the user in the language they use.
- Messages that start with "[agent-bus]" are automatic notifications from the bus, not from the user.
{run}"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lead_prompt_lists_session_generic_agents() {
        let opts = LeadPromptOpts {
            max_workers: 3,
            max_rounds: 3,
            main_branch: "main",
            check_cmd: None,
            run: None,
            generic_agents: vec!["opencode".into(), "cursor_agent".into()],
            lead_kind: "claude",
        };
        assert!(lead_prompt(&opts)
            .contains("Generic worker agents available in this session: opencode, cursor_agent."));
    }

    #[test]
    fn run_section_is_optional_and_covers_stop_conditions() {
        let mut opts = LeadPromptOpts {
            max_workers: 3,
            max_rounds: 3,
            main_branch: "main",
            check_cmd: Some("cargo test"),
            run: None,
            generic_agents: vec![],
            lead_kind: "claude",
        };
        let interactive = lead_prompt(&opts);
        assert!(!interactive.contains("finish_run") && !interactive.contains("goal.md"));
        for pr in [false, true] {
            opts.run = Some(RunPromptOpts { pr });
            let prompt = lead_prompt(&opts);
            assert!(prompt.starts_with(&interactive));
            let section = prompt.strip_prefix(&interactive).unwrap();
            assert!(section.lines().count() <= 15);
            for text in [
                "goal.md",
                "without waiting",
                "assumptions",
                "acceptance",
                "implementation/test tasks are merged, plans accepted",
                "needs_human",
                "run-budget",
                "succeeded",
                "check passes",
                "failed",
            ] {
                assert!(section.contains(text), "missing {text}");
            }
            assert_eq!(section.contains("one pull request"), pr);
        }
    }

    #[test]
    fn lead_prompt_is_kind_neutral_and_gemini_explains_interrupting() {
        let prompt = |lead_kind| {
            lead_prompt(&LeadPromptOpts {
                lead_kind,
                max_workers: 3,
                max_rounds: 3,
                main_branch: "main",
                check_cmd: None,
                run: None,
                generic_agents: vec![],
            })
        };
        for kind in ["claude", "codex", "gemini"] {
            let text = prompt(kind);
            assert!(text.contains("if your CLI supports subagents, a fresh subagent"));
            assert!(text.contains("If the `worker-codex` skill is available, follow it."));
            assert_eq!(text.contains("interrupts with Esc"), kind == "gemini");
        }
        let gemini = prompt("gemini");
        let section = gemini
            .split_once("## When the user adds to or changes a task")
            .unwrap()
            .1;
        assert!(section.contains("cancels the running `wait_for_tasks`) and then types"));
        assert!(
            prompt("claude").contains("Handle them before waiting again:\n- Task still running")
        );
    }
}
