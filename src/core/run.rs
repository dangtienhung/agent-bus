use super::{
    db::{self, Db, NewMessage, TaskQuery, OPEN_TASK_STATUSES},
    delivery::{BUS, LEAD},
};
use crate::infra::shell::{must, shq, RunOptions};
use anyhow::Context;
use rusqlite::{params, Transaction, TransactionBehavior};
use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
};

pub fn render_report(db: &Db, dir: &Path, status: &str, summary: &str) -> anyhow::Result<String> {
    let goal = db::get_meta(db, "run_goal")?.unwrap_or_default();
    let started = db::get_meta(db, "run_started_at")?;
    let seconds: Option<i64> = db.query_row(
        "SELECT MAX(0, strftime('%s','now') - strftime('%s', ?))",
        [started],
        |row| row.get(0),
    )?;
    let duration = seconds
        .map(|s| format!("{} min {} sec", s / 60, s % 60))
        .unwrap_or_else(|| "unknown".into());
    let mut report = format!("# Run report\n\n## Goal\n{goal}\n\nStatus: {status}\nDuration: {duration}\n\n## Summary\n{summary}\n\n## Tasks\n\n| ID | Title | Worker | Status | Outcome | Review rounds |\n|---|---|---|---|---|---|\n");
    let mut counts = BTreeMap::new();
    for task in db::list_tasks(db, &TaskQuery::default())? {
        *counts.entry(task.status.as_str()).or_insert(0) += 1;
        let title = task.title.replace('|', "\\|").replace(['\n', '\r'], " ");
        report.push_str(&format!(
            "| #{} | {} | {} | {} | {} | {} |\n",
            task.id,
            title,
            task.worker,
            task.status.as_str(),
            task.stop_reason.as_deref().unwrap_or_default(),
            task.review_round
        ));
    }
    let counts = counts
        .iter()
        .map(|(status, count)| format!("{status}: {count}"))
        .collect::<Vec<_>>()
        .join(", ");
    report.push_str(&format!(
        "\nCounts by status: {}\n",
        if counts.is_empty() { "(none)" } else { &counts }
    ));
    match fs::read_to_string(dir.join("logs/reviews.jsonl")) {
        Ok(log) => {
            let (mut approved, mut changes) = (0, 0);
            for line in log.lines().filter(|line| !line.trim().is_empty()) {
                let entry: serde_json::Value = serde_json::from_str(line)?;
                match entry["decision"].as_str() {
                    Some("approved" | "approve") => approved += 1,
                    Some("changes_requested") => changes += 1,
                    _ => {}
                }
            }
            report.push_str(&format!(
                "\n## Review decisions\n\nApproved: {approved}\nChanges requested: {changes}\n"
            ));
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error).context("Cannot read review decisions"),
    }
    Ok(report)
}

pub struct PullRequest {
    pub branch: String,
    pub base: String,
    pub title: String,
}

pub struct FinishedRun {
    pub report_path: PathBuf,
    pub pull_request: Option<PullRequest>,
}

