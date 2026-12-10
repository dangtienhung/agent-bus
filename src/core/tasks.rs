use crate::core::{
    context::ctx,
    db::{self, AgentStatus, NewMessage, Task, TaskStatus, TaskUpdate, OPEN_TASK_STATUSES},
    delivery::{deliver, LEAD},
};
use crate::infra::git::discard_changes;
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskRole {
    Implementer,
    Planner,
    Tester,
}

impl TaskRole {
    pub fn parse(role: Option<&str>) -> anyhow::Result<Self> {
        match role.unwrap_or("implementer") {
            "implementer" => Ok(Self::Implementer),
            "planner" => Ok(Self::Planner),
            "tester" => Ok(Self::Tester),
            role => anyhow::bail!(
                "Unknown task role '{role}': expected implementer, planner or tester."
            ),
        }
    }

    pub fn kind(self) -> Option<&'static str> {
        match self {
            Self::Implementer => None,
            Self::Planner => Some("plan"),
            Self::Tester => Some("test"),
        }
    }

    pub fn meta_key(self) -> &'static str {
        match self {
            Self::Implementer => "role_implementer",
            Self::Planner => "role_planner",
            Self::Tester => "role_tester",
        }
    }

    pub fn validate_acceptance(
        self,
        criteria: &[super::acceptance::Criterion],
    ) -> anyhow::Result<()> {
        anyhow::ensure!(
            self != Self::Planner
                || !criteria.iter().any(|c| matches!(
                    c,
                    super::acceptance::Criterion::Command { cmd: Some(_), .. }
                )),
            "Planner tasks accept text criteria only; acceptance commands are not allowed."
        );
        Ok(())
    }
}

