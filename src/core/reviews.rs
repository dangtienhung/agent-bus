use super::{
    adapters::AgentKind,
    db::{self, Db, Task, TaskStatus, OPEN_TASK_STATUSES, WORKING_TASK_STATUSES},
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::{fs, io::Write, path::Path, time::SystemTime};

#[derive(Debug, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[schemars(inline)]
pub enum Verdict {
    Approve,
    RequestChanges,
}

impl Verdict {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Approve => "approve",
            Self::RequestChanges => "request_changes",
        }
    }
}

#[derive(Debug, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[schemars(inline)]
pub enum Severity {
    Blocking,
    ShouldFix,
    Nit,
}

impl Severity {
    fn as_str(&self) -> &'static str {
        match self {
            Self::Blocking => "blocking",
            Self::ShouldFix => "should_fix",
            Self::Nit => "nit",
        }
    }
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
#[schemars(inline)]
pub struct Finding {
    pub severity: Severity,
    #[serde(default)]
    #[schemars(with = "String")]
    pub file: Option<String>,
    #[serde(default)]
    #[schemars(with = "i64", range(min = 1, max = 9007199254740991_i64))]
    pub line: Option<i64>,
    #[schemars(length(min = 1))]
    pub issue: String,
    #[serde(default)]
    #[schemars(with = "String")]
    pub scenario: Option<String>,
}

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct ReportReview {
    pub verdict: Verdict,
    #[schemars(length(min = 1))]
    pub summary: String,
    pub findings: Vec<Finding>,
    #[schemars(length(min = 1))]
    pub verification: String,
}

impl ReportReview {
    pub fn counts(&self) -> [usize; 3] {
        [Severity::Blocking, Severity::ShouldFix, Severity::Nit].map(|severity| {
            self.findings
                .iter()
                .filter(|f| f.severity == severity)
                .count()
        })
    }
}

pub fn reviewer_kind(
    db: &Db,
    explicit: Option<&str>,
    role: Option<&str>,
    implementer: &AgentKind,
) -> anyhow::Result<AgentKind> {
    if let Some(value) = explicit.or(role.filter(|value| !value.is_empty())) {
        return AgentKind::resolve(db, value);
    }
    Ok(match implementer {
        AgentKind::Codex | AgentKind::Gemini | AgentKind::Generic(_) => AgentKind::Claude,
        AgentKind::Claude => AgentKind::Codex,
    })
}

pub fn require_reviewable(db: &Db, task: &Task, reviewer: Option<&str>) -> anyhow::Result<()> {
    anyhow::ensure!(
        reviewer != Some(task.worker.as_str()),
        "The implementing worker {} cannot review its own task.",
        task.worker
    );
    anyhow::ensure!(
        task.kind.as_deref() != Some("review"),
        "Task #{} is a review task; request_review requires an implementation task.",
        task.id
    );
    anyhow::ensure!(
        task.kind.as_deref() != Some("plan"),
        "Task #{} is a planner task; request_review requires an implementation task.",
        task.id
    );
    anyhow::ensure!(
        task.status == TaskStatus::Done,
        "Task #{} is {}; only a done implementation task can be reviewed.",
        task.id,
        task.status.as_str()
    );
    if let Some(review) = db::task_reviews(db, task.id)?
        .iter()
        .find(|t| OPEN_TASK_STATUSES.contains(&t.status))
    {
        anyhow::bail!(
            "Review task #{} of task #{} is already open ({}).",
            review.id,
            task.id,
            review.worker
        );
    }
    Ok(())
}

pub fn require_review_task(
    task: &Task,
    worker: &str,
    current_task: Option<i64>,
) -> anyhow::Result<()> {
    anyhow::ensure!(
        task.kind.as_deref() == Some("review"),
        "Task #{} is an implementation task; use report_done.",
        task.id
    );
    anyhow::ensure!(
        task.worker == worker && current_task == Some(task.id),
        "Task #{} is not your current review task.",
        task.id
    );
    anyhow::ensure!(
        WORKING_TASK_STATUSES.contains(&task.status),
        "Review task #{} is {}.",
        task.id,
        task.status.as_str()
    );
    Ok(())
}

