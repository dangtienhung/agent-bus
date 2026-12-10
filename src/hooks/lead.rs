use crate::core::{
    context::ctx,
    db::{self, AgentStatus, Db},
    delivery::{deliver, LEAD},
};
use rusqlite::{Transaction, TransactionBehavior};

fn lead_turn_end_in_db(db: &Db) -> anyhow::Result<()> {
    let tx = Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
    tx.execute(
        "UPDATE agents SET status = 'idle', updated_at = datetime('now') WHERE name = ? AND status != 'stopped'",
        [LEAD],
    )?;
    tx.commit()?;
    Ok(())
}

pub async fn lead_turn_end() -> anyhow::Result<()> {
    let c = ctx()?;
    let _ = crate::core::progress::write_progress(&c.dir, &c.db());
    lead_turn_end_in_db(&c.db())?;
    deliver(LEAD).await?;
    Ok(())
}

pub fn lead_busy() -> anyhow::Result<()> {
    db::set_agent_status(&ctx()?.db(), LEAD, AgentStatus::Busy)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::db::{undelivered, NewMessage};

    #[test]
    fn turn_end_sets_idle_without_reviving_stopped_leads_or_claiming_notices() {
        let dir = tempfile::tempdir().unwrap();
        let db = db::open_db(dir.path()).unwrap();
        db.execute(
            "INSERT INTO agents(name,role,status) VALUES('lead','lead','busy')",
            [],
        )
        .unwrap();
        db::post_message(
            &db,
            &NewMessage {
                from: "codex-1",
                to: LEAD,
                kind: "message",
                task_id: None,
                body: "Waiting",
            },
        )
        .unwrap();
        for (before, expected) in [
            (AgentStatus::Busy, AgentStatus::Idle),
            (AgentStatus::Idle, AgentStatus::Idle),
            (AgentStatus::Stopped, AgentStatus::Stopped),
        ] {
            db::set_agent_status(&db, LEAD, before).unwrap();
            lead_turn_end_in_db(&db).unwrap();
            assert_eq!(db::get_agent(&db, LEAD).unwrap().unwrap().status, expected);
            assert_eq!(undelivered(&db, LEAD).unwrap().len(), 1);
        }
    }

    #[test]
    fn turn_end_waits_for_a_concurrent_writer_and_leaves_its_notice_for_delivery() {
        let dir = tempfile::tempdir().unwrap();
        let db = db::open_db(dir.path()).unwrap();
        db.execute(
            "INSERT INTO agents(name,role,status) VALUES('lead','lead','busy')",
            [],
        )
        .unwrap();
        let other = db::open_db(dir.path()).unwrap();
        other.execute_batch("BEGIN IMMEDIATE").unwrap();
        db::post_message(
            &other,
            &NewMessage {
                from: "codex-1",
                to: LEAD,
                kind: "message",
                task_id: None,
                body: "Concurrent message",
            },
        )
        .unwrap();
        let writer = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(300));
            other.execute_batch("COMMIT").unwrap();
        });
        lead_turn_end_in_db(&db).unwrap();
        writer.join().unwrap();
        assert_eq!(
            db::get_agent(&db, LEAD).unwrap().unwrap().status,
            AgentStatus::Idle
        );
        let waiting = undelivered(&db, LEAD).unwrap();
        assert_eq!(waiting.len(), 1);
        assert_eq!(waiting[0].body, "Concurrent message");
    }
}
