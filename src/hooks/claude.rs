use crate::core::{
    context::ctx,
    db::{mark_delivered, set_agent_status, undelivered, AgentStatus},
    delivery::{summarize, LEAD},
};
use std::io::{Read, Write};

fn read_stdin() {
    let _ = std::io::stdin().read_to_string(&mut String::new());
}

/// One IMMEDIATE transaction: `deliver` skips a busy lead, so a message posted between the
/// inbox read and the idle update would otherwise wait with nobody left to wake the lead.
fn lead_stop_in_db(db: &crate::core::db::Db) -> anyhow::Result<Option<serde_json::Value>> {
    let tx = rusqlite::Transaction::new_unchecked(db, rusqlite::TransactionBehavior::Immediate)?;
    let messages = undelivered(&tx, LEAD)?;
    let result = if messages.is_empty() {
        set_agent_status(&tx, LEAD, AgentStatus::Idle)?;
        None
    } else {
        mark_delivered(&tx, &messages.iter().map(|m| m.id).collect::<Vec<_>>())?;
        set_agent_status(&tx, LEAD, AgentStatus::Busy)?;
        Some(serde_json::json!({ "decision": "block", "reason": summarize(&messages, true) }))
    };
    tx.commit()?;
    Ok(result)
}

pub fn claude_stop() -> anyhow::Result<()> {
    read_stdin();
    let c = ctx()?;
    let _ = crate::core::progress::write_progress(&c.dir, &c.db());
    if let Some(result) = lead_stop_in_db(&c.db())? {
        std::io::stdout().write_all(result.to_string().as_bytes())?;
    }
    Ok(())
}

pub fn claude_busy() -> anyhow::Result<()> {
    read_stdin();
    set_agent_status(&ctx()?.db(), LEAD, AgentStatus::Busy)?;
    Ok(())
}

fn worker_stop_in_db(
    db: &crate::core::db::Db,
    agent: &str,
    payload: &str,
) -> anyhow::Result<(bool, Option<serde_json::Value>)> {
    let last = serde_json::from_str::<serde_json::Value>(payload)
        .ok()
        .and_then(|data| {
            data.get("last_assistant_message")
                .and_then(serde_json::Value::as_str)
                .map(|last| super::worker::prefix(last, 2000))
        });
    let tx = rusqlite::Transaction::new_unchecked(db, rusqlite::TransactionBehavior::Immediate)?;
    anyhow::ensure!(
        crate::core::db::get_agent(&tx, agent)?.is_some_and(|a| a.role == "worker"),
        "No worker named '{agent}'."
    );
    let notify = super::worker::turn_end(&tx, agent, last.as_deref())?;
    let messages = undelivered(&tx, agent)?;
    let result = if messages.is_empty() {
        None
    } else {
        mark_delivered(&tx, &messages.iter().map(|m| m.id).collect::<Vec<_>>())?;
        set_agent_status(&tx, agent, AgentStatus::Busy)?;
        Some(serde_json::json!({"decision": "block", "reason": summarize(&messages, false)}))
    };
    tx.commit()?;
    Ok((notify, result))
}

pub async fn claude_worker_stop(agent: &str) -> anyhow::Result<()> {
    let mut payload = String::new();
    let _ = std::io::stdin().read_to_string(&mut payload);
    let c = ctx()?;
    let (notify, result) = worker_stop_in_db(&c.db(), agent, &payload)?;
    if let Some(result) = result {
        std::io::stdout().write_all(result.to_string().as_bytes())?;
    }
    if notify {
        crate::core::delivery::deliver(LEAD).await?;
    }
    Ok(())
}

fn worker_busy_in_db(db: &crate::core::db::Db, agent: &str) -> anyhow::Result<()> {
    anyhow::ensure!(
        crate::core::db::get_agent(db, agent)?.is_some_and(|a| a.role == "worker"),
        "No worker named '{agent}'."
    );
    set_agent_status(db, agent, AgentStatus::Busy)
}