pub fn require_implementation_task(task: &Task) -> anyhow::Result<()> {
    anyhow::ensure!(
        task.kind.as_deref() != Some("review"),
        "Task #{} is a review task; use report_review.",
        task.id
    );
    Ok(())
}

pub fn require_lead_implementation_task(task: &Task) -> anyhow::Result<()> {
    anyhow::ensure!(task.kind.as_deref() != Some("review"),
        "Task #{} is a review task; answer a blocked reviewer with send_message, or cancel_task it.", task.id);
    Ok(())
}

pub fn section(reviews: &[Task], current_tree: &str) -> anyhow::Result<String> {
    let open = reviews
        .iter()
        .find(|t| OPEN_TASK_STATUSES.contains(&t.status));
    let reviewed = reviews.iter().find(|t| t.status == TaskStatus::Reviewed);
    if open.is_none() && reviewed.is_none() {
        return Ok(String::new());
    }
    let mut text = "\n\nIndependent review".to_owned();
    if let Some(task) = open {
        text.push_str(&format!(
            "\n(review #{} in progress by {})",
            task.id, task.worker
        ));
    }
    let Some(task) = reviewed else {
        return Ok(text);
    };
    let Some(result) = task.review_result.as_deref() else {
        return Ok(text);
    };
    let result: ReportReview = serde_json::from_str(result)?;
    let stale = if task.reviewed_tree.as_deref() != Some(current_tree) {
        " (reviewed an older snapshot)"
    } else {
        ""
    };
    text.push_str(&format!(
        "\nReview #{} by {}: {}{stale}\n{}\nVerification:\n{}",
        task.id,
        task.worker,
        result.verdict.as_str(),
        result.summary,
        result.verification
    ));
    for (i, finding) in result.findings.iter().enumerate() {
        let location = finding.file.as_deref().unwrap_or("");
        let line = finding.line.map(|n| format!(":{n}")).unwrap_or_default();
        text.push_str(&format!(
            "\n{}. [{}] {location}{line}: {}",
            i + 1,
            finding.severity.as_str(),
            finding.issue
        ));
        if let Some(scenario) = &finding.scenario {
            text.push_str(&format!("\n   Scenario: {scenario}"));
        }
    }
    Ok(text)
}

pub fn append_independent(dir: &Path, task: &Task, result: &ReportReview) -> anyhow::Result<()> {
    let [blocking, should_fix, nit] = result.counts();
    write_entry(
        dir,
        &serde_json::json!({
            "ts": crate::iso_timestamp(SystemTime::now()), "task_id": task.review_of,
            "review_task_id": task.id, "title": task.title, "worker": task.worker,
            "decision": "independent_review", "round": 0, "text": result.summary,
            "verdict": result.verdict.as_str(), "blocking": blocking, "should_fix": should_fix, "nit": nit,
            "reviewed_tree": task.reviewed_tree
        }),
    )
}

pub fn append(
    dir: &Path,
    task: &Task,
    decision: &str,
    round: i64,
    text: &str,
    approval: Option<(&str, bool)>,
) -> anyhow::Result<()> {
    let mut entry = serde_json::json!({
        "ts": crate::iso_timestamp(SystemTime::now()),
        "task_id": task.id,
        "title": task.title,
        "worker": task.worker,
        "decision": decision,
        "round": round,
        "text": text,
    });
    if let Some((check, merged)) = approval {
        entry["check"] = check.into();
        entry["merged"] = merged.into();
    }
    write_entry(dir, &entry)
}

fn write_entry(dir: &Path, entry: &serde_json::Value) -> anyhow::Result<()> {
    let mut line = serde_json::to_vec(entry)?;
    line.push(b'\n');
    let logs = dir.join("logs");
    fs::create_dir_all(&logs)?;
    fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(logs.join("reviews.jsonl"))?
        .write_all(&line)?;
    Ok(())
}

