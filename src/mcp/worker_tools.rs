use super::{
    lead_tools::CHECK_OUTPUT_CHARS,
    params::*,
    result::{fail, nullable, require_task, safe, text},
    server::BusServer,
};
use crate::{
    core::{
        context::ctx,
        db::*,
        delivery::{deliver, LEAD},
    },
    infra::shell::{run_shell, ShellOptions},
    prompts::worker::WORKER_RULES,
};
use rmcp::{
    handler::server::wrapper::Parameters, model::CallToolResult, service::RequestContext, tool,
    tool_router, RoleServer,
};
use std::{path::Path, time::Instant};

#[tool_router(router = worker_router, vis = "pub(super)")]
impl BusServer {
    #[tool(description = GET_TASK_DESCRIPTION)]
    async fn get_task(&self, Parameters(_): Parameters<GetTask>) -> CallToolResult {
        safe(async {
            let c = ctx()?;
            let a = get_agent(&c.db(), &self.me)?.ok_or_else(|| anyhow::anyhow!("Agent '{}' is not registered.", self.me))?;
            let Some(id) = a.current_task.filter(|&id| id != 0) else {
                return Ok(text("You have no task. Stop and wait for an [agent-bus] notification."));
            };
            let t = require_task(id)?;
            let (unread, updates) = {
                let db = c.db();
                if [TaskStatus::Assigned, TaskStatus::ChangesRequested, TaskStatus::Blocked].contains(&t.status) {
                    update_task(&db, t.id, &TaskUpdate { status: Some(TaskStatus::InProgress), ..Default::default() })?;
                }
                mark_task_notices_read(&db, &self.me, t.id)?;
                (count_unread(&db, &self.me, &UnreadFilter::default())?, task_messages(&db, &self.me, "task_amended", t.id)?)
            };
            let location = if t.is_read_only() {
                let label = if t.kind.as_deref() == Some("plan") { "plan" } else { "review" };
                format!("Worktree: {} (detached at {label} snapshot {})", nullable(a.worktree.as_deref()), t.base_commit.chars().take(10).collect::<String>())
            } else {
                format!("Worktree: {} (branch {})", nullable(a.worktree.as_deref()), nullable(a.branch.as_deref()))
            };
            let mut parts = vec![format!("Task #{}: {}", t.id, t.title), location];
            if let Some(feedback) = t.feedback.as_ref().filter(|f| !f.is_empty()) {
                // update_base sends feedback without a review round, so round 0 can carry feedback too.
                let heading = if t.review_round > 0 { format!("Review feedback (round {})", t.review_round) } else { "Feedback from the lead".into() };
                parts.push(format!("## {heading} — fix these, then call report_done again\n{feedback}"));
            }
            parts.push(format!("## Brief\n{}", t.brief));
            if !updates.is_empty() {
                parts.push(format!("## Updates from the lead (oldest first; they override the brief where they conflict)\n{}", updates.iter().enumerate().map(|(i,m)| format!("{}. {}", i+1, m.body)).collect::<Vec<_>>().join("\n")));
            }
            if !WORKER_RULES.is_empty() { parts.push(WORKER_RULES.into()); }
            if unread > 0 { parts.push(format!("You also have {unread} unread message(s): call read_inbox.")); }
            Ok(text(parts.join("\n\n")))
        }).await
    }