pub fn claude_worker_busy(agent: &str) -> anyhow::Result<()> {
    read_stdin();
    worker_busy_in_db(&ctx()?.db(), agent)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::db::{self, NewMessage, NewTask, TaskStatus};

    fn worker() -> (tempfile::TempDir, db::Db, i64) {
        let dir = tempfile::tempdir().unwrap();
        let db = db::open_db(dir.path()).unwrap();
        db.execute("INSERT INTO agents(name, role, kind, status) VALUES('claude-1', 'worker', 'claude', 'busy'), ('lead', 'lead', NULL, 'busy')", []).unwrap();
        let task = db::create_task(
            &db,
            &NewTask {
                title: "Test worker",
                brief: "Test stop hooks",
                worker: "claude-1",
                base: "abc",
                acceptance: None,
            },
        )
        .unwrap();
        db::set_current_task(&db, "claude-1", Some(task)).unwrap();
        (dir, db, task)
    }

    #[test]
    fn lead_stop_blocks_on_waiting_messages_else_goes_idle() {
        let (_dir, db, task) = worker();
        assert!(lead_stop_in_db(&db).unwrap().is_none());
        assert_eq!(
            db::get_agent(&db, LEAD).unwrap().unwrap().status,
            AgentStatus::Idle
        );
        db::post_message(
            &db,
            &NewMessage {
                from: "claude-1",
                to: LEAD,
                kind: "task_done",
                task_id: Some(task),
                body: "Finished",
            },
        )
        .unwrap();
        let block = lead_stop_in_db(&db).unwrap().unwrap();
        assert_eq!(block["decision"], "block");
        assert!(block["reason"]
            .as_str()
            .unwrap()
            .starts_with(&format!("[agent-bus] claude-1 finished task #{task}.")));
        assert!(undelivered(&db, LEAD).unwrap().is_empty());
        assert_eq!(
            db::get_agent(&db, LEAD).unwrap().unwrap().status,
            AgentStatus::Busy
        );
        // Delivery is not reading: wait_for_tasks / read_inbox still see the message.
        assert_eq!(db::read_inbox(&db, LEAD).unwrap().len(), 1);
        assert!(lead_stop_in_db(&db).unwrap().is_none());
        assert_eq!(
            db::get_agent(&db, LEAD).unwrap().unwrap().status,
            AgentStatus::Idle
        );
    }

    #[test]
    fn lead_stop_waits_for_a_concurrent_writer_instead_of_stranding_its_message() {
        let (dir, db, task) = worker();
        // Another process (a worker's report_done) holds the write lock and posts a message.
        let other = db::open_db(dir.path()).unwrap();
        other.execute_batch("BEGIN IMMEDIATE").unwrap();
        db::post_message(
            &other,
            &NewMessage {
                from: "claude-1",
                to: LEAD,
                kind: "task_done",
                task_id: Some(task),
                body: "Finished",
            },
        )
        .unwrap();
        let writer = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(300));
            other.execute_batch("COMMIT").unwrap();
        });
        // The hook must queue behind the writer and then see its message, not go idle around it.
        let block = lead_stop_in_db(&db).unwrap();
        writer.join().unwrap();
        assert!(block.is_some());
        assert!(undelivered(&db, LEAD).unwrap().is_empty());
        assert_eq!(
            db::get_agent(&db, LEAD).unwrap().unwrap().status,
            AgentStatus::Busy
        );
    }

    #[test]
    fn worker_stop_uses_hook_output_or_preserves_the_fallback() {
        let long = "x".repeat(2100);
        for (payload, expected) in [
            ("".to_owned(), "previous output".to_owned()),
            ("{".to_owned(), "previous output".to_owned()),
            ("{}".to_owned(), "previous output".to_owned()),
            (
                r#"{"last_assistant_message":3}"#.to_owned(),
                "previous output".to_owned(),
            ),
            (
                serde_json::json!({"last_assistant_message": "Real worker output"}).to_string(),
                "Real worker output".to_owned(),
            ),
            (
                serde_json::json!({"last_assistant_message": long}).to_string(),
                "x".repeat(2000),
            ),
        ] {
            let (_dir, db, task) = worker();
            db.execute(
                "UPDATE agents SET last_output = 'previous output' WHERE name = 'claude-1'",
                [],
            )
            .unwrap();
            db.execute("UPDATE tasks SET stall_nudges = 2 WHERE id = ?", [task])
                .unwrap();
            let (notify, block) = worker_stop_in_db(&db, "claude-1", &payload).unwrap();
            assert!(notify);
            assert!(block.is_none());
            assert_eq!(
                db::get_agent(&db, "claude-1")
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
            let (notify, block) = worker_stop_in_db(&db, "claude-1", "").unwrap();
            assert!(!notify);
            let block = block.unwrap();
            assert_eq!(block["decision"], "block");
            assert_eq!(
                block["reason"],
                format!("[agent-bus] reminder about task #{task}. Call get_task now.")
            );
            let reminders = db::read_inbox(&db, "claude-1").unwrap();
            assert_eq!(reminders.len(), 1);
            assert_eq!(reminders[0].kind, "reminder");
            assert!(reminders[0].body.contains("report_done / report_blocked"));
            assert!(undelivered(&db, "claude-1").unwrap().is_empty());
            let agent = db::get_agent(&db, "claude-1").unwrap().unwrap();
            assert_eq!(agent.status, AgentStatus::Busy);
            assert_eq!(
                db::get_task(&db, task).unwrap().unwrap().stall_nudges,
                count
            );
        }
        let (notify, block) = worker_stop_in_db(&db, "claude-1", "").unwrap();
        assert!(notify);
        assert!(block.is_none());
        let lead = undelivered(&db, LEAD).unwrap();
        assert_eq!(lead.len(), 1);
        assert_eq!(lead[0].kind, "worker_stalled");
        assert_eq!(lead[0].task_id, Some(task));
        assert_eq!(
            db::get_agent(&db, "claude-1").unwrap().unwrap().status,
            AgentStatus::Idle
        );
        let (notify, block) = worker_stop_in_db(&db, "claude-1", "").unwrap();
        assert!(!notify);
        assert!(block.is_none());
        assert_eq!(undelivered(&db, LEAD).unwrap().len(), 1);
        worker_busy_in_db(&db, "claude-1").unwrap();
        assert_eq!(
            db::get_agent(&db, "claude-1").unwrap().unwrap().status,
            AgentStatus::Busy
        );
    }

    #[test]
    fn worker_stop_delivers_pending_messages_without_reading_or_nudging() {
        let (_dir, db, task) = worker();
        db::post_message(
            &db,
            &NewMessage {
                from: LEAD,
                to: "claude-1",
                kind: "task_amended",
                task_id: Some(task),
                body: "Updated requirements",
            },
        )
        .unwrap();
        let (notify, block) = worker_stop_in_db(&db, "claude-1", "").unwrap();
        assert!(!notify);
        let reason = block.unwrap()["reason"].as_str().unwrap().to_owned();
        assert!(reason.contains("Call get_task now."));
        assert_eq!(db::get_task(&db, task).unwrap().unwrap().stall_nudges, 0);
        assert!(undelivered(&db, "claude-1").unwrap().is_empty());
        let messages = db::read_inbox(&db, "claude-1").unwrap();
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
            let (notify, block) = worker_stop_in_db(&db, "claude-1", "").unwrap();
            assert!(!notify);
            assert!(block.is_none());
            assert_eq!(
                db::get_agent(&db, "claude-1").unwrap().unwrap().status,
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