/// Finalize locally; the caller must release its DB guard before publishing the PR.
pub fn finish_run(db: &Db, dir: &Path, status: &str, summary: &str) -> anyhow::Result<FinishedRun> {
    anyhow::ensure!(
        matches!(status, "succeeded" | "failed" | "needs_human"),
        "Invalid run status '{status}': expected succeeded, failed or needs_human."
    );
    anyhow::ensure!(
        summary.chars().count() >= 10,
        "Run summary must contain at least 10 characters."
    );
    let tx = Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
    let goal = db::get_meta(&tx, "run_goal")?
        .context("No run in progress: start one with agent-bus run.")?;
    let current = db::get_meta(&tx, "run_status")?.unwrap_or_else(|| "running".into());
    anyhow::ensure!(current == "running", "Run is already finished: {current}.");
    if status == "succeeded" {
        let open = db::list_tasks(
            &tx,
            &TaskQuery {
                statuses: OPEN_TASK_STATUSES,
                ..Default::default()
            },
        )?;
        anyhow::ensure!(
            open.is_empty(),
            "Cannot finish with succeeded while tasks are open: {}.",
            open.iter()
                .map(|task| format!("#{} ({}, {})", task.id, task.worker, task.status.as_str()))
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    let pull_request =
        if status == "succeeded" && db::get_meta(&tx, "run_mode")?.as_deref() == Some("pr") {
            Some(PullRequest {
                branch: db::require_meta(&tx, "main_branch")?,
                base: db::require_meta(&tx, "run_base_branch")?,
                title: format!("agent-bus: {}", goal.lines().next().unwrap_or_default())
                    .chars()
                    .take(70)
                    .collect(),
            })
        } else {
            None
        };
    let report = render_report(&tx, dir, status, summary)?;
    let run_dir = super::context::paths(dir).run;
    fs::create_dir_all(&run_dir)?;
    let report_path = run_dir.join("report.md");
    let temp = run_dir.join("report.md.tmp");
    fs::write(&temp, report)?;
    fs::rename(&temp, &report_path)?;
    db::set_meta(&tx, "run_status", status)?;
    tx.commit()?;
    Ok(FinishedRun {
        report_path,
        pull_request,
    })
}

pub fn report_run_over_budget(db: &Db) -> anyhow::Result<bool> {
    let tx = Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
    if db::get_meta(&tx, "run_goal")?.is_none()
        || db::get_meta(&tx, "run_status")?.as_deref() != Some("running")
    {
        return Ok(false);
    }
    let budget = db::get_meta(&tx, "run_budget_min")?
        .map(|value| value.parse::<i64>())
        .transpose()?
        .unwrap_or(0);
    if budget <= 0 {
        return Ok(false);
    }
    let Some(started) = db::get_meta(&tx, "run_started_at")? else {
        return Ok(false);
    };
    let age: Option<i64> = tx.query_row(
        "SELECT strftime('%s','now') - strftime('%s', ?)",
        [&started],
        |row| row.get(0),
    )?;
    let Some(age) = age.filter(|age| *age > budget.saturating_mul(60)) else {
        return Ok(false);
    };
    let reported: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM messages WHERE to_agent = ? AND kind = 'run_over_budget' AND task_id IS NULL AND julianday(created_at) >= julianday(?))",
        params![LEAD, started], |row| row.get(0),
    )?;
    if reported {
        return Ok(false);
    }
    db::post_message(&tx, &NewMessage {
        from: BUS, to: LEAD, kind: "run_over_budget", task_id: None,
        body: &format!("The run has been going for {} min, over its {budget} min budget. Stop delegating, let open tasks finish or cancel them, then call finish_run with needs_human.", age / 60),
    })?;
    tx.commit()?;
    Ok(true)
}

fn pr_commands(branch: &str, base: &str, title: &str, body_file: &Path) -> [Vec<String>; 2] {
    [
        vec![
            "git".into(),
            "push".into(),
            "-u".into(),
            "origin".into(),
            branch.into(),
        ],
        vec![
            "gh".into(),
            "pr".into(),
            "create".into(),
            "--base".into(),
            base.into(),
            "--head".into(),
            branch.into(),
            "--title".into(),
            title.into(),
            "--body-file".into(),
            body_file.to_string_lossy().into_owned(),
        ],
    ]
}

pub fn open_pull_request(
    root: &Path,
    branch: &str,
    base: &str,
    title: &str,
    body_file: &Path,
) -> anyhow::Result<String> {
    let mut output = String::new();
    for command in pr_commands(branch, base, title, body_file) {
        let args = command[1..].iter().map(String::as_str).collect::<Vec<_>>();
        output = must(
            &command[0],
            &args,
            &RunOptions {
                cwd: Some(root),
                ..Default::default()
            },
        )?;
    }
    let url = output.trim();
    anyhow::ensure!(!url.is_empty(), "gh pr create returned no PR URL.");
    Ok(url.into())
}

