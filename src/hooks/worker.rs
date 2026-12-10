use crate::core::{
    db::{self, Db, NewMessage, TaskUpdate, WORKING_TASK_STATUSES},
    delivery::{BUS, LEAD},
};
use rusqlite::params;

const MAX_REMINDERS: i64 = 2;

pub(super) fn prefix(s: &str, length: usize) -> String {
    String::from_utf16_lossy(&s.encode_utf16().take(length).collect::<Vec<_>>())
}

fn require_worker(db: &Db, agent: &str) -> anyhow::Result<()> {
    anyhow::ensure!(
        db::get_agent(db, agent)?.is_some_and(|a| a.role == "worker"),
        "No worker named '{agent}'."
    );
    Ok(())
}

pub(super) fn worker_busy_in_db(db: &Db, agent: &str) -> anyhow::Result<()> {
    require_worker(db, agent)?;
    db::set_agent_status(db, agent, db::AgentStatus::Busy)
}

/// Keep the transaction open so Claude can claim notices before committing its Stop response.
pub(super) fn turn_end_transaction<'a>(
    db: &'a Db,
    agent: &str,
    payload: &str,
    output_field: &str,
) -> anyhow::Result<(rusqlite::Transaction<'a>, bool)> {
    let last = serde_json::from_str::<serde_json::Value>(payload)
        .ok()
        .and_then(|data| {
            data.get(output_field)
                .and_then(serde_json::Value::as_str)
                .map(|last| prefix(last, 2000))
        });
    let tx = rusqlite::Transaction::new_unchecked(db, rusqlite::TransactionBehavior::Immediate)?;
    require_worker(&tx, agent)?;
    let notify = turn_end(&tx, agent, last.as_deref())?;
    Ok((tx, notify))
}

pub(super) fn turn_end(db: &Db, agent: &str, last: Option<&str>) -> anyhow::Result<bool> {
    let Some(a) = db::get_agent(db, agent)?.filter(|a| a.role == "worker") else {
        return Ok(false);
    };
    let last = last.unwrap_or(a.last_output.as_deref().unwrap_or_default());
    db.execute("UPDATE agents SET status = 'idle', last_output = ?, updated_at = datetime('now') WHERE name = ?", params![last, agent])?;
    let task = a
        .current_task
        .filter(|id| *id != 0)
        .map(|id| db::get_task(db, id))
        .transpose()?
        .flatten();
    let pending_undelivered = !db::undelivered(db, agent)?.is_empty();
    let mut notify_lead = false;
    if let Some(t) =
        task.filter(|t| WORKING_TASK_STATUSES.contains(&t.status) && !pending_undelivered)
    {
        if t.stall_nudges < MAX_REMINDERS {
            db::update_task(
                db,
                t.id,
                &TaskUpdate {
                    stall_nudges: Some(t.stall_nudges + 1),
                    ..Default::default()
                },
            )?;
            db::post_message(
                db,
                &NewMessage {
                    from: BUS,
                    to: agent,
                    kind: "reminder",
                    task_id: Some(t.id),
                    body: if t.kind.as_deref() == Some("review") {
                        "You ended your turn without report_review / report_blocked."
                    } else {
                        "You ended your turn without report_done / report_blocked."
                    },
                },
            )?;
        } else if t.stall_nudges == MAX_REMINDERS {
            db::update_task(
                db,
                t.id,
                &TaskUpdate {
                    stall_nudges: Some(t.stall_nudges + 1),
                    ..Default::default()
                },
            )?;
            let excerpt = prefix(last, 600);
            let excerpt = if excerpt.is_empty() {
                "(empty)"
            } else {
                &excerpt
            };
            db::post_message(
                db,
                &NewMessage {
                    from: agent,
                    to: LEAD,
                    kind: "worker_stalled",
                    task_id: Some(t.id),
                    body: &format!(
                        "{agent} stopped without reporting task #{}. Its last output: {excerpt}",
                        t.id
                    ),
                },
            )?;
            notify_lead = true;
        }
    }
    Ok(notify_lead)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn review_reminder_names_report_review() {
        let dir = tempfile::tempdir().unwrap();
        let db = db::open_db(dir.path()).unwrap();
        db.execute(
            "INSERT INTO agents(name, role) VALUES ('codex-1', 'worker')",
            [],
        )
        .unwrap();
        let id = db::create_task(
            &db,
            &db::NewTask {
                title: "Review",
                brief: "Read only",
                acceptance: None,
                worker: "codex-1",
                base: "snapshot",
            },
        )
        .unwrap();
        db::update_task(
            &db,
            id,
            &TaskUpdate {
                kind: Some("review".into()),
                ..Default::default()
            },
        )
        .unwrap();
        db::set_current_task(&db, "codex-1", Some(id)).unwrap();
        assert!(!turn_end(&db, "codex-1", None).unwrap());
        let messages = db::undelivered(&db, "codex-1").unwrap();
        assert_eq!(messages.len(), 1);
        assert_eq!(
            messages[0].body,
            "You ended your turn without report_review / report_blocked."
        );
    }
}
