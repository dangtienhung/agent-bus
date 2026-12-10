use crate::commands::args::opt;
use crate::core::{
    context::ctx,
    db::{get_meta, set_agent_status, set_meta, AgentStatus},
    delivery::{deliver, LEAD},
    workers::report_worker_stopped,
};
use crate::hooks::{
    claude::{claude_busy, claude_stop, claude_worker_busy, claude_worker_stop},
    codex::codex_notify,
    gemini::{gemini_worker_busy, gemini_worker_stop},
    generic::{hook_agent, worker_busy, worker_stop},
    lead::{lead_busy, lead_turn_end},
};
use rusqlite::params;
use std::io::Read;

pub async fn hook(args: &[String]) -> anyhow::Result<()> {
    match args.first().map(String::as_str) {
        Some("codex-notify") => {
            codex_notify(
                &opt(args, "--agent", None).unwrap_or_default(),
                args.last().map(String::as_str).unwrap_or_default(),
            )
            .await
        }
        Some("claude-worker-stop" | "claude-worker-busy") => {
            let agent = opt(args, "--agent", None)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    anyhow::anyhow!("--agent NAME is required for a Claude worker hook.")
                })?;
            if args[0] == "claude-worker-stop" {
                claude_worker_stop(&agent).await
            } else {
                claude_worker_busy(&agent)
            }
        }
        Some("gemini-worker-stop" | "gemini-worker-busy") => {
            let agent = opt(args, "--agent", None)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    anyhow::anyhow!("--agent NAME is required for a Gemini worker hook.")
                })?;
            if args[0] == "gemini-worker-stop" {
                gemini_worker_stop(&agent).await
            } else {
                gemini_worker_busy(&agent)
            }
        }
        Some("gemini-lead-stop" | "gemini-lead-busy") => {
            let _ = std::io::stdin().read_to_string(&mut String::new());
            if args[0] == "gemini-lead-stop" {
                lead_turn_end().await
            } else {
                lead_busy()
            }
        }
        Some("worker-stop" | "worker-busy") => {
            let agent = hook_agent(opt(args, "--agent", None), std::env::var("AGENT_NAME").ok())?;
            if args[0] == "worker-stop" {
                worker_stop(&agent, opt(args, "--output-field", None).as_deref()).await
            } else {
                worker_busy(&agent)
            }
        }
        Some("claude-stop") => claude_stop(),
        Some("claude-busy") => claude_busy(),
        kind => anyhow::bail!("Unknown hook: {}", kind.unwrap_or("undefined")),
    }
}

pub fn register_lead(args: &[String]) -> anyhow::Result<()> {
    let pane = opt(args, "--pane", None);
    let c = ctx()?;
    {
        let db = c.db();
        db.execute("INSERT INTO agents(name, role, pane_id, status) VALUES(?, 'lead', ?, 'idle')
       ON CONFLICT(name) DO UPDATE SET pane_id = excluded.pane_id, status = 'idle', updated_at = datetime('now')", params![LEAD, pane])?;
        if let Some(pane) = pane.as_deref().filter(|s| !s.is_empty()) {
            set_meta(&db, "lead_pane", pane)?;
        }
    }
    if let Some(pane) = pane.as_deref().filter(|s| !s.is_empty()) {
        let kind = get_meta(&c.db(), "lead_kind")?.unwrap_or_else(|| "claude".into());
        c.tmux.label(pane, &format!("lead ({kind})"));
    }
    Ok(())
}

pub async fn mark_stopped(args: &[String]) -> anyhow::Result<()> {
    let name = args.first().map(String::as_str).unwrap_or_default();
    set_agent_status(&ctx()?.db(), name, AgentStatus::Stopped)?;
    if name != LEAD && report_worker_stopped(name)? {
        deliver(LEAD).await?;
    }
    Ok(())
}