#[derive(Deserialize)]
struct Review {
    task_id: i64,
    decision: String,
    round: i64,
    worker: String,
    text: String,
}

pub fn recent(dir: &Path, count: usize) -> anyhow::Result<Vec<String>> {
    let log = match fs::read_to_string(dir.join("logs/reviews.jsonl")) {
        Ok(log) => log,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let mut lines = log.lines().rev().take(count).collect::<Vec<_>>();
    lines.reverse();
    lines
        .into_iter()
        .map(|line| {
            let review: Review = serde_json::from_str(line)?;
            let text = review
                .text
                .chars()
                .take(80)
                .map(|c| if c.is_whitespace() { ' ' } else { c })
                .collect::<String>();
            Ok(format!(
                "#{} {} r{} {}: {}",
                review.task_id, review.decision, review.round, review.worker, text
            ))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::db::{create_task, get_task, open_db, NewTask};

    #[test]
    fn generic_reviewers_resolve_and_generic_implementers_default_to_claude() {
        let dir = tempfile::tempdir().unwrap();
        let db = open_db(dir.path()).unwrap();
        db::set_meta(&db, "generic_agents", r#"{"opencode":{"command":["fake","{prompt}"],"env":{},"mcp_config":null,"turn_end":"idle","idle_after_sec":30}}"#).unwrap();
        let kind = AgentKind::Generic("opencode".into());
        assert_eq!(
            reviewer_kind(&db, None, None, &kind).unwrap(),
            AgentKind::Claude
        );
        assert_eq!(
            reviewer_kind(&db, None, Some("opencode"), &AgentKind::Codex).unwrap(),
            kind
        );
        assert_eq!(
            reviewer_kind(&db, Some("opencode"), Some("claude"), &AgentKind::Codex).unwrap(),
            kind
        );
    }

    #[test]
    fn plans_cannot_be_reviewed_but_test_tasks_use_the_implementation_guards() {
        let dir = tempfile::tempdir().unwrap();
        let db = db::open_db(dir.path()).unwrap();
        let id = db::create_task(
            &db,
            &db::NewTask {
                acceptance: None,
                title: "Tests",
                brief: "Tests",
                worker: "gemini-1",
                base: "base",
            },
        )
        .unwrap();
        db::update_task(
            &db,
            id,
            &db::TaskUpdate {
                status: Some(TaskStatus::Done),
                kind: Some("test".into()),
                ..Default::default()
            },
        )
        .unwrap();
        let mut task = db::get_task(&db, id).unwrap().unwrap();
        require_reviewable(&db, &task, Some("claude-1")).unwrap();
        require_implementation_task(&task).unwrap();
        require_lead_implementation_task(&task).unwrap();
        task.kind = Some("plan".into());
        assert!(require_reviewable(&db, &task, Some("claude-1"))
            .unwrap_err()
            .to_string()
            .contains("planner task"));
        require_implementation_task(&task).unwrap();
        require_lead_implementation_task(&task).unwrap();
    }

    #[test]
    fn reviewer_kind_obeys_explicit_role_and_opposite_defaults() {
        use AgentKind::*;
        let dir = tempfile::tempdir().unwrap();
        let db = open_db(dir.path()).unwrap();
        assert_eq!(
            reviewer_kind(&db, Some("codex"), Some("claude"), &Codex).unwrap(),
            Codex
        );
        assert_eq!(
            reviewer_kind(&db, None, Some("codex"), &Codex).unwrap(),
            Codex
        );
        assert_eq!(
            reviewer_kind(&db, None, Some("claude"), &Claude).unwrap(),
            Claude
        );
        assert_eq!(reviewer_kind(&db, None, Some(""), &Codex).unwrap(), Claude);
        assert_eq!(reviewer_kind(&db, None, None, &Claude).unwrap(), Codex);
        assert_eq!(reviewer_kind(&db, None, None, &Gemini).unwrap(), Claude);
        assert_eq!(
            reviewer_kind(&db, Some("gemini"), None, &Codex).unwrap(),
            Gemini
        );
        assert_eq!(
            reviewer_kind(&db, None, Some("gemini"), &Claude).unwrap(),
            Gemini
        );
        assert!(reviewer_kind(&db, Some("unknown"), None, &Codex).is_err());
    }

    #[test]
    fn review_refusals_sections_and_decision_log() {
        use super::super::db::{update_task, TaskUpdate};
        let dir = tempfile::tempdir().unwrap();
        let db = open_db(dir.path()).unwrap();
        let id = create_task(
            &db,
            &NewTask {
                acceptance: None,
                title: "Implementation",
                brief: "original",
                worker: "codex-1",
                base: "base",
            },
        )
        .unwrap();
        let mut task = get_task(&db, id).unwrap().unwrap();
        assert!(require_reviewable(&db, &task, None)
            .unwrap_err()
            .to_string()
            .contains("only a done"));
        assert!(require_review_task(&task, "codex-1", Some(id))
            .unwrap_err()
            .to_string()
            .contains("use report_done"));
        task.status = TaskStatus::Done;
        require_reviewable(&db, &task, None).unwrap();
        assert!(require_reviewable(&db, &task, Some("codex-1"))
            .unwrap_err()
            .to_string()
            .contains("cannot review its own task"));
        let review_id = create_task(
            &db,
            &NewTask {
                acceptance: None,
                title: "Review",
                brief: "review",
                worker: "claude-1",
                base: "commit",
            },
        )
        .unwrap();
        update_task(
            &db,
            review_id,
            &TaskUpdate {
                kind: Some("review".into()),
                review_of: Some(id),
                reviewed_tree: Some("tree".into()),
                ..Default::default()
            },
        )
        .unwrap();
        let mut review = get_task(&db, review_id).unwrap().unwrap();
        assert!(require_reviewable(&db, &task, None)
            .unwrap_err()
            .to_string()
            .contains(&format!("Review task #{review_id}")));
        assert!(require_reviewable(&db, &review, None)
            .unwrap_err()
            .to_string()
            .contains("implementation task"));
        assert!(require_implementation_task(&review)
            .unwrap_err()
            .to_string()
            .contains("use report_review"));
        assert!(require_review_task(&review, "codex-1", Some(review_id)).is_err());
        assert!(require_review_task(&review, "claude-1", None).is_err());
        require_review_task(&review, "claude-1", Some(review_id)).unwrap();
        assert!(section(std::slice::from_ref(&review), "tree")
            .unwrap()
            .contains(&format!("(review #{review_id} in progress by claude-1)")));
        let report: ReportReview = serde_json::from_value(serde_json::json!({
            "verdict": "request_changes", "summary": "Subtraction adds.", "verification": "node test.js: failed as expected",
            "findings": [{"severity": "blocking", "file": "app.js", "line": 2, "issue": "Uses addition", "scenario": "sub(3, 1) returns 4"}]
        })).unwrap();
        assert_eq!(report.counts(), [1, 0, 0]);
        review.review_result = Some(serde_json::to_string(&report).unwrap());
        review.status = TaskStatus::Reviewed;
        assert!(require_review_task(&review, "claude-1", Some(review_id)).is_err());
        let section_text = section(std::slice::from_ref(&review), "tree").unwrap();
        for text in [
            "Independent review",
            "claude-1: request_changes",
            "1. [blocking] app.js:2: Uses addition",
            "Scenario: sub(3, 1) returns 4",
        ] {
            assert!(section_text.contains(text), "{section_text}");
        }
        assert!(!section_text.contains("older snapshot"));
        assert!(section(std::slice::from_ref(&review), "new-tree")
            .unwrap()
            .contains("(reviewed an older snapshot)"));
        assert!(section(&[], "tree").unwrap().is_empty());
        let mut open = review.clone();
        open.id += 1;
        open.status = TaskStatus::Assigned;
        open.review_result = None;
        let mut cancelled = open.clone();
        cancelled.id += 1;
        cancelled.status = TaskStatus::Cancelled;
        let combined = section(
            &[cancelled.clone(), open.clone(), review.clone()],
            "new-tree",
        )
        .unwrap();
        assert!(combined.contains(&format!("(review #{} in progress by claude-1)", open.id)));
        assert!(combined.contains("Uses addition"));
        assert!(combined.contains("reviewed an older snapshot"));
        let completed = section(&[cancelled.clone(), review.clone()], "tree").unwrap();
        assert!(completed.contains("Uses addition"));
        assert!(!completed.contains("in progress"));
        assert!(section(&[cancelled], "tree").unwrap().is_empty());
        assert!(require_lead_implementation_task(&review)
            .unwrap_err()
            .to_string()
            .contains("send_message"));
        require_lead_implementation_task(&task).unwrap();
        append_independent(dir.path(), &review, &report).unwrap();
        let entry: serde_json::Value = serde_json::from_str(
            &fs::read_to_string(dir.path().join("logs/reviews.jsonl")).unwrap(),
        )
        .unwrap();
        assert_eq!(entry["task_id"], id);
        assert_eq!(entry["review_task_id"], review_id);
        assert_eq!(entry["decision"], "independent_review");
        assert_eq!(entry["verdict"], "request_changes");
        assert_eq!(entry["blocking"], 1);
        assert!(recent(dir.path(), 1).unwrap()[0].contains("independent_review"));
    }

    #[test]
    fn decisions_append_json_lines_and_recent_handles_missing_logs() {
        let dir = tempfile::tempdir().unwrap();
        assert!(recent(dir.path(), 10).unwrap().is_empty());
        let db = open_db(dir.path()).unwrap();
        let id = create_task(
            &db,
            &NewTask {
                acceptance: None,
                title: "Review log",
                brief: "Write review decisions",
                worker: "codex-3",
                base: "base",
            },
        )
        .unwrap();
        let task = get_task(&db, id).unwrap().unwrap();
        append(
            dir.path(),
            &task,
            "changes_requested",
            1,
            "Fix\n\"it\"",
            None,
        )
        .unwrap();
        append(dir.path(), &task, "approved", 1, "", Some(("none", false))).unwrap();
        let text = "é".repeat(81);
        append(
            dir.path(),
            &task,
            "approved",
            2,
            &text,
            Some(("passed", true)),
        )
        .unwrap();
        let log = fs::read_to_string(dir.path().join("logs/reviews.jsonl")).unwrap();
        let entries = log
            .lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0]["task_id"], id);
        assert_eq!(entries[0]["title"], "Review log");
        assert_eq!(entries[0]["text"], "Fix\n\"it\"");
        assert!(entries[0].get("check").is_none());
        assert!(entries[0].get("merged").is_none());
        assert!(entries[0]["ts"].as_str().unwrap().ends_with('Z'));
        assert_eq!(entries[1]["text"], "");
        assert_eq!(entries[1]["check"], "none");
        assert_eq!(entries[1]["merged"], false);
        assert_eq!(entries[2]["check"], "passed");
        assert_eq!(entries[2]["merged"], true);
        assert_eq!(
            recent(dir.path(), 2).unwrap(),
            [
                format!("#{id} approved r1 codex-3: "),
                format!("#{id} approved r2 codex-3: {}", "é".repeat(80)),
            ]
        );
        assert_eq!(recent(dir.path(), 10).unwrap().len(), 3);
        assert_eq!(recent(dir.path(), 1).unwrap().len(), 1);
        assert!(recent(dir.path(), 10).unwrap()[0].ends_with("Fix \"it\""));

        fs::remove_dir_all(dir.path().join("logs")).unwrap();
        fs::write(dir.path().join("logs"), "not a directory").unwrap();
        assert!(append(
            dir.path(),
            &task,
            "approved",
            1,
            "",
            Some(("skipped", false))
        )
        .is_err());
    }
}