pub fn publish_pull_request(root: &Path, pr: &PullRequest, report: &Path) -> String {
    match open_pull_request(root, &pr.branch, &pr.base, &pr.title, report) {
        Ok(url) => {
            let appended = fs::OpenOptions::new()
                .append(true)
                .open(report)
                .and_then(|mut file| writeln!(file, "\nPull request: {url}"));
            match appended {
                Ok(()) => format!("\nPull request: {url}"),
                Err(error) => format!(
                    "\nPull request: {url}\nCould not append the URL to the report: {error}"
                ),
            }
        }
        Err(error) => {
            let commands = pr_commands(&pr.branch, &pr.base, &pr.title, report)
                .iter()
                .map(|args| {
                    args.iter()
                        .map(|arg| shq(arg))
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .collect::<Vec<_>>()
                .join("\n");
            format!("\nCould not open the pull request: {error}\nRun these commands manually:\ncd {}\n{commands}", shq(&root.to_string_lossy()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::db::{
        create_task, get_meta, open_db, set_meta, update_task, NewTask, TaskStatus, TaskUpdate,
    };

    fn run_db(dir: &Path) -> Db {
        let db = open_db(dir).unwrap();
        for (key, value) in [
            ("run_goal", "Build a useful command\nKeep user files safe."),
            ("run_status", "running"),
            ("run_mode", "merge"),
            ("main_branch", "agent-bus/run-test"),
            ("run_base_branch", "main"),
        ] {
            set_meta(&db, key, value).unwrap();
        }
        db.execute("INSERT INTO meta(key, value) VALUES('run_started_at', datetime('now', '-125 seconds'))", []).unwrap();
        db
    }

    fn task(db: &Db, status: TaskStatus) -> i64 {
        let id = create_task(
            db,
            &NewTask {
                title: "Safe | command\noutput",
                brief: "Implement the command",
                worker: "codex-1",
                base: "base",
                acceptance: None,
            },
        )
        .unwrap();
        update_task(
            db,
            id,
            &TaskUpdate {
                status: Some(status),
                review_round: Some(2),
                ..Default::default()
            },
        )
        .unwrap();
        id
    }

    #[test]
    fn finish_refuses_missing_finished_invalid_and_open_runs_without_changes() {
        let dir = tempfile::tempdir().unwrap();
        let db = open_db(dir.path()).unwrap();
        assert_eq!(
            finish_run(&db, dir.path(), "succeeded", "All work is done")
                .err()
                .unwrap()
                .to_string(),
            "No run in progress: start one with agent-bus run."
        );
        assert!(get_meta(&db, "run_status").unwrap().is_none());
        drop(db);
        let db = run_db(dir.path());
        for status in ["invalid", "running"] {
            assert!(finish_run(&db, dir.path(), status, "All work is done").is_err());
        }
        assert!(finish_run(&db, dir.path(), "succeeded", "short").is_err());
        for &status in OPEN_TASK_STATUSES {
            let id = task(&db, status);
            let error = finish_run(&db, dir.path(), "succeeded", "All work is done")
                .err()
                .unwrap()
                .to_string();
            assert!(error.contains(&format!("#{id} (codex-1, {})", status.as_str())));
            assert_eq!(
                get_meta(&db, "run_status").unwrap().as_deref(),
                Some("running")
            );
            update_task(
                &db,
                id,
                &TaskUpdate {
                    status: Some(TaskStatus::Cancelled),
                    ..Default::default()
                },
            )
            .unwrap();
        }
        for status in ["succeeded", "failed", "needs_human"] {
            set_meta(&db, "run_status", status).unwrap();
            let error = finish_run(&db, dir.path(), "failed", "Could not finish")
                .err()
                .unwrap()
                .to_string();
            assert_eq!(error, format!("Run is already finished: {status}."));
            assert_eq!(
                get_meta(&db, "run_status").unwrap().as_deref(),
                Some(status)
            );
        }
        assert!(!dir.path().join("run/report.md").exists());
    }

    #[test]
    fn finish_writes_report_with_tasks_counts_reviews_and_no_worker_messages() {
        let dir = tempfile::tempdir().unwrap();
        let db = run_db(dir.path());
        let id = task(&db, TaskStatus::Merged);
        let t = db::get_task(&db, id).unwrap().unwrap();
        super::super::reviews::append(
            dir.path(),
            &t,
            "approved",
            2,
            "Checked",
            Some(("passed", true)),
        )
        .unwrap();
        super::super::reviews::append(dir.path(), &t, "changes_requested", 1, "Fix", None).unwrap();
        let finished = finish_run(&db, dir.path(), "succeeded", "All work is complete").unwrap();
        assert!(finished.pull_request.is_none());
        assert_eq!(finished.report_path, dir.path().join("run/report.md"));
        let report = fs::read_to_string(finished.report_path).unwrap();
        for expected in [
            "Build a useful command\nKeep user files safe.",
            "Status: succeeded",
            "Duration: 2 min",
            "All work is complete",
            "| #1 | Safe \\| command output | codex-1 | merged |  | 2 |",
            "Counts by status: merged: 1",
            "Approved: 1",
            "Changes requested: 1",
        ] {
            assert!(report.contains(expected), "missing {expected}: {report}");
        }
        assert_eq!(
            get_meta(&db, "run_status").unwrap().as_deref(),
            Some("succeeded")
        );
        assert_eq!(
            db.query_row("SELECT COUNT(*) FROM messages", [], |row| row
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
        assert!(finish_run(&db, dir.path(), "succeeded", "No duplicate PR").is_err());
    }

    #[test]
    fn failed_and_needs_human_runs_can_finish_with_open_tasks() {
        for status in ["failed", "needs_human"] {
            let dir = tempfile::tempdir().unwrap();
            let db = run_db(dir.path());
            task(&db, TaskStatus::InProgress);
            let finished = finish_run(&db, dir.path(), status, "A person must decide").unwrap();
            assert_eq!(
                get_meta(&db, "run_status").unwrap().as_deref(),
                Some(status)
            );
            assert!(fs::read_to_string(finished.report_path)
                .unwrap()
                .contains("in_progress: 1"));
        }
    }

    #[test]
    fn report_write_failure_does_not_finish_the_run() {
        let dir = tempfile::tempdir().unwrap();
        let db = run_db(dir.path());
        fs::write(dir.path().join("run"), "not a directory").unwrap();
        assert!(finish_run(&db, dir.path(), "failed", "Could not finish").is_err());
        assert_eq!(
            get_meta(&db, "run_status").unwrap().as_deref(),
            Some("running")
        );
    }

    #[test]
    fn pr_commands_and_failure_recovery_preserve_the_finished_status() {
        let dir = tempfile::tempdir().unwrap();
        let db = run_db(dir.path());
        set_meta(&db, "run_mode", "pr").unwrap();
        set_meta(
            &db,
            "run_goal",
            &format!("{}\nSecond line excluded", "é".repeat(100)),
        )
        .unwrap();
        let finished = finish_run(&db, dir.path(), "succeeded", "All work is complete").unwrap();
        let pr = finished.pull_request.unwrap();
        assert_eq!(pr.title.chars().count(), 70);
        assert!(pr.title.starts_with("agent-bus: é"));
        assert!(!pr.title.contains("Second"));
        let commands = pr_commands(&pr.branch, &pr.base, &pr.title, &finished.report_path);
        assert_eq!(
            commands[0],
            ["git", "push", "-u", "origin", "agent-bus/run-test"]
        );
        assert_eq!(
            commands[1],
            vec![
                "gh",
                "pr",
                "create",
                "--base",
                "main",
                "--head",
                "agent-bus/run-test",
                "--title",
                &pr.title,
                "--body-file",
                finished.report_path.to_str().unwrap()
            ]
        );
        let missing_root = dir.path().join("missing checkout");
        let result = publish_pull_request(&missing_root, &pr, &finished.report_path);
        assert!(result.contains("Could not open the pull request"));
        assert!(result.contains(&format!("cd {}", shq(missing_root.to_str().unwrap()))));
        assert!(result.contains("'git' 'push' '-u' 'origin' 'agent-bus/run-test'"));
        assert!(result.contains(
            "'gh' 'pr' 'create' '--base' 'main' '--head' 'agent-bus/run-test' '--title'"
        ));
        assert!(result.contains(&format!(
            "'--body-file' {}",
            shq(finished.report_path.to_str().unwrap())
        )));
        assert_eq!(
            get_meta(&db, "run_status").unwrap().as_deref(),
            Some("succeeded")
        );
    }

    #[test]
    fn run_budget_is_disabled_when_missing_zero_not_running_or_not_expired() {
        let dir = tempfile::tempdir().unwrap();
        let db = run_db(dir.path());
        assert!(!report_run_over_budget(&db).unwrap());
        for budget in ["0", "5"] {
            set_meta(&db, "run_budget_min", budget).unwrap();
            assert!(!report_run_over_budget(&db).unwrap());
        }
        set_meta(&db, "run_budget_min", "1").unwrap();
        for status in ["succeeded", "failed", "needs_human"] {
            set_meta(&db, "run_status", status).unwrap();
            assert!(!report_run_over_budget(&db).unwrap());
        }
        set_meta(&db, "run_status", "running").unwrap();
        db.execute("DELETE FROM meta WHERE key = 'run_goal'", [])
            .unwrap();
        assert!(!report_run_over_budget(&db).unwrap());
    }

    #[test]
    fn run_budget_warns_once_across_polls_connections_and_reading_then_again_for_new_run() {
        let dir = tempfile::tempdir().unwrap();
        let db = run_db(dir.path());
        set_meta(&db, "run_budget_min", "1").unwrap();
        let reports = std::thread::scope(|scope| {
            let handles = (0..4)
                .map(|_| {
                    let path = dir.path();
                    scope.spawn(move || {
                        let other = open_db(path).unwrap();
                        (0..4)
                            .filter(|_| report_run_over_budget(&other).unwrap())
                            .count()
                    })
                })
                .collect::<Vec<_>>();
            handles
                .into_iter()
                .map(|handle| handle.join().unwrap())
                .sum::<usize>()
        });
        assert_eq!(reports, 1);
        let messages = db::read_inbox(&db, LEAD).unwrap();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].from_agent, BUS);
        assert_eq!(messages[0].task_id, None);
        assert_eq!(messages[0].kind, "run_over_budget");
        assert!(messages[0].body.contains("over its 1 min budget"));
        assert!(!report_run_over_budget(&db).unwrap());
        db.execute(
            "UPDATE messages SET created_at = datetime('now', '-3 hours')",
            [],
        )
        .unwrap();
        db.execute(
            "UPDATE meta SET value = datetime('now', '-2 hours') WHERE key = 'run_started_at'",
            [],
        )
        .unwrap();
        assert!(report_run_over_budget(&db).unwrap());
        assert!(!report_run_over_budget(&db).unwrap());
    }
}
