use crate::core::db::{self, Db};
pub(super) use crate::core::turns::{prefix, turn_end};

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
