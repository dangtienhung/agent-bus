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

fn validate_report_outcome(
    task: &Task,
    report: &ReportDone,
    worktree: Option<&Path>,
) -> anyhow::Result<()> {
    if report.outcome == ReportOutcome::Partial {
        anyhow::ensure!(report.remaining.as_deref().is_some_and(|text| text.trim().chars().count() >= 10),
            "Not reported: outcome partial requires remaining to explain what is left undone and why (at least 10 characters).");
    }
    if report.outcome == ReportOutcome::NoChange {
        anyhow::ensure!(
            task.kind.as_deref() != Some("plan"),
            "Not reported: planner tasks always produce a plan and cannot use outcome no_change."
        );
        let dir =
            worktree.ok_or_else(|| anyhow::anyhow!("Worker {} has no worktree.", task.worker))?;
        anyhow::ensure!(crate::infra::git::snapshot_tree(dir)? == crate::infra::git::tree_at(dir, &task.base_commit)?,
            "Not reported: outcome no_change requires no file changes from the task base; the worktree differs from base_commit.");
    }
    Ok(())
}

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
                    update_task(&db, t.id, &TaskUpdate {
                        status: Some(TaskStatus::InProgress),
                        stop_reason: (t.status == TaskStatus::Blocked).then_some(None),
                        stop_detail: (t.status == TaskStatus::Blocked).then_some(None),
                        ..Default::default()
                    })?;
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
            let worker = if a.outcome == ReportOutcome::NoChange {
                get_agent(&c.db(), &self.me)?
            } else { None };
            validate_report_outcome(&t, &a, worker.as_ref().and_then(|w| w.worktree.as_deref()).map(Path::new))?;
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
            let outcome = a.outcome.as_str();
            let remaining = if a.outcome == ReportOutcome::Partial {
                a.remaining.as_deref().map(str::trim)
            } else { None };
            let mut summary = format!("{}\n\n## Verification\n{}", a.summary, a.verification);
            if !checked.is_empty() { summary.push_str(&format!("\n\n{checked}")); }
            let mut body = format!("Outcome: {outcome}");
            if a.outcome == ReportOutcome::Partial {
                body.push_str(&format!("\nRemaining: {}", remaining.unwrap_or_default()));
            }
            body.push_str(&format!("\n\n{summary}"));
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
                // Checks may have changed tracked files; no_change must still describe the saved snapshot.
                if a.outcome == ReportOutcome::NoChange {
                    let worker = get_agent(&db, &self.me)?;
                    validate_report_outcome(&current, &a, worker.as_ref().and_then(|w| w.worktree.as_deref()).map(Path::new))?;
                }
                if current.kind.as_deref() == Some("plan") {
                    let worker = get_agent(&db, &self.me)?.ok_or_else(|| anyhow::anyhow!("No worker named '{}'.", self.me))?;
                    anyhow::ensure!(worker.current_task == Some(t.id), "Task #{} is not your current planner task.", t.id);
                    if !crate::core::workers::review_is_unchanged(&worker, &current)? {
                        return Ok(fail("Plan not reported: you must not modify, create or delete files. Your changes were discarded back to the plan snapshot. Call report_done again without editing files."));
                    }
                }
                update_task(&db, t.id, &TaskUpdate { status: Some(TaskStatus::Done), summary: Some(Some(summary.clone())), stop_reason: Some(Some(outcome.into())), stop_detail: Some(remaining.map(str::to_owned)), ..Default::default() })?;
                post_message(&db, &NewMessage { from: &self.me, to: LEAD, kind: "task_done", task_id: Some(t.id), body: &body })?;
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
                update_task(&db, t.id, &TaskUpdate { status: Some(TaskStatus::Blocked), stop_reason: Some(Some(format!("blocked:{}", a.reason.as_str()))), stop_detail: Some(None), ..Default::default() })?;
                post_message(&db, &NewMessage { from: &self.me, to: LEAD, kind: "task_blocked", task_id: Some(t.id), body: &format!("Reason: {}\n\n{}", a.reason.as_str(), a.question) })?;
            }
            deliver(LEAD).await?;
            Ok(text("Your question was sent to the lead. Stop and wait for the answer: [agent-bus] → read_inbox."))
        }).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infra::{
        git,
        shell::{must, RunOptions},
    };
    use std::fs;

    #[test]
    fn outcomes_validate_remaining_and_compare_snapshots_without_changing_the_index() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        fs::create_dir(&repo).unwrap();
        must(
            "git",
            &["init", "-q", "-b", "main"],
            &RunOptions {
                cwd: Some(&repo),
                ..Default::default()
            },
        )
        .unwrap();
        fs::write(repo.join("app"), "base\n").unwrap();
        fs::write(repo.join(".gitignore"), "ignored/\n").unwrap();
        git::commit_all(&repo, "base").unwrap();
        let db = open_db(&tmp.path().join("bus")).unwrap();
        let id = create_task(
            &db,
            &NewTask {
                title: "Example",
                brief: "Instructions",
                worker: "codex-1",
                base: &git::head(&repo).unwrap(),
                acceptance: None,
            },
        )
        .unwrap();
        let mut task = get_task(&db, id).unwrap().unwrap();
        let mut report: ReportDone = serde_json::from_value(serde_json::json!({"task_id":id,"summary":"Investigated the task","verification":"Inspected the repository"})).unwrap();
        assert!(report.outcome == ReportOutcome::Completed);
        validate_report_outcome(&task, &report, None).unwrap();
        report.outcome = ReportOutcome::Partial;
        for remaining in [
            None,
            Some(""),
            Some("         "),
            Some("too short"),
            Some("  too short  "),
        ] {
            report.remaining = remaining.map(str::to_owned);
            assert!(validate_report_outcome(&task, &report, None)
                .unwrap_err()
                .to_string()
                .contains("partial requires remaining"));
            assert_eq!(
                get_task(&db, id).unwrap().unwrap().status,
                TaskStatus::Assigned
            );
        }
        report.remaining = Some("More tests are needed before completion.".into());
        validate_report_outcome(&task, &report, None).unwrap();
        task.kind = Some("plan".into());
        validate_report_outcome(&task, &report, None).unwrap();
        report.outcome = ReportOutcome::NoChange;
        assert!(validate_report_outcome(&task, &report, None)
            .unwrap_err()
            .to_string()
            .contains("planner tasks"));
        for kind in [None, Some("test".into())] {
            task.kind = kind;
            fs::create_dir_all(repo.join("ignored")).unwrap();
            fs::write(repo.join("ignored/build"), "ignored output").unwrap();
            let index = fs::read(repo.join(".git/index")).unwrap();
            validate_report_outcome(&task, &report, Some(&repo)).unwrap();
            assert_eq!(fs::read(repo.join(".git/index")).unwrap(), index);
            for file in ["app", "new"] {
                fs::write(repo.join(file), "changed\n").unwrap();
                assert!(validate_report_outcome(&task, &report, Some(&repo))
                    .unwrap_err()
                    .to_string()
                    .contains("worktree differs from base_commit"));
                assert_eq!(fs::read(repo.join(".git/index")).unwrap(), index);
                if file == "app" {
                    fs::write(repo.join(file), "base\n").unwrap();
                } else {
                    fs::remove_file(repo.join(file)).unwrap();
                }
            }
        }
        // Even a clean worktree is a change if the worker committed beyond the task base.
        fs::write(repo.join("app"), "committed change\n").unwrap();
        git::commit_all(&repo, "worker commit").unwrap();
        assert!(git::is_clean(&repo).unwrap());
        assert!(validate_report_outcome(&task, &report, Some(&repo)).is_err());
    }
}
