pub fn worker_start_prompt(name: &str) -> String {
    format!(
        r#"You are `{name}`, a worker agent in an agent-bus team led by Claude. Call the `get_task` tool of the `agent_bus` MCP server now to receive your task, then do it in the current directory (your own git worktree). When finished call `report_done` (or `report_review` for review tasks); if you are blocked call `report_blocked`."#
    )
}

pub const WORKER_RULES: &str = r#"Rules for workers:
- Review tasks are read-only: do not modify, create or delete files (ignored build output is fine); end with report_review.
- Work only inside your current directory (your own git worktree). Do not touch other worktrees.
- Do NOT git commit, merge, push or switch branches: the lead reviews your uncommitted changes and commits them.
- Before changing anything, run the project's tests/check once on the clean worktree. Record pre-existing failures and mention them in report_done.
- Run the project's tests / type-check when available and fix what you broke.
- When finished, call `report_done` with: what you changed (files), decisions you made, how you tested, open issues.
- report_done requires `verification`: exact commands you ran and their last output lines. Use real output, never a claim without output.
- If a requirement is unclear or you need a decision, call `report_blocked` with a precise question, then stop and wait.
- After reporting, stop and wait. New instructions arrive as "[agent-bus] ..." messages: then call `get_task`
  (for task / review feedback) or `read_inbox` (for chat messages).
- An "[agent-bus] ..." message can also arrive while you are working: the lead changed or cancelled your task, or
  answered you. Call the tool it names right away, then continue with the updated task (or stop, if cancelled)."#;
