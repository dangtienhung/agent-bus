use crate::core::{
    context::ctx,
    db::{self, NewMessage, TaskUpdate, WORKING_TASK_STATUSES},
    delivery::{deliver, BUS, LEAD},
};
use rusqlite::params;
use serde_json::Value;

const MAX_REMINDERS: i64 = 2;

fn js_string(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .map(|v| {
                if v.is_null() {
                    String::new()
                } else {
                    js_string(v)
                }
            })
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => "[object Object]".into(),
        Value::Number(number) => {
            let n = number.as_f64().unwrap_or_default();
            if n == 0.0 {
                "0".into()
            } else if n.abs() >= 1e21 || n.abs() < 1e-6 {
                let scientific = format!("{n:e}");
                let (mantissa, exponent) = scientific.split_once('e').expect("scientific notation");
                format!(
                    "{mantissa}e{}{exponent}",
                    if exponent.starts_with('-') { "" } else { "+" }
                )
            } else {
                n.to_string()
            }
        }
        _ => value.to_string(),
    }
}

fn prefix(s: &str, length: usize) -> String {
    String::from_utf16_lossy(&s.encode_utf16().take(length).collect::<Vec<_>>())
}

pub async fn codex_notify(agent: &str, payload: &str) -> anyhow::Result<()> {
    let Ok(data) = serde_json::from_str::<Value>(payload) else {
        return Ok(());
    };
    if data.is_null() {
        anyhow::bail!("Cannot read properties of null (reading 'type')");
    }
    if data.get("type").and_then(Value::as_str) != Some("agent-turn-complete") {
        return Ok(());
    }
    let c = ctx()?;
    let notify_lead = {
        let db = c.db();
        let Some(a) = db::get_agent(&db, agent)? else {
            return Ok(());
        };
        let last = prefix(
            &data
                .get("last-assistant-message")
                .filter(|v| !v.is_null())
                .map(js_string)
                .unwrap_or_default(),
            2000,
        );
        db.execute("UPDATE agents SET status = 'idle', last_output = ?, updated_at = datetime('now') WHERE name = ?", params![last, agent])?;
        let task = a
            .current_task
            .filter(|id| *id != 0)
            .map(|id| db::get_task(&db, id))
            .transpose()?
            .flatten();
        let pending_undelivered = !db::undelivered(&db, agent)?.is_empty();
        let mut notify_lead = false;
        if let Some(t) =
            task.filter(|t| WORKING_TASK_STATUSES.contains(&t.status) && !pending_undelivered)
        {
            if t.stall_nudges < MAX_REMINDERS {
                db::update_task(
                    &db,
                    t.id,
                    &TaskUpdate {
                        stall_nudges: Some(t.stall_nudges + 1),
                        ..Default::default()
                    },
                )?;
                db::post_message(
                    &db,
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
                    &db,
                    t.id,
                    &TaskUpdate {
                        stall_nudges: Some(t.stall_nudges + 1),
                        ..Default::default()
                    },
                )?;
                let excerpt = prefix(&last, 600);
                let excerpt = if excerpt.is_empty() {
                    "(empty)"
                } else {
                    &excerpt
                };
                db::post_message(&db, &NewMessage {
                    from: agent, to: LEAD, kind: "worker_stalled", task_id: Some(t.id),
                    body: &format!("{agent} stopped without reporting task #{}. Its last output: {excerpt}", t.id),
                })?;
                notify_lead = true;
            }
        }
        notify_lead
    };
    if notify_lead {
        deliver(LEAD).await?;
    }
    deliver(agent).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn payload_output_uses_javascript_string_conversion_and_utf16_limits() {
        assert_eq!(
            js_string(&serde_json::json!(["a", null, ["b"], {}])),
            "a,,b,[object Object]"
        );
        assert_eq!(prefix("a😀b", 3), "a😀");
        assert_eq!(prefix("a😀b", 4), "a😀b");
        assert_eq!(
            js_string(&serde_json::json!([
                1.0,
                1e21,
                1e-7,
                -0.0,
                9007199254740993_i64
            ])),
            "1,1e+21,1e-7,0,9007199254740992"
        );
    }
    #[tokio::test]
    async fn ignores_invalid_json_and_other_notification_types() {
        for payload in ["", "not json", "{}", "[]", "1", r#"{"type":"other"}"#] {
            codex_notify("codex-1", payload).await.unwrap();
        }
        assert_eq!(
            codex_notify("codex-1", "null")
                .await
                .unwrap_err()
                .to_string(),
            "Cannot read properties of null (reading 'type')"
        );
    }
}
