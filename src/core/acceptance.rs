use crate::infra::shell::{run_shell, ShellOptions};
use schemars::{JsonSchema, Schema};
use serde::{Deserialize, Serialize};
use std::{fmt, time::Instant};

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
#[schemars(inline, transform = exclusive_variants)]
pub enum Criterion {
    Text(String),
    Command {
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schemars(with = "String")]
        cmd: Option<String>,
    },
}

fn exclusive_variants(schema: &mut Schema) {
    // String and object variants cannot overlap.
    if let Some(variants) = schema.remove("anyOf") {
        schema.insert("oneOf".into(), variants);
    }
}

impl From<&str> for Criterion {
    fn from(text: &str) -> Self {
        Self::Text(text.into())
    }
}

impl Criterion {
    fn command(&self) -> Option<(&str, &str)> {
        match self {
            Self::Command {
                text,
                cmd: Some(cmd),
            } => Some((text, cmd)),
            _ => None,
        }
    }
}

impl fmt::Display for Criterion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Text(text) => f.write_str(text),
            Self::Command { text, cmd: None } => f.write_str(text),
            Self::Command {
                text,
                cmd: Some(cmd),
            } => write!(f, "{text} (checked by: `{cmd}`)"),
        }
    }
}

pub fn parse(raw: Option<&str>) -> anyhow::Result<Vec<Criterion>> {
    Ok(raw
        .map(serde_json::from_str)
        .transpose()?
        .unwrap_or_default())
}

#[derive(Debug)]
pub enum Failure {
    Failed(String),
    TimedOut(String),
    Cancelled,
}

