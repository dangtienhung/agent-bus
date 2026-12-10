use crate::core::{context::ctx, db::*};
use rmcp::model::{CallToolResult, ContentBlock};

pub fn text(body: impl Into<String>) -> CallToolResult {
    let mut result = CallToolResult::success(vec![ContentBlock::text(body.into())]);
    result.is_error = None;
    result
}

pub fn fail(body: impl Into<String>) -> CallToolResult {
    CallToolResult::error(vec![ContentBlock::text(body.into())])
}

/// Tool body errors are visible tool results, never protocol errors.
pub async fn safe(
    future: impl std::future::Future<Output = anyhow::Result<CallToolResult>>,
) -> CallToolResult {
    match future.await {
        Ok(result) => result,
        Err(error) => fail(error.to_string()),
    }
}

pub fn require_task(id: i64) -> anyhow::Result<Task> {
    get_task(&ctx()?.db(), id)?.ok_or_else(|| anyhow::anyhow!("No task #{id}."))
}

pub fn fmt_task(t: &Task) -> String {
    format!(
        "#{} [{}] {} → {} (review round {})",
        t.id,
        t.status_with_reason(),
        t.title,
        t.worker,
        t.review_round
    )
}

pub fn fmt_messages(msgs: &[Message]) -> String {
    if msgs.is_empty() {
        return "(no unread messages)".into();
    }
    msgs.iter()
        .map(|m| {
            format!(
                "- [{}] from {}{}: {}",
                m.kind,
                m.from_agent,
                m.task_id
                    .filter(|&id| id != 0)
                    .map(|id| format!(" (task #{id})"))
                    .unwrap_or_default(),
                m.body
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn status_report() -> anyhow::Result<String> {
    let c = ctx()?;
    let db = c.db();
    let agents = list_agents(&db)?
        .iter()
        .map(|a| {
            format!(
                "- {} ({}) status={}{}{}",
                a.name,
                a.role,
                a.status.as_str(),
                a.current_task
                    .filter(|&id| id != 0)
                    .map(|id| format!(" task=#{id}"))
                    .unwrap_or_default(),
                a.pane_id
                    .as_ref()
                    .filter(|s| !s.is_empty())
                    .map(|pane| format!(" pane={pane}"))
                    .unwrap_or_default()
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    let tasks = list_tasks(
        &db,
        &TaskQuery {
            newest_first: true,
            limit: Some(30),
            ..Default::default()
        },
    )?
    .iter()
    .map(fmt_task)
    .collect::<Vec<_>>()
    .join("\n");
    Ok(format!(
        "Agents:\n{}\n\nTasks (newest first):\n{}",
        or_none(&agents),
        or_none(&tasks)
    ))
}

fn or_none(value: &str) -> &str {
    if value.is_empty() {
        "(none)"
    } else {
        value
    }
}

/// JavaScript template interpolation renders missing nullable DB fields as `null`.
pub(super) fn nullable(value: Option<&str>) -> &str {
    value.unwrap_or("null")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn formatters_and_tool_errors() {
        let mut task = Task {
            kind: None,
            review_of: None,
            reviewed_tree: None,
            review_result: None,
            stop_reason: None,
            stop_detail: None,
            acceptance: None,
            id: 7,
            title: "Title".into(),
            brief: "brief".into(),
            worker: "codex-1".into(),
            status: TaskStatus::Done,
            base_commit: "abc".into(),
            summary: None,
            feedback: None,
            review_round: 2,
            stall_nudges: 0,
            review_tree: None,
            created_at: String::new(),
            updated_at: String::new(),
        };
        assert_eq!(
            fmt_task(&task),
            "#7 [done] Title → codex-1 (review round 2)"
        );
        for (status, reason, expected) in [
            (TaskStatus::Done, "completed", "done"),
            (TaskStatus::Merged, "completed", "merged"),
            (TaskStatus::Approved, "completed", "approved"),
            (TaskStatus::Cancelled, "cancelled", "cancelled"),
            (TaskStatus::Done, "partial", "done (partial)"),
            (TaskStatus::Done, "no_change", "done (no_change)"),
            (
                TaskStatus::Blocked,
                "blocked:environment",
                "blocked (environment)",
            ),
        ] {
            task.status = status;
            task.stop_reason = Some(reason.into());
            assert_eq!(task.status_with_reason(), expected);
            assert!(fmt_task(&task).contains(&format!("[{expected}]")));
        }
        assert_eq!(fmt_messages(&[]), "(no unread messages)");
        let mut message = Message {
            id: 1,
            from_agent: "lead".into(),
            to_agent: "codex-1".into(),
            kind: "message".into(),
            task_id: Some(7),
            body: "Hello\nworld".into(),
            created_at: String::new(),
            delivered_at: None,
            read_at: None,
        };
        assert_eq!(
            fmt_messages(&[message.clone()]),
            "- [message] from lead (task #7): Hello\nworld"
        );
        message.task_id = Some(0);
        assert_eq!(
            fmt_messages(&[message]),
            "- [message] from lead: Hello\nworld"
        );
        assert_eq!(text("ok").is_error, None);
        assert_eq!(fail("bad").is_error, Some(true));
    }
    #[tokio::test]
    async fn safe_turns_errors_into_text() {
        let result = safe(async { anyhow::bail!("No task #5.") }).await;
        assert_eq!(result.is_error, Some(true));
        assert_eq!(result.content[0].as_text().unwrap().text, "No task #5.");
    }
}
