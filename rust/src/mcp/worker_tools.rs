use super::{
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
    prompts::worker::WORKER_RULES,
};
use rmcp::{handler::server::wrapper::Parameters, model::CallToolResult, tool, tool_router};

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
            let mut parts = vec![format!("Task #{}: {}", t.id, t.title), format!("Worktree: {} (branch {})", nullable(a.worktree.as_deref()), nullable(a.branch.as_deref()))];
            if t.review_round > 0 {
                if let Some(feedback) = t.feedback.as_ref().filter(|f| !f.is_empty()) {
                    parts.push(format!("## Review feedback (round {}) — fix these, then call report_done again\n{}", t.review_round, feedback));
                }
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
    async fn report_done(&self, Parameters(a): Parameters<ReportDone>) -> CallToolResult {
        safe(async {
            let c = ctx()?;
            let t = require_task(a.task_id)?;
            if t.worker != self.me { return Ok(fail(format!("Task #{} is not yours.", a.task_id))); }
            if !WORKING_TASK_STATUSES.contains(&t.status) { return Ok(fail(format!("Task #{} is {}.", a.task_id, t.status.as_str()))); }
            {
                let db = c.db();
                let pending = count_unread(&db, &self.me, &UnreadFilter { kind: Some("task_amended"), task_id: Some(t.id), ..Default::default() })?;
                if pending > 0 {
                    return Ok(fail(format!("Not reported: the lead added {pending} update(s) to task #{} while you were \
                        working. Call get_task to read them, apply them, then call report_done \
                        again.", t.id)));
                }
                update_task(&db, t.id, &TaskUpdate { status: Some(TaskStatus::Done), summary: Some(Some(a.summary.clone())), ..Default::default() })?;
                post_message(&db, &NewMessage { from: &self.me, to: LEAD, kind: "task_done", task_id: Some(t.id), body: &a.summary })?;
            }
            deliver(LEAD).await?;
            Ok(text("The lead has been told. Stop and wait: the lead will review and may send \
                feedback through [agent-bus]."))
        }).await
    }

    #[tool(description = REPORT_BLOCKED_DESCRIPTION)]
    async fn report_blocked(&self, Parameters(a): Parameters<ReportBlocked>) -> CallToolResult {
        safe(async {
            let c = ctx()?;
            let t = require_task(a.task_id)?;
            if t.worker != self.me { return Ok(fail(format!("Task #{} is not yours.", a.task_id))); }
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
