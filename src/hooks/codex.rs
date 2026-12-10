use super::worker::{prefix, turn_end};
use crate::core::{
    context::ctx,
    delivery::{deliver, LEAD},
};
use serde_json::Value;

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
    if agent == LEAD {
        return super::lead::lead_turn_end().await;
    }
    let c = ctx()?;
    let last = prefix(
        &data
            .get("last-assistant-message")
            .filter(|v| !v.is_null())
            .map(js_string)
            .unwrap_or_default(),
        2000,
    );
    let notify_lead = turn_end(&c.db(), agent, Some(&last))?;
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
