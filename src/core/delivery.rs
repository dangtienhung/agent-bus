use crate::core::{
    context::ctx,
    db::{
        get_agent, mark_delivered, set_agent_status, undelivered, unmark_delivered, AgentStatus,
        Message, TASK_NOTICE_KINDS,
    },
};
use rusqlite::{Transaction, TransactionBehavior};

pub const LEAD: &str = "lead";
pub const BUS: &str = "agent-bus";
pub const STEER_KINDS: &[&str] = &["task_amended", "task_cancelled", "message"];

fn describe(message: &Message) -> String {
    let task = message
        .task_id
        .filter(|id| *id != 0)
        .map(|id| format!(" task #{id}"))
        .unwrap_or_default();
    if message.kind == "review_done" {
        return format!(
            "{} finished review #{}",
            message.from_agent,
            message.task_id.unwrap_or_default()
        );
    }
    let description = match message.kind.as_str() {
        "task_done" => format!("{} finished", message.from_agent),
        "task_blocked" => format!("{} is blocked on", message.from_agent),
        "worker_stalled" => format!("{} stopped without reporting", message.from_agent),
        "worker_not_started" => format!("{} has not started", message.from_agent),
        "worker_silent" => format!("{} went silent on", message.from_agent),
        "run_over_budget" => "the run is over its time budget".into(),
        "task_over_budget" => format!("{} is over the time budget for", message.from_agent),
        "worker_stopped" => format!("{} exited", message.from_agent),
        "task_assigned" => "new".into(),
        "changes_requested" => "review feedback for".into(),
        "reminder" => "reminder about".into(),
        "task_cancelled" => "the lead cancelled".into(),
        "task_amended" => "the lead updated the requirements of".into(),
        _ => format!("message from {}", message.from_agent),
    };
    format!("{description}{task}")
}

pub fn summarize(msgs: &[Message], for_lead: bool) -> String {
    let items = msgs.iter().map(describe).collect::<Vec<_>>().join("; ");
    if for_lead {
        return format!("[agent-bus] {items}. Call wait_for_tasks (it returns immediately) and/or read_inbox, then continue the review workflow.");
    }
    let mut calls = Vec::new();
    if msgs
        .iter()
        .any(|m| TASK_NOTICE_KINDS.contains(&m.kind.as_str()))
    {
        calls.push("get_task");
    }
    if msgs
        .iter()
        .any(|m| !TASK_NOTICE_KINDS.contains(&m.kind.as_str()))
    {
        calls.push("read_inbox");
    }
    format!("[agent-bus] {items}. Call {} now.", calls.join(" and "))
}

pub async fn deliver(name: &str) -> anyhow::Result<bool> {
    let c = ctx()?;
    let claim = claim_delivery(&c.db(), &c.tmux, name, c.steer_workers)?;
    let Some(claim) = claim else {
        return Ok(false);
    };
    if let Err(error) = c.tmux.type_text(&claim.pane, &claim.text).await {
        // Nothing reached the pane: the notices must wait for the next delivery, not vanish.
        let _ = release_delivery(&c.db(), name, &claim);
        return Err(error);
    }
    Ok(true)
}

struct Claim {
    pane: String,
    text: String,
    ids: Vec<i64>,
    was: AgentStatus,
}

/// Undo a claim whose text could not be typed: its notices are undelivered again, and an agent
/// that was idle before the claim is idle again so the next delivery can reach it.
fn release_delivery(db: &crate::core::db::Db, name: &str, claim: &Claim) -> anyhow::Result<()> {
    let transaction = Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
    unmark_delivered(&transaction, &claim.ids)?;
    if claim.was == AgentStatus::Idle {
        transaction.execute(
            "UPDATE agents SET status = 'idle', updated_at = datetime('now') WHERE name = ? AND status = 'busy'",
            [name],
        )?;
    }
    transaction.commit()?;
    Ok(())
}

