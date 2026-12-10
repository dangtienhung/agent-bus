use crate::core::{
    context::ctx,
    db::{self, AgentStatus, NewMessage, Task, TaskStatus, TaskUpdate, OPEN_TASK_STATUSES},
    delivery::{deliver, LEAD},
};
use crate::infra::git::discard_changes;
use std::path::Path;

pub async fn cancel_task(t: &Task, reason: &str) -> anyhow::Result<String> {
    let c = ctx()?;
    let (t, worker) = {
        let mut db = c.db();
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let t = db::get_task(&tx, t.id)?.ok_or_else(|| anyhow::anyhow!("No task #{}.", t.id))?;
        anyhow::ensure!(
            OPEN_TASK_STATUSES.contains(&t.status),
            "Task #{} is {}; only an open task can be cancelled.",
            t.id,
            t.status.as_str()
        );
        let worker = db::get_agent(&tx, &t.worker)?;
        if t.kind.as_deref() == Some("review") {
            if let Some(worker) = &worker {
                if worker
                    .worktree
                    .as_deref()
                    .is_some_and(|wt| Path::new(wt).is_dir())
                {
                    crate::core::workers::restore_review_worktree(worker, &t.base_commit)?;
                }
            }
        }
        db::update_task(
            &tx,
            t.id,
            &TaskUpdate {
                status: Some(TaskStatus::Cancelled),
                ..Default::default()
            },
        )?;
        if let Some(worker) = &worker {
            if worker.current_task == Some(t.id) {
                db::set_current_task(&tx, &worker.name, None)?;
            }
        }
        tx.commit()?;
        (t, worker)
    };
    let mut note = format!("Task #{} cancelled.", t.id);
    let Some(worker) = worker else {
        return Ok(note);
    };
    // The worktree belongs to whatever task the worker holds now: never discard another task's work.
    let holds = worker.current_task == Some(t.id);
    if let Some(wt) = worker.worktree.as_deref().filter(|wt| !wt.is_empty()) {
        if holds {
            if t.kind.as_deref() != Some("review") {
                discard_changes(Path::new(wt), &t.base_commit)?;
            }
            note.push_str(&format!(
                " Discarded {}'s uncommitted changes.",
                worker.name
            ));
        } else {
            note.push_str(&format!(
                " {} no longer holds it, so its worktree was left alone.",
                worker.name
            ));
        }
    }
    if worker.status != AgentStatus::Stopped {
        let reason = if reason.is_empty() {
            String::new()
        } else {
            format!(": {reason}")
        };
        db::post_message(
            &c.db(),
            &NewMessage {
                from: LEAD,
                to: &worker.name,
                kind: "task_cancelled",
                task_id: Some(t.id),
                body: &format!(
                    "Task #{} was cancelled by the lead{reason}. Stop working on it and wait.",
                    t.id
                ),
            },
        )?;
        if deliver(&worker.name).await? {
            note.push_str(&format!(" {} was told.", worker.name));
        } else {
            note.push_str(&format!(
                " {} will be told when its current turn ends.",
                worker.name
            ));
        }
    }
    Ok(note)
}
