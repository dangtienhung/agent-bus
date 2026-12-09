use super::{
    params::*,
    result::{fail, fmt_messages, safe, status_report, text},
    server::BusServer,
};
use crate::core::{
    context::ctx,
    db::*,
    delivery::{deliver, LEAD},
};
use rmcp::{handler::server::wrapper::Parameters, model::CallToolResult, tool, tool_router};

#[tool_router(router = shared_router, vis = "pub(super)")]
impl BusServer {
    #[tool(description = SEND_MESSAGE_DESCRIPTION)]
    async fn send_message(&self, Parameters(a): Parameters<SendMessage>) -> CallToolResult {
        safe(async {
            let c = ctx()?;
            {
                let db = c.db();
                if get_agent(&db, &a.to)?.is_none() {
                    return Ok(fail(format!("No agent named '{}'.", a.to)));
                }
                if a.to == self.me {
                    return Ok(fail("You cannot message yourself."));
                }
                if self.me == LEAD {
                    if let Some(id) = a.task_id.filter(|&id| id != 0) {
                        if get_task(&db, id)?.is_some_and(|t| t.status == TaskStatus::Blocked) {
                            update_task(
                                &db,
                                id,
                                &TaskUpdate {
                                    status: Some(TaskStatus::InProgress),
                                    stall_nudges: Some(0),
                                    ..Default::default()
                                },
                            )?;
                        }
                    }
                }
                post_message(
                    &db,
                    &NewMessage {
                        from: &self.me,
                        to: &a.to,
                        kind: "message",
                        task_id: a.task_id,
                        body: &a.text,
                    },
                )?;
            }
            let sent = deliver(&a.to).await?;
            Ok(text(format!(
                "Sent to {}{}.",
                a.to,
                if sent {
                    ""
                } else {
                    " (busy; it will get it when its current turn ends)"
                }
            )))
        })
        .await
    }

    #[tool(description = READ_INBOX_DESCRIPTION)]
    async fn read_inbox(&self, Parameters(_): Parameters<ReadInbox>) -> CallToolResult {
        safe(async { Ok(text(fmt_messages(&read_inbox(&ctx()?.db(), &self.me)?))) }).await
    }

    #[tool(description = LIST_STATUS_DESCRIPTION)]
    async fn list_status(&self, Parameters(_): Parameters<ListStatus>) -> CallToolResult {
        safe(async { Ok(text(status_report()?)) }).await
    }
}