    #[tool(description = REPORT_DONE_DESCRIPTION)]
    async fn report_done(
        &self,
        Parameters(a): Parameters<ReportDone>,
        call: RequestContext<RoleServer>,
    ) -> CallToolResult {
        safe(async {
            let c = ctx()?;
            let t = require_task(a.task_id)?;
            if t.worker != self.me { return Ok(fail(format!("Task #{} is not yours.", a.task_id))); }
            crate::core::reviews::require_implementation_task(&t)?;
            if !WORKING_TASK_STATUSES.contains(&t.status) { return Ok(fail(format!("Task #{} is {}.", a.task_id, t.status.as_str()))); }
            {
                let db = c.db();
                let pending = count_unread(&db, &self.me, &UnreadFilter { kind: Some("task_amended"), task_id: Some(t.id), ..Default::default() })?;
                if pending > 0 {
                    return Ok(fail(format!("Not reported: the lead added {pending} update(s) to task #{} while you were \
                        working. Call get_task to read them, apply them, then call report_done \
                        again.", t.id)));
                }
            }
            let mut checked = String::new();
            if t.kind.as_deref() != Some("plan") && !c.check_cmd.is_empty() {
                let worker = get_agent(&c.db(), &self.me)?
                    .ok_or_else(|| anyhow::anyhow!("Worker {} has no worktree.", self.me))?;
                let worktree = worker.worktree.as_deref()
                    .ok_or_else(|| anyhow::anyhow!("Worker {} has no worktree.", self.me))?;
                let timeout = c.check_timeout_sec.min(270);
                let start = Instant::now();
                let r = run_shell(&c.check_cmd, ShellOptions {
                    cwd: Path::new(worktree),
                    env: vec![("PATH".into(), c.path_env.clone())],
                    timeout_ms: timeout * 1000,
                    cancel: Some(call.ct.clone()),
                    keep_chars: CHECK_OUTPUT_CHARS,
                }).await;
                if r.cancelled || call.ct.is_cancelled() {
                    return Ok(fail("report_done was cancelled while the check was running. The task was not marked done."));
                }
                if r.timed_out {
                    checked = format!("Bus check `{}` did not finish within {timeout} s at report_done; it runs again at approve_task.", c.check_cmd);
                } else if !r.ok {
                    let output = r.output.trim();
                    return Ok(fail(format!(
                        "Not reported: the check `{}` failed (exit code {}) in {}. The task was not marked done.\nLast output:\n{}\n\nFix it and call report_done again.",
                        c.check_cmd, r.code.map(|code| code.to_string()).unwrap_or_else(|| "null".into()),
                        worktree, if output.is_empty() { "(none)" } else { output }
                    )));
                } else {
                    checked = format!("Bus check `{}` passed in {} s.", c.check_cmd, start.elapsed().as_secs());
                }
            }
            if t.kind.as_deref() != Some("plan") {
                use crate::core::acceptance::{self, Failure};
                let criteria = acceptance::parse(t.acceptance.as_deref())?;
                if criteria.iter().any(|criterion| matches!(criterion, Criterion::Command { cmd: Some(_), .. })) {
                    let worker = get_agent(&c.db(), &self.me)?
                        .ok_or_else(|| anyhow::anyhow!("Worker {} has no worktree.", self.me))?;
                    let worktree = worker.worktree.as_deref().filter(|dir| !dir.is_empty())
                        .ok_or_else(|| anyhow::anyhow!("Worker {} has no worktree.", self.me))?;
                    let note = match acceptance::run(&criteria, ShellOptions {
                        cwd: Path::new(worktree),
                        env: vec![("PATH".into(), c.path_env.clone())],
                        timeout_ms: c.check_timeout_sec.min(270) * 1000,
                        cancel: Some(call.ct.clone()),
                        keep_chars: CHECK_OUTPUT_CHARS,
                    }).await {
                        Ok(note) => note,
                        Err(Failure::TimedOut(note)) => format!("{note}\nAcceptance commands run again at approve_task."),
                        Err(Failure::Failed(detail)) => return Ok(fail(format!("Not reported: {detail}\nThe task was not marked done.\n\nFix it and call report_done again."))),
                        Err(Failure::Cancelled) => return Ok(fail("report_done was cancelled while the acceptance commands were running. The task was not marked done.")),
                    };
                    if !checked.is_empty() { checked.push(' '); }
                    checked.push_str(&note);
                }
            }
            let mut summary = format!("{}\n\n## Verification\n{}", a.summary, a.verification);
            if !checked.is_empty() { summary.push_str(&format!("\n\n{checked}")); }
            {
                let mut connection = c.db();
                let db = connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
                // The lead can cancel the task or amend it while the check is running.
                let current = get_task(&db, t.id)?.ok_or_else(|| anyhow::anyhow!("No task #{}.", t.id))?;
                if !WORKING_TASK_STATUSES.contains(&current.status) {
                    return Ok(fail(format!("Task #{} is {}.", t.id, current.status.as_str())));
                }
                if count_unread(&db, &self.me, &UnreadFilter { kind: Some("task_amended"), task_id: Some(t.id), ..Default::default() })? > 0 {
                    return Ok(fail("Not reported: the lead updated the task while the check was running. Call get_task to read the updates, apply them, then call report_done again."));
                }
                if current.kind.as_deref() == Some("plan") {
                    let worker = get_agent(&db, &self.me)?.ok_or_else(|| anyhow::anyhow!("No worker named '{}'.", self.me))?;
                    anyhow::ensure!(worker.current_task == Some(t.id), "Task #{} is not your current planner task.", t.id);
                    if !crate::core::workers::review_is_unchanged(&worker, &current)? {
                        return Ok(fail("Plan not reported: you must not modify, create or delete files. Your changes were discarded back to the plan snapshot. Call report_done again without editing files."));
                    }
                }
                update_task(&db, t.id, &TaskUpdate { status: Some(TaskStatus::Done), summary: Some(Some(summary.clone())), ..Default::default() })?;
                post_message(&db, &NewMessage { from: &self.me, to: LEAD, kind: "task_done", task_id: Some(t.id), body: &summary })?;
                db.commit()?;
            }
            deliver(LEAD).await?;
            Ok(text(format!("The lead has been told. Stop and wait: the lead will review and may send \
                feedback through [agent-bus].{}", if checked.is_empty() { String::new() } else { format!("\n\n{checked}") })))
        }).await
    }

