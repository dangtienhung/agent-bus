use super::worker::{turn_end_transaction, worker_busy_in_db};
use crate::core::{
    context::ctx,
    db::Db,
    delivery::{deliver, LEAD},
};
use std::io::Read;

fn worker_stop_in_db(db: &Db, agent: &str, payload: &str) -> anyhow::Result<bool> {
    let (tx, notify) = turn_end_transaction(db, agent, payload, "prompt_response")?;
    tx.commit()?;
    Ok(notify)
}

pub async fn gemini_worker_stop(agent: &str) -> anyhow::Result<()> {
    let mut payload = String::new();
    let _ = std::io::stdin().read_to_string(&mut payload);
    let notify = worker_stop_in_db(&ctx()?.db(), agent, &payload)?;
    // Gemini's deny retry skips AfterAgent; queued terminal input starts a fresh hooked turn.
    let worker_delivery = deliver(agent).await;
    if notify {
        deliver(LEAD).await?;
    }
    worker_delivery?;
    Ok(())
}

pub fn gemini_worker_busy(agent: &str) -> anyhow::Result<()> {
    let _ = std::io::stdin().read_to_string(&mut String::new());
    worker_busy_in_db(&ctx()?.db(), agent)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::db::{self, undelivered, AgentStatus, NewMessage, NewTask, TaskStatus};

    fn worker() -> (tempfile::TempDir, db::Db, i64) {
        let dir = tempfile::tempdir().unwrap();
        let db = db::open_db(dir.path()).unwrap();
        db.execute("INSERT INTO agents(name, role, kind, status) VALUES('gemini-1', 'worker', 'gemini', 'busy'), ('lead', 'lead', NULL, 'busy')", []).unwrap();
        let task = db::create_task(
            &db,
            &NewTask {
                title: "Test worker",
                brief: "Test stop hooks",
                worker: "gemini-1",
                base: "abc",
                acceptance: None,
            },
        )
        .unwrap();
        db::set_current_task(&db, "gemini-1", Some(task)).unwrap();
        (dir, db, task)
    }

    #[test]
    fn worker_stop_uses_hook_output_or_preserves_the_fallback() {
        let long = "x".repeat(2100);
        for (payload, expected) in [
            ("".to_owned(), "previous output".to_owned()),
            ("{".to_owned(), "previous output".to_owned()),
            ("{}".to_owned(), "previous output".to_owned()),
            (
                r#"{"prompt_response":3}"#.to_owned(),
                "previous output".to_owned(),
            ),
            (
                serde_json::json!({"prompt_response": "Real worker output"}).to_string(),
                "Real worker output".to_owned(),
            ),
            (
                serde_json::json!({"prompt_response": long}).to_string(),
                "x".repeat(2000),
            ),
        ] {
            let (_dir, db, task) = worker();
            db.execute(
                "UPDATE agents SET last_output = 'previous output' WHERE name = 'gemini-1'",
                [],
            )
            .unwrap();
            db.execute("UPDATE tasks SET stall_nudges = 2 WHERE id = ?", [task])
                .unwrap();
            let notify = worker_stop_in_db(&db, "gemini-1", &payload).unwrap();
            assert!(notify);
            assert_eq!(
                db::get_agent(&db, "gemini-1")
                    .unwrap()
                    .unwrap()
                    .last_output
                    .as_deref(),
                Some(expected.as_str())
            );
            let messages = undelivered(&db, LEAD).unwrap();
            assert_eq!(messages.len(), 1);
            assert!(messages[0]
                .body
                .ends_with(&super::super::worker::prefix(&expected, 600)));
        }
    }

    #[test]
    fn worker_stop_returns_reminders_then_one_stall_without_typing() {
        let (_dir, db, task) = worker();
        for count in 1..=2 {
            let notify = worker_stop_in_db(&db, "gemini-1", "").unwrap();
            assert!(!notify);
            assert_eq!(undelivered(&db, "gemini-1").unwrap().len(), 1);
            let reminders = db::read_inbox(&db, "gemini-1").unwrap();
            assert_eq!(reminders.len(), 1);
            assert_eq!(reminders[0].kind, "reminder");
            assert!(reminders[0].body.contains("report_done / report_blocked"));
            assert!(undelivered(&db, "gemini-1").unwrap().is_empty());
            let agent = db::get_agent(&db, "gemini-1").unwrap().unwrap();
            assert_eq!(agent.status, AgentStatus::Idle);
            assert_eq!(
                db::get_task(&db, task).unwrap().unwrap().stall_nudges,
                count
            );
        }
        let notify = worker_stop_in_db(&db, "gemini-1", "").unwrap();
        assert!(notify);
        let lead = undelivered(&db, LEAD).unwrap();
        assert_eq!(lead.len(), 1);
        assert_eq!(lead[0].kind, "worker_stalled");
        assert_eq!(lead[0].task_id, Some(task));
        assert_eq!(
            db::get_agent(&db, "gemini-1").unwrap().unwrap().status,
            AgentStatus::Idle
        );
        let notify = worker_stop_in_db(&db, "gemini-1", "").unwrap();
        assert!(!notify);
        assert_eq!(undelivered(&db, LEAD).unwrap().len(), 1);
        worker_busy_in_db(&db, "gemini-1").unwrap();
        assert_eq!(
            db::get_agent(&db, "gemini-1").unwrap().unwrap().status,
            AgentStatus::Busy
        );
    }

    #[test]
    fn worker_stop_leaves_pending_notices_unclaimed_and_idle_for_delivery() {
        let (_dir, db, task) = worker();
        db::post_message(
            &db,
            &NewMessage {
                from: LEAD,
                to: "gemini-1",
                kind: "task_amended",
                task_id: Some(task),
                body: "Updated requirements",
            },
        )
        .unwrap();
        let notify = worker_stop_in_db(&db, "gemini-1", "").unwrap();
        assert!(!notify);
        assert_eq!(db::get_task(&db, task).unwrap().unwrap().stall_nudges, 0);
        assert_eq!(undelivered(&db, "gemini-1").unwrap().len(), 1);
        assert_eq!(
            db::get_agent(&db, "gemini-1").unwrap().unwrap().status,
            AgentStatus::Idle
        );
        let messages = db::read_inbox(&db, "gemini-1").unwrap();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].kind, "task_amended");
        assert_eq!(
            db::get_agent(&db, LEAD).unwrap().unwrap().status,
            AgentStatus::Busy
        );
    }

    #[test]
    fn worker_stop_is_idle_after_reporting_and_rejects_non_workers() {
        let (_dir, db, task) = worker();
        for status in [TaskStatus::Done, TaskStatus::Blocked, TaskStatus::Cancelled] {
            db.execute(
                "UPDATE tasks SET status = ? WHERE id = ?",
                rusqlite::params![status.as_str(), task],
            )
            .unwrap();
            let notify = worker_stop_in_db(&db, "gemini-1", "").unwrap();
            assert!(!notify);
            assert_eq!(
                db::get_agent(&db, "gemini-1").unwrap().unwrap().status,
                AgentStatus::Idle
            );
        }
        for name in [LEAD, "missing"] {
            assert!(worker_stop_in_db(&db, name, "").is_err());
            assert!(worker_busy_in_db(&db, name).is_err());
        }
        assert_eq!(
            db::get_agent(&db, LEAD).unwrap().unwrap().status,
            AgentStatus::Busy
        );
        assert!(undelivered(&db, LEAD).unwrap().is_empty());
    }
}