fn claim_delivery(
    db: &crate::core::db::Db,
    tmux: &crate::infra::tmux::Tmux,
    name: &str,
    steer_workers: bool,
) -> anyhow::Result<Option<Claim>> {
    let transaction = Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
    let claim = (|| -> anyhow::Result<Option<Claim>> {
        let Some(agent) = get_agent(&transaction, name)? else {
            return Ok(None);
        };
        if !matches!(agent.status, AgentStatus::Idle | AgentStatus::Busy) {
            return Ok(None);
        }
        let steer = agent.status == AgentStatus::Busy;
        if steer
            && (agent.role == "lead"
                || !matches!(agent.kind.as_deref(), None | Some("codex"))
                || !steer_workers)
        {
            return Ok(None);
        }
        let mut messages = undelivered(&transaction, name)?;
        if steer {
            messages.retain(|m| STEER_KINDS.contains(&m.kind.as_str()));
        }
        if messages.is_empty() {
            return Ok(None);
        }
        if !tmux.pane_alive(agent.pane_id.as_deref()) {
            set_agent_status(&transaction, name, AgentStatus::Stopped)?;
            return Ok(None);
        }
        set_agent_status(&transaction, name, AgentStatus::Busy)?;
        let ids = messages.iter().map(|m| m.id).collect::<Vec<_>>();
        mark_delivered(&transaction, &ids)?;
        Ok(Some(Claim {
            pane: agent.pane_id.unwrap_or_default(),
            text: summarize(&messages, agent.role == "lead"),
            ids,
            was: agent.status,
        }))
    })()?;
    transaction.commit()?;
    Ok(claim)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cancellation_wakes_busy_idle_generic_workers_and_claims_the_notice_without_steering() {
        use crate::core::{
            db::{self, NewMessage},
            workers::wake_idle_generic_worker,
        };
        use std::{fs, os::unix::fs::PermissionsExt};
        let dir = tempfile::tempdir().unwrap();
        let db = db::open_db(dir.path()).unwrap();
        let fake = dir.path().join("tmux");
        fs::write(&fake, "#!/bin/sh\nprintf '%s 0\\n' \"$4\"\n").unwrap();
        fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
        let tmux = crate::infra::tmux::Tmux::new(None, fake.to_string_lossy().into_owned());
        db::set_meta(&db, "generic_agents", r#"{
            "opencode":{"command":["fake","{prompt}"],"env":{},"mcp_config":null,"turn_end":"idle","idle_after_sec":30},
            "hooked":{"command":["fake","{prompt}"],"env":{},"mcp_config":null,"turn_end":"hook","idle_after_sec":30}
        }"#).unwrap();
        for (name, kind, status, wakes) in [
            ("opencode-1", "opencode", "busy", true),
            ("old-1", "old", "busy", true),
            ("hooked-1", "hooked", "busy", false),
            ("claude-1", "claude", "busy", false),
            ("opencode-2", "opencode", "stopped", false),
        ] {
            db.execute(
                "INSERT INTO agents(name,role,kind,status,pane_id) VALUES(?,'worker',?,?,'%1')",
                rusqlite::params![name, kind, status],
            )
            .unwrap();
            let id = db::post_message(
                &db,
                &NewMessage {
                    from: LEAD,
                    to: name,
                    kind: "task_cancelled",
                    task_id: Some(5),
                    body: "Stop working",
                },
            )
            .unwrap();
            wake_idle_generic_worker(&db, name).unwrap(); // The cancel_task path before deliver.
            let claim = claim_delivery(&db, &tmux, name, false).unwrap();
            if wakes {
                let claim = claim.unwrap();
                assert_eq!(claim.was, AgentStatus::Idle);
                assert_eq!(claim.ids, [id]);
                assert!(claim.text.contains("the lead cancelled task #5"));
                assert!(undelivered(&db, name).unwrap().is_empty());
            } else {
                assert!(claim.is_none());
                assert_eq!(undelivered(&db, name).unwrap().len(), 1);
            }
        }
    }

    #[test]
    fn busy_generic_workers_hold_every_notice_without_steering() {
        use crate::core::db::{self, NewMessage};
        let dir = tempfile::tempdir().unwrap();
        let db = db::open_db(dir.path()).unwrap();
        db.execute("INSERT INTO agents(name, role, kind, status, pane_id) VALUES('opencode-1', 'worker', 'opencode', 'busy', '%missing')", []).unwrap();
        let tmux = crate::infra::tmux::Tmux::new(None, "missing-tmux-binary".into());
        for kind in STEER_KINDS
            .iter()
            .copied()
            .chain(["reminder", "task_assigned"])
        {
            db::post_message(
                &db,
                &NewMessage {
                    from: LEAD,
                    to: "opencode-1",
                    kind,
                    task_id: None,
                    body: "Wait",
                },
            )
            .unwrap();
        }
        assert!(claim_delivery(&db, &tmux, "opencode-1", true)
            .unwrap()
            .is_none());
        assert_eq!(
            undelivered(&db, "opencode-1").unwrap().len(),
            STEER_KINDS.len() + 2
        );
        assert_eq!(
            get_agent(&db, "opencode-1").unwrap().unwrap().status,
            AgentStatus::Busy
        );
    }

    #[test]
    fn busy_claude_workers_leave_messages_for_the_stop_hook() {
        use crate::core::db::{self, NewMessage};
        let dir = tempfile::tempdir().unwrap();
        let db = db::open_db(dir.path()).unwrap();
        db.execute("INSERT INTO agents(name, role, kind, status, pane_id) VALUES('claude-1', 'worker', 'claude', 'busy', '%missing')", []).unwrap();
        let tmux = crate::infra::tmux::Tmux::new(None, "missing-tmux-binary".into());
        for kind in STEER_KINDS {
            db::post_message(
                &db,
                &NewMessage {
                    from: LEAD,
                    to: "claude-1",
                    kind,
                    task_id: None,
                    body: "Wait for the Stop hook",
                },
            )
            .unwrap();
        }
        assert!(claim_delivery(&db, &tmux, "claude-1", true)
            .unwrap()
            .is_none());
        assert_eq!(
            undelivered(&db, "claude-1").unwrap().len(),
            STEER_KINDS.len()
        );
        assert_eq!(
            get_agent(&db, "claude-1").unwrap().unwrap().status,
            AgentStatus::Busy
        );
    }

    #[test]
    fn busy_gemini_workers_leave_messages_for_the_stop_hook() {
        use crate::core::db::{self, NewMessage};
        let dir = tempfile::tempdir().unwrap();
        let db = db::open_db(dir.path()).unwrap();
        db.execute("INSERT INTO agents(name, role, kind, status, pane_id) VALUES('gemini-1', 'worker', 'gemini', 'busy', '%missing')", []).unwrap();
        let tmux = crate::infra::tmux::Tmux::new(None, "missing-tmux-binary".into());
        for kind in STEER_KINDS {
            db::post_message(
                &db,
                &NewMessage {
                    from: LEAD,
                    to: "gemini-1",
                    kind,
                    task_id: None,
                    body: "Wait for the Stop hook",
                },
            )
            .unwrap();
        }
        assert!(claim_delivery(&db, &tmux, "gemini-1", true)
            .unwrap()
            .is_none());
        assert_eq!(
            undelivered(&db, "gemini-1").unwrap().len(),
            STEER_KINDS.len()
        );
        assert_eq!(
            get_agent(&db, "gemini-1").unwrap().unwrap().status,
            AgentStatus::Busy
        );
    }

    #[test]
    fn a_claim_that_could_not_be_typed_is_released() {
        use crate::core::db::{self, NewMessage};
        let dir = tempfile::tempdir().unwrap();
        let db = db::open_db(dir.path()).unwrap();
        db.execute("INSERT INTO agents(name, role, kind, status, pane_id) VALUES('codex-1', 'worker', 'codex', 'busy', '%1')", []).unwrap();
        let post = |kind: &str| {
            db::post_message(
                &db,
                &NewMessage {
                    from: LEAD,
                    to: "codex-1",
                    kind,
                    task_id: Some(1),
                    body: "Fix it",
                },
            )
            .unwrap()
        };
        let (typed, read) = (post("changes_requested"), post("message"));
        mark_delivered(&db, &[typed, read]).unwrap();
        db.execute(
            "UPDATE messages SET read_at = datetime('now') WHERE id = ?",
            [read],
        )
        .unwrap();
        let claim = |was| Claim {
            pane: "%1".into(),
            text: String::new(),
            ids: vec![typed, read],
            was,
        };
        // A worker that was already busy (steered) stays busy; only the unread notice waits again.
        release_delivery(&db, "codex-1", &claim(AgentStatus::Busy)).unwrap();
        let waiting = undelivered(&db, "codex-1").unwrap();
        assert_eq!(waiting.iter().map(|m| m.id).collect::<Vec<_>>(), [typed]);
        assert_eq!(
            get_agent(&db, "codex-1").unwrap().unwrap().status,
            AgentStatus::Busy
        );
        release_delivery(&db, "codex-1", &claim(AgentStatus::Idle)).unwrap();
        assert_eq!(
            get_agent(&db, "codex-1").unwrap().unwrap().status,
            AgentStatus::Idle
        );
        // A worker that stopped meanwhile is not revived.
        set_agent_status(&db, "codex-1", AgentStatus::Stopped).unwrap();
        release_delivery(&db, "codex-1", &claim(AgentStatus::Idle)).unwrap();
        assert_eq!(
            get_agent(&db, "codex-1").unwrap().unwrap().status,
            AgentStatus::Stopped
        );
    }

    fn message(kind: &str) -> Message {
        Message {
            id: 1,
            from_agent: "codex-1".into(),
            to_agent: "lead".into(),
            kind: kind.into(),
            task_id: Some(7),
            body: String::new(),
            created_at: String::new(),
            delivered_at: None,
            read_at: None,
        }
    }
    #[test]
    fn lead_notices_point_at_wait_for_tasks() {
        let mut blocked = message("task_blocked");
        blocked.from_agent = "codex-2".into();
        blocked.task_id = Some(8);
        assert_eq!(summarize(&[message("task_done"), blocked], true), "[agent-bus] codex-1 finished task #7; codex-2 is blocked on task #8. Call wait_for_tasks (it returns immediately) and/or read_inbox, then continue the review workflow.");
    }
    #[test]
    fn review_notice_names_the_finished_review() {
        assert_eq!(summarize(&[message("review_done")], true),
            "[agent-bus] codex-1 finished review #7. Call wait_for_tasks (it returns immediately) and/or read_inbox, then continue the review workflow.");
    }

    #[test]
    fn run_budget_notice_describes_the_run() {
        let mut notice = message("run_over_budget");
        notice.from_agent = BUS.into();
        notice.task_id = None;
        assert_eq!(describe(&notice), "the run is over its time budget");
        assert!(
            summarize(&[notice], true).starts_with("[agent-bus] the run is over its time budget.")
        );
    }

    #[test]
    fn startup_notice_describes_the_worker() {
        assert_eq!(
            describe(&message("worker_not_started")),
            "codex-1 has not started task #7"
        );
        assert_eq!(
            describe(&message("task_over_budget")),
            "codex-1 is over the time budget for task #7"
        );
        assert_eq!(
            describe(&message("worker_silent")),
            "codex-1 went silent on task #7"
        );
    }

    #[test]
    fn worker_notices_name_the_tool_to_call() {
        let lead = |kind| {
            let mut m = message(kind);
            m.from_agent = "lead".into();
            m
        };
        assert_eq!(
            summarize(&[lead("changes_requested")], false),
            "[agent-bus] review feedback for task #7. Call get_task now."
        );
        assert_eq!(
            summarize(&[lead("message")], false),
            "[agent-bus] message from lead task #7. Call read_inbox now."
        );
        let mut cancelled = lead("task_cancelled");
        cancelled.task_id = Some(6);
        assert_eq!(summarize(&[lead("task_assigned"), cancelled], false), "[agent-bus] new task #7; the lead cancelled task #6. Call get_task and read_inbox now.");
        assert_eq!(
            summarize(&[lead("task_amended")], false),
            "[agent-bus] the lead updated the requirements of task #7. Call get_task now."
        );
    }
    #[test]
    fn bodies_never_reach_the_pane() {
        let mut m = message("message");
        m.body = "rm -rf / ; echo pwned".into();
        assert!(!summarize(&[m], false).contains("pwned"));
    }
}