    #[tool(description = REPORT_REVIEW_DESCRIPTION)]
    async fn report_review(&self, Parameters(a): Parameters<ReportReview>) -> CallToolResult {
        safe(async {
            let c = ctx()?;
            let (task, reviewer) = {
                let mut db = c.db();
                let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
                let reviewer = get_agent(&tx, &self.me)?
                    .ok_or_else(|| anyhow::anyhow!("Agent '{}' is not registered.", self.me))?;
                let id = reviewer.current_task.ok_or_else(|| anyhow::anyhow!("You have no current review task."))?;
                let task = get_task(&tx, id)?.ok_or_else(|| anyhow::anyhow!("No task #{id}."))?;
                crate::core::reviews::require_review_task(&task, &self.me, reviewer.current_task)?;
                if !crate::core::workers::review_is_unchanged(&reviewer, &task)? {
                    return Ok(fail("Review not reported: you must not modify, create or delete files. Your changes were discarded back to the review snapshot. Verify your findings and call report_review again."));
                }
                update_task(&tx, task.id, &TaskUpdate {
                    status: Some(TaskStatus::Reviewed), review_result: Some(serde_json::to_string(&a)?),
                    summary: Some(Some(format!("{}\n\n## Verification\n{}", a.summary, a.verification))),
                    ..Default::default()
                })?;
                set_current_task(&tx, &self.me, None)?;
                set_agent_status(&tx, &self.me, AgentStatus::Idle)?;
                tx.commit()?;
                (task, reviewer)
            };
            let restore_note = match crate::core::workers::restore_review_worktree(&reviewer, &task.base_commit) {
                Ok(()) => String::new(),
                Err(error) => format!("\nReview saved, but restoring {}'s worktree failed: {error}. Check its worktree before reusing it.", self.me),
            };
            let log_note = match crate::core::reviews::append_independent(&c.dir, &task, &a) {
                Ok(()) => String::new(),
                Err(error) => format!("\nReview saved, but writing the review decision log failed: {error}."),
            };
            let [blocking, should_fix, nit] = a.counts();
            let body = format!("[agent-bus] {} finished review #{} of task #{}: {} ({blocking} blocking, {should_fix} should_fix, {nit} nit){restore_note}{log_note}",
                self.me, task.id, task.review_of.unwrap_or_default(), a.verdict.as_str());
            post_message(&c.db(), &NewMessage { from: &self.me, to: LEAD, kind: "review_done", task_id: Some(task.id), body: &body })?;
            deliver(LEAD).await?;
            Ok(text(format!("The lead has been told. Your review is saved. {}{log_note} Stop and wait for the next task.",
                if restore_note.is_empty() { "Your worktree is restored." } else { &restore_note })))
        }).await
    }

    #[tool(description = REPORT_BLOCKED_DESCRIPTION)]
    async fn report_blocked(&self, Parameters(a): Parameters<ReportBlocked>) -> CallToolResult {
        safe(async {
            let c = ctx()?;
            let t = require_task(a.task_id)?;
            if t.worker != self.me { return Ok(fail(format!("Task #{} is not yours.", a.task_id))); }
            // A closed task (done, approved, merged, cancelled) must stay closed: only work in progress can block.
            if !WORKING_TASK_STATUSES.contains(&t.status) && t.status != TaskStatus::Blocked {
                return Ok(fail(format!("Task #{} is {}.", a.task_id, t.status.as_str())));
            }
            {
                let db = c.db();
                update_task(&db, t.id, &TaskUpdate { status: Some(TaskStatus::Blocked), ..Default::default() })?;
                post_message(&db, &NewMessage { from: &self.me, to: LEAD, kind: "task_blocked", task_id: Some(t.id), body: &a.question })?;
            }
            deliver(LEAD).await?;
            Ok(text("Your question was sent to the lead. Stop and wait for the answer: [agent-bus] → read_inbox."))
        }).await
    }
}