/// Save acceptance before restoring, so a restore failure cannot erase the accepted plan.
pub fn accept_plan(db: &db::Db, id: i64, root: &Path) -> anyhow::Result<(Task, Option<String>)> {
    let tx = rusqlite::Transaction::new_unchecked(db, rusqlite::TransactionBehavior::Immediate)?;
    let task = db::get_task(&tx, id)?.ok_or_else(|| anyhow::anyhow!("No task #{id}."))?;
    anyhow::ensure!(
        task.kind.as_deref() == Some("plan") && task.status == TaskStatus::Done,
        "Task #{id} must be a done planner task."
    );
    let worker = db::get_agent(&tx, &task.worker)?
        .ok_or_else(|| anyhow::anyhow!("No worker named '{}'.", task.worker))?;
    anyhow::ensure!(
        worker.current_task == Some(id),
        "Task #{id} is no longer held by {}.",
        task.worker
    );
    anyhow::ensure!(super::workers::review_is_unchanged(&worker, &task)?,
        "Plan not accepted: planner tasks are read-only. Edits were discarded back to the plan snapshot; inspect the plan and call approve_task again.");
    db::update_task(
        &tx,
        id,
        &TaskUpdate {
            status: Some(TaskStatus::Approved),
            ..Default::default()
        },
    )?;
    db::set_current_task(&tx, &task.worker, None)?;
    db::set_agent_status(&tx, &task.worker, AgentStatus::Idle)?;
    tx.commit()?;
    let restore_error =
        super::workers::restore_review_worktree_at(&worker, &task.base_commit, root)
            .err()
            .map(|error| error.to_string());
    Ok((task, restore_error))
}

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
        if t.is_read_only() {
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
                stop_reason: Some(Some("cancelled".into())),
                stop_detail: Some(None),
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
            if !t.is_read_only() {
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
        crate::core::workers::wake_idle_generic_worker(&c.db(), &worker.name)?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        core::acceptance::Criterion,
        infra::{
            git,
            shell::{must, RunOptions},
        },
    };
    use std::fs;

    #[test]
    fn roles_validate_and_planners_refuse_acceptance_commands() {
        for (role, kind) in [
            (None, None),
            (Some("implementer"), None),
            (Some("planner"), Some("plan")),
            (Some("tester"), Some("test")),
        ] {
            let role = TaskRole::parse(role).unwrap();
            assert_eq!(role.kind(), kind);
            role.validate_acceptance(&[
                "Read only".into(),
                Criterion::Command {
                    text: "Inspect".into(),
                    cmd: None,
                },
            ])
            .unwrap();
        }
        for invalid in ["", "reviewer", "plan", "Planner"] {
            assert!(TaskRole::parse(Some(invalid))
                .unwrap_err()
                .to_string()
                .contains("expected implementer, planner or tester"));
        }
        let command = [Criterion::Command {
            text: "Tests".into(),
            cmd: Some("cargo test".into()),
        }];
        assert!(TaskRole::Planner.validate_acceptance(&command).is_err());
        TaskRole::Tester.validate_acceptance(&command).unwrap();
        TaskRole::Implementer.validate_acceptance(&command).unwrap();
    }

    #[test]
    fn plans_use_a_detached_snapshot_discard_edits_and_accept_without_committing() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("repo");
        fs::create_dir(&root).unwrap();
        must(
            "git",
            &["init", "-q", "-b", "main"],
            &RunOptions {
                cwd: Some(&root),
                ..Default::default()
            },
        )
        .unwrap();
        fs::write(root.join(".gitignore"), "target/\n").unwrap();
        fs::write(root.join("app"), "original\n").unwrap();
        git::commit_all(&root, "base").unwrap();
        let base = git::head(&root).unwrap();
        let wt = tmp.path().join("planner");
        git::add_worktree(&root, &wt, "agent/gemini-1", &base).unwrap();
        let db = db::open_db(&tmp.path().join("bus")).unwrap();
        db.execute("INSERT INTO agents(name,role,kind,worktree,branch) VALUES('gemini-1','worker','gemini',?,'agent/gemini-1')", [wt.to_str().unwrap()]).unwrap();
        let id = db::create_task(
            &db,
            &db::NewTask {
                acceptance: None,
                title: "Plan",
                brief: "Investigate",
                worker: "gemini-1",
                base: &base,
            },
        )
        .unwrap();
        let tree = git::tree_at(&root, &base).unwrap();
        db::update_task(
            &db,
            id,
            &TaskUpdate {
                kind: Some("plan".into()),
                reviewed_tree: Some(tree),
                ..Default::default()
            },
        )
        .unwrap();
        db::set_current_task(&db, "gemini-1", Some(id)).unwrap();
        let worker = db::get_agent(&db, "gemini-1").unwrap().unwrap();
        super::super::workers::prepare_review_worktree(&worker, &base).unwrap();
        assert!(git::current_branch(&wt).is_none());
        assert_eq!(git::head(&wt).unwrap(), base);
        let task = db::get_task(&db, id).unwrap().unwrap();
        fs::create_dir(wt.join("target")).unwrap();
        fs::write(wt.join("target/build"), "ignored output").unwrap();
        for file in ["app", "stray"] {
            fs::write(wt.join(file), "forbidden edit").unwrap();
            assert!(!super::super::workers::review_is_unchanged(&worker, &task).unwrap());
            assert!(super::super::workers::review_is_unchanged(&worker, &task).unwrap());
            assert_eq!(
                db::get_task(&db, id).unwrap().unwrap().status,
                TaskStatus::Assigned
            );
            assert_eq!(git::head(&wt).unwrap(), base);
            assert!(git::current_branch(&wt).is_none());
        }
        db::update_task(
            &db,
            id,
            &TaskUpdate {
                status: Some(TaskStatus::Done),
                summary: Some(Some("Ordered plan".into())),
                ..Default::default()
            },
        )
        .unwrap();
        // Approval restores to current main without creating a plan commit or a merge.
        fs::write(root.join("new-main"), "another task\n").unwrap();
        git::commit_all(&root, "advance main").unwrap();
        let main = git::head(&root).unwrap();
        fs::write(wt.join("app"), "edited after reporting\n").unwrap();
        assert!(accept_plan(&db, id, &root)
            .unwrap_err()
            .to_string()
            .contains("Edits were discarded"));
        assert_eq!(
            db::get_task(&db, id).unwrap().unwrap().status,
            TaskStatus::Done
        );
        assert_eq!(fs::read_to_string(wt.join("app")).unwrap(), "original\n");
        let (_, restore_error) = accept_plan(&db, id, &root).unwrap();
        assert!(restore_error.is_none());
        assert_eq!(
            db::get_task(&db, id).unwrap().unwrap().status,
            TaskStatus::Approved
        );
        assert_eq!(
            db::get_agent(&db, "gemini-1")
                .unwrap()
                .unwrap()
                .current_task,
            None
        );
        assert_eq!(git::head(&root).unwrap(), main);
        assert_eq!(git::head(&wt).unwrap(), main);
        assert_eq!(git::current_branch(&wt).as_deref(), Some("agent/gemini-1"));
        assert!(git::is_clean(&wt).unwrap());
        assert_eq!(
            fs::read_to_string(wt.join("target/build")).unwrap(),
            "ignored output"
        );
        assert!(accept_plan(&db, id, &root).is_err());
    }
}