pub async fn run(criteria: &[Criterion], options: ShellOptions<'_>) -> Result<String, Failure> {
    let total = criteria.iter().filter(|c| c.command().is_some()).count();
    let start = Instant::now();
    let mut passed = 0;
    for (index, criterion) in criteria.iter().enumerate() {
        let Some((text, cmd)) = criterion.command() else {
            continue;
        };
        if options
            .cancel
            .as_ref()
            .is_some_and(|token| token.is_cancelled())
        {
            return Err(Failure::Cancelled);
        }
        let remaining = options
            .timeout_ms
            .saturating_sub(start.elapsed().as_millis() as u64);
        let label = format!(
            "Acceptance criterion #{} \"{text}\", command `{cmd}` in {}",
            index + 1,
            options.cwd.display()
        );
        let timeout = format!("{label} did not finish within the total {} s acceptance timeout ({passed}/{total} passed)", options.timeout_ms as f64 / 1000.0);
        if remaining == 0 {
            return Err(Failure::TimedOut(timeout));
        }
        let result = run_shell(
            cmd,
            ShellOptions {
                cwd: options.cwd,
                env: options.env.clone(),
                timeout_ms: remaining,
                cancel: options.cancel.clone(),
                keep_chars: options.keep_chars,
            },
        )
        .await;
        if result.cancelled
            || options
                .cancel
                .as_ref()
                .is_some_and(|token| token.is_cancelled())
        {
            return Err(Failure::Cancelled);
        }
        let output = result.output.trim();
        let output = if output.is_empty() { "(none)" } else { output };
        if result.timed_out {
            return Err(Failure::TimedOut(format!(
                "{timeout}.\nLast output:\n{output}"
            )));
        }
        if !result.ok {
            return Err(Failure::Failed(format!(
                "{label} failed (exit code {}).\nLast output:\n{output}",
                result
                    .code
                    .map(|code| code.to_string())
                    .unwrap_or_else(|| "null".into())
            )));
        }
        passed += 1;
    }
    Ok(if total == 0 {
        String::new()
    } else {
        format!("Acceptance commands: {passed}/{total} passed.")
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::db::{create_task, get_task, open_db, NewTask};
    use tokio_util::sync::CancellationToken;

    #[test]
    fn mixed_criteria_parse_render_store_and_keep_their_shapes() {
        let raw = serde_json::json!(["Plain", {"text":"Readable"}, {"text":"Checked", "cmd":"test -f result"}]);
        let criteria: Vec<Criterion> = serde_json::from_value(raw.clone()).unwrap();
        assert_eq!(serde_json::to_value(&criteria).unwrap(), raw);
        assert_eq!(
            criteria.iter().map(ToString::to_string).collect::<Vec<_>>(),
            [
                "Plain",
                "Readable",
                "Checked (checked by: `test -f result`)"
            ]
        );
        let schema = serde_json::to_value(schemars::schema_for!(Criterion)).unwrap();
        assert_eq!(schema["oneOf"][0]["type"], "string");
        assert_eq!(schema["oneOf"][1]["required"], serde_json::json!(["text"]));
        for invalid in [
            serde_json::json!([3]),
            serde_json::json!([{"cmd":"true"}]),
            serde_json::json!([{"text":"Bad", "cmd":4}]),
        ] {
            assert!(serde_json::from_value::<Vec<Criterion>>(invalid).is_err());
        }
        let dir = tempfile::tempdir().unwrap();
        let db = open_db(dir.path()).unwrap();
        let id = create_task(
            &db,
            &NewTask {
                acceptance: Some(&criteria),
                title: "Mixed",
                brief: "Brief",
                worker: "codex-3",
                base: "base",
            },
        )
        .unwrap();
        let stored = get_task(&db, id).unwrap().unwrap().acceptance.unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&stored).unwrap(),
            raw
        );
        assert_eq!(parse(Some(&stored)).unwrap(), criteria);
        assert!(parse(None).unwrap().is_empty());
    }

    fn options(dir: &std::path::Path) -> ShellOptions<'_> {
        ShellOptions {
            cwd: dir,
            env: vec![("ACCEPTANCE_TEST".into(), "expected".into())],
            timeout_ms: 5000,
            cancel: None,
            keep_chars: 80,
        }
    }

    #[tokio::test]
    async fn runner_uses_worktree_env_and_stops_at_first_failure_with_number_and_tail() {
        let dir = tempfile::tempdir().unwrap();
        let criteria = parse(Some(r#"["Manual", {"text":"Worktree and environment", "cmd":"test -f marker && test \"$ACCEPTANCE_TEST\" = expected"}, {"text":"Failure", "cmd":"printf '%0100d' 0; echo tail; exit 7"}, {"text":"Never run", "cmd":"touch never"}]"#)).unwrap();
        std::fs::write(dir.path().join("marker"), "fixture").unwrap();
        assert_eq!(
            run(&criteria[..2], options(dir.path())).await.unwrap(),
            "Acceptance commands: 1/1 passed."
        );
        assert_eq!(run(&criteria[..1], options(dir.path())).await.unwrap(), "");
        let Err(Failure::Failed(detail)) = run(&criteria, options(dir.path())).await else {
            panic!("expected failure")
        };
        assert!(detail.contains("criterion #3 \"Failure\""));
        assert!(detail.contains("exit code 7"));
        assert!(detail.contains("command `printf"));
        assert!(detail.ends_with("tail"));
        assert!(
            detail
                .split("Last output:\n")
                .nth(1)
                .unwrap()
                .chars()
                .count()
                <= 80
        );
        assert!(!dir.path().join("never").exists());
    }

    #[tokio::test]
    async fn runner_enforces_one_total_timeout_and_cancellation() {
        let dir = tempfile::tempdir().unwrap();
        let criteria = parse(Some(r#"[{"text":"First", "cmd":"sleep 0.1"}, {"text":"Second", "cmd":"sleep 30"}, {"text":"Never", "cmd":"touch never"}]"#)).unwrap();
        let start = Instant::now();
        let Err(Failure::TimedOut(detail)) = run(
            &criteria,
            ShellOptions {
                timeout_ms: 250,
                ..options(dir.path())
            },
        )
        .await
        else {
            panic!("expected timeout")
        };
        assert!(detail.contains("criterion #2"));
        assert!(detail.contains("1/3 passed"));
        assert!(start.elapsed().as_secs() < 3);
        assert!(!dir.path().join("never").exists());
        let token = CancellationToken::new();
        let cancel = token.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            cancel.cancel();
        });
        assert!(matches!(
            run(
                &criteria,
                ShellOptions {
                    cancel: Some(token.clone()),
                    ..options(dir.path())
                }
            )
            .await,
            Err(Failure::Cancelled)
        ));
        assert!(matches!(
            run(
                &criteria,
                ShellOptions {
                    cancel: Some(token),
                    ..options(dir.path())
                }
            )
            .await,
            Err(Failure::Cancelled)
        ));
    }
}
