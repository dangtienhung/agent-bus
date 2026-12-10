//! Agent-agnostic turn hooks for worker CLIs configured from agent-bus.toml.
//! They print nothing: a generic CLI's hook output semantics are unknown.
use super::worker::{turn_end_transaction, worker_busy_in_db};
use crate::core::{
    context::ctx,
    db::Db,
    delivery::{deliver, LEAD},
};
use std::io::Read;

/// `--agent` wins; otherwise the `AGENT_NAME` exported by the worker's launch script.
pub fn hook_agent(flag: Option<String>, env: Option<String>) -> anyhow::Result<String> {
    flag.or(env).filter(|name| !name.is_empty()).ok_or_else(|| {
        anyhow::anyhow!("--agent NAME (or AGENT_NAME) is required for a worker hook.")
    })
}

/// Without an output field the payload is empty, so the previous `last_output` is kept.
fn worker_stop_in_db(
    db: &Db,
    agent: &str,
    payload: &str,
    output_field: Option<&str>,
) -> anyhow::Result<bool> {
    let (tx, notify) = turn_end_transaction(db, agent, payload, output_field.unwrap_or_default())?;
    tx.commit()?;
    Ok(notify)
}

pub async fn worker_stop(agent: &str, output_field: Option<&str>) -> anyhow::Result<()> {
    let mut payload = String::new();
    // Read stdin only on request: a CLI may leave a terminal attached and never close it.
    if output_field.is_some() {
        let _ = std::io::stdin().read_to_string(&mut payload);
    }
    let notify = worker_stop_in_db(&ctx()?.db(), agent, &payload, output_field)?;
    let worker_delivery = deliver(agent).await;
    if notify {
        deliver(LEAD).await?;
    }
    worker_delivery?;
    Ok(())
}

pub fn worker_busy(agent: &str) -> anyhow::Result<()> {
    worker_busy_in_db(&ctx()?.db(), agent)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::db::{self, undelivered, AgentStatus, NewMessage, NewTask};

    fn worker() -> (tempfile::TempDir, db::Db, i64) {
        let dir = tempfile::tempdir().unwrap();
        let db = db::open_db(dir.path()).unwrap();
        db.execute("INSERT INTO agents(name, role, kind, status, last_output) VALUES('opencode-1', 'worker', 'opencode', 'busy', 'previous output'), ('lead', 'lead', NULL, 'busy', NULL)", []).unwrap();
        let task = db::create_task(
            &db,
            &NewTask {
                title: "Test worker",
                brief: "Test generic hooks",
                worker: "opencode-1",
                base: "abc",
                acceptance: None,
            },
        )
        .unwrap();
        db::set_current_task(&db, "opencode-1", Some(task)).unwrap();
        (dir, db, task)
    }

    fn last_output(db: &db::Db) -> Option<String> {
        db::get_agent(db, "opencode-1")
            .unwrap()
            .unwrap()
            .last_output
    }

    #[test]
    fn agent_comes_from_the_flag_then_the_environment() {
        assert_eq!(
            hook_agent(Some("a-1".into()), Some("b-1".into())).unwrap(),
            "a-1"
        );
        assert_eq!(hook_agent(None, Some("b-1".into())).unwrap(), "b-1");
        for env in [None, Some(String::new())] {
            assert!(hook_agent(None, env)
                .unwrap_err()
                .to_string()
                .contains("--agent NAME"));
        }
    }

    #[test]
    fn stop_without_output_field_keeps_previous_output() {
        let (_dir, db, _) = worker();
        // A payload is ignored when no field names the output.
        let payload = serde_json::json!({"output": "ignored"}).to_string();
        worker_stop_in_db(&db, "opencode-1", &payload, None).unwrap();
        assert_eq!(last_output(&db).as_deref(), Some("previous output"));
        assert_eq!(
            db::get_agent(&db, "opencode-1").unwrap().unwrap().status,
            AgentStatus::Idle
        );
    }

    #[test]
    fn stop_with_output_field_records_that_field() {
        let long = "y".repeat(2100);
        for (payload, expected) in [
            ("".to_owned(), "previous output".to_owned()),
            ("{".to_owned(), "previous output".to_owned()),
            (r#"{"other":"x"}"#.to_owned(), "previous output".to_owned()),
            (r#"{"output":3}"#.to_owned(), "previous output".to_owned()),
            (
                serde_json::json!({"output": "Real output"}).to_string(),
                "Real output".to_owned(),
            ),
            (
                serde_json::json!({"output": long}).to_string(),
                "y".repeat(2000),
            ),
        ] {
            let (_dir, db, _) = worker();
            worker_stop_in_db(&db, "opencode-1", &payload, Some("output")).unwrap();
            assert_eq!(last_output(&db).as_deref(), Some(expected.as_str()));
        }
    }

    #[test]
    fn stop_sends_reminders_then_one_stall_to_the_lead() {
        let (_dir, db, task) = worker();
        for count in 1..=2 {
            assert!(!worker_stop_in_db(&db, "opencode-1", "", None).unwrap());
            let reminders = db::read_inbox(&db, "opencode-1").unwrap();
            assert_eq!(reminders.len(), 1);
            assert_eq!(reminders[0].kind, "reminder");
            assert!(reminders[0].body.contains("report_done / report_blocked"));
            assert_eq!(
                db::get_agent(&db, "opencode-1").unwrap().unwrap().status,
                AgentStatus::Idle
            );
            assert_eq!(
                db::get_task(&db, task).unwrap().unwrap().stall_nudges,
                count
            );
        }
        assert!(worker_stop_in_db(&db, "opencode-1", "", None).unwrap());
        let lead = undelivered(&db, LEAD).unwrap();
        assert_eq!(lead.len(), 1);
        assert_eq!(lead[0].kind, "worker_stalled");
        assert_eq!(lead[0].task_id, Some(task));
        assert!(lead[0].body.contains("previous output"));
        assert!(!worker_stop_in_db(&db, "opencode-1", "", None).unwrap());
        assert_eq!(undelivered(&db, LEAD).unwrap().len(), 1);
    }

    #[test]
    fn stop_leaves_pending_notices_for_delivery() {
        let (_dir, db, task) = worker();
        db::post_message(
            &db,
            &NewMessage {
                from: LEAD,
                to: "opencode-1",
                kind: "task_amended",
                task_id: Some(task),
                body: "Updated requirements",
            },
        )
        .unwrap();
        assert!(!worker_stop_in_db(&db, "opencode-1", "", None).unwrap());
        assert_eq!(db::get_task(&db, task).unwrap().unwrap().stall_nudges, 0);
        let pending = undelivered(&db, "opencode-1").unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].kind, "task_amended");
    }

    #[test]
    fn busy_marks_the_worker_and_unknown_agents_error() {
        let (_dir, db, _) = worker();
        worker_stop_in_db(&db, "opencode-1", "", None).unwrap();
        worker_busy_in_db(&db, "opencode-1").unwrap();
        assert_eq!(
            db::get_agent(&db, "opencode-1").unwrap().unwrap().status,
            AgentStatus::Busy
        );
        for name in [LEAD, "missing"] {
            assert!(worker_stop_in_db(&db, name, "", None).is_err());
            assert!(worker_busy_in_db(&db, name).is_err());
        }
        assert_eq!(
            db::get_agent(&db, LEAD).unwrap().unwrap().status,
            AgentStatus::Busy
        );
        assert!(undelivered(&db, LEAD).unwrap().is_empty());
    }
}
