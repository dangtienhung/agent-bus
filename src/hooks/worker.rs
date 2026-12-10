use crate::core::{
    db::{self, Db, NewMessage, TaskUpdate, WORKING_TASK_STATUSES},
    delivery::{BUS, LEAD},
};
use rusqlite::params;

const MAX_REMINDERS: i64 = 2;

pub(super) fn prefix(s: &str, length: usize) -> String {
    String::from_utf16_lossy(&s.encode_utf16().take(length).collect::<Vec<_>>())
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
                    body: "You ended your turn without report_done / report_blocked.",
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
