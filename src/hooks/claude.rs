use crate::core::{
    context::ctx,
    db::{mark_delivered, set_agent_status, undelivered, AgentStatus},
    delivery::{summarize, LEAD},
};
use std::io::{Read, Write};

fn read_stdin() {
    let _ = std::io::stdin().read_to_string(&mut String::new());
}

pub fn claude_stop() -> anyhow::Result<()> {
    read_stdin();
    let c = ctx()?;
    let _ = crate::core::progress::write_progress(&c.dir, &c.db());
    let db = c.db();
    let messages = undelivered(&db, LEAD)?;
    if !messages.is_empty() {
        mark_delivered(&db, &messages.iter().map(|m| m.id).collect::<Vec<_>>())?;
        set_agent_status(&db, LEAD, AgentStatus::Busy)?;
        let result =
            serde_json::json!({ "decision": "block", "reason": summarize(&messages, true) });
        std::io::stdout().write_all(result.to_string().as_bytes())?;
        return Ok(());
    }
    set_agent_status(&db, LEAD, AgentStatus::Idle)?;
    Ok(())
}

pub fn claude_busy() -> anyhow::Result<()> {
    read_stdin();
    set_agent_status(&ctx()?.db(), LEAD, AgentStatus::Busy)?;
    Ok(())
}
