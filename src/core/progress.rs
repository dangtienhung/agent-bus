use super::{
    context::paths,
    db::{get_meta, list_tasks, Db, TaskQuery, OPEN_TASK_STATUSES},
    reviews,
};
use rusqlite::{params, params_from_iter};
use std::{fs, io::Write, path::Path, time::SystemTime};

pub fn render_progress(db: &Db) -> anyhow::Result<String> {
    render_progress_at(db, "now")
}

fn render_progress_at(db: &Db, now: &str) -> anyhow::Result<String> {
    let mut output = if let Some(goal) = get_meta(db, "run_goal")? {
        let started = get_meta(db, "run_started_at")?;
        let elapsed: i64 = db.query_row(
            "SELECT MAX(0, COALESCE((unixepoch(?1) - unixepoch(?2)) / 60, 0))",
            params![now, started],
            |row| row.get(0),
        )?;
        format!(
            "# agent-bus run\n\n## Goal\n\n{}\n\nStatus: {}\nMode: {}\nBranch: {} (base: {})\nElapsed: {elapsed} minutes\nBudget: {} minutes (0 disables)\n",
            goal.lines().take(20).collect::<Vec<_>>().join("\n"),
            get_meta(db, "run_status")?.as_deref().unwrap_or("unknown"),
            get_meta(db, "run_mode")?.as_deref().unwrap_or("unknown"),
            get_meta(db, "main_branch")?.as_deref().unwrap_or("unknown"),
            get_meta(db, "run_base_branch")?.as_deref().unwrap_or("unknown"),
            get_meta(db, "run_budget_min")?.as_deref().unwrap_or("unknown"),
        )
    } else {
        "# agent-bus session\n".into()
    };
    output.push_str("\n## Tasks\n\n");
    let tasks = list_tasks(
        db,
        &TaskQuery {
            newest_first: true,
            limit: Some(30),
            ..Default::default()
        },
    )?;
    if tasks.is_empty() {
        output.push_str("(none yet)\n");
    }
    for task in tasks {
        output.push_str(&format!(
            "- #{} [{}] {} → {} (round {})\n",
            task.id,
            task.status_with_reason(),
            task.title,
            task.worker,
            task.review_round
        ));
        if let Some(summary) = task.summary.as_deref().and_then(|s| s.lines().next()) {
            output.push_str(&format!("  {summary}\n"));
        }
    }
    let open: i64 = db.query_row(
        &format!(
            "SELECT COUNT(*) FROM tasks WHERE status IN ({})",
            vec!["?"; OPEN_TASK_STATUSES.len()].join(",")
        ),
        params_from_iter(OPEN_TASK_STATUSES.iter().map(|status| status.as_str())),
        |row| row.get(0),
    )?;
    output.push_str(&format!("\nOpen tasks: {open}\n"));
    if let Some(dir) = db.path().and_then(|p| Path::new(p).parent()) {
        let decisions = reviews::recent(dir, 5)?;
        if !decisions.is_empty() {
            output.push_str("\n## Recent review decisions\n\n");
            for decision in decisions {
                output.push_str(&format!("- {decision}\n"));
            }
        }
    }
    Ok(output)
}

pub fn write_progress(dir: &Path, db: &Db) -> anyhow::Result<()> {
    let content = render_progress(db)?;
    let run = paths(dir).run;
    fs::create_dir_all(&run)?;
    let temp = run.join(format!(
        ".progress-{}-{}.tmp",
        std::process::id(),
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)?
            .as_nanos()
    ));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)?;
    let result = (|| -> anyhow::Result<()> {
        file.write_all(content.as_bytes())?;
        fs::rename(&temp, run.join("progress.md"))?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::db::{create_task, get_task, open_db, set_meta, NewTask};
    use std::io::Read;

    fn task(db: &Db, title: &str) -> i64 {
        create_task(
            db,
            &NewTask {
                acceptance: None,
                title,
                brief: "Hidden full brief",
                worker: "codex-3",
                base: "base",
            },
        )
        .unwrap()
    }

    #[test]
    fn render_plain_session_and_running_and_finished_runs() {
        let dir = tempfile::tempdir().unwrap();
        let db = open_db(dir.path()).unwrap();
        assert_eq!(
            render_progress(&db).unwrap(),
            "# agent-bus session\n\n## Tasks\n\n(none yet)\n\nOpen tasks: 0\n"
        );
        let id = task(&db, "Implement progress");
        db.execute("UPDATE tasks SET summary = 'First summary line\nHidden summary detail', review_round = 2 WHERE id = ?", [id]).unwrap();
        let plain = render_progress(&db).unwrap();
        assert!(plain.contains(
            "#1 [assigned] Implement progress → codex-3 (round 2)\n  First summary line\n"
        ));
        assert!(!plain.contains("Hidden"));
        for (key, value) in [
            ("run_status", "running"),
            ("run_mode", "pr"),
            ("run_started_at", "2026-12-10 00:00:00"),
            ("run_budget_min", "240"),
            ("main_branch", "agent-bus/run-example"),
            ("run_base_branch", "main"),
        ] {
            set_meta(&db, key, value).unwrap();
        }
        let goal = (1..=21)
            .map(|n| format!("Goal line {n}"))
            .collect::<Vec<_>>()
            .join("\n");
        set_meta(&db, "run_goal", &goal).unwrap();
        let now = "2026-12-10 01:30:00";
        let running = render_progress_at(&db, now).unwrap();
        for expected in [
            "# agent-bus run",
            "Goal line 20\n",
            "Status: running",
            "Mode: pr",
            "Branch: agent-bus/run-example (base: main)",
            "Elapsed: 90 minutes",
            "Budget: 240 minutes",
            "Open tasks: 1",
        ] {
            assert!(running.contains(expected), "missing {expected}");
        }
        assert!(!running.contains("Goal line 21"));
        assert_eq!(running, render_progress_at(&db, now).unwrap());
        db.execute("UPDATE tasks SET status = 'merged'", [])
            .unwrap();
        for status in ["succeeded", "failed", "needs_human"] {
            set_meta(&db, "run_status", status).unwrap();
            let finished = render_progress_at(&db, now).unwrap();
            assert!(finished.contains(&format!("Status: {status}")));
            assert!(finished.contains("#1 [merged]"));
            assert!(finished.contains("Open tasks: 0"));
        }
        assert!(render_progress_at(&db, "2026-12-09 00:00:00")
            .unwrap()
            .contains("Elapsed: 0 minutes"));
    }

    #[test]
    fn limits_tasks_and_reviews_but_counts_all_open_tasks() {
        let dir = tempfile::tempdir().unwrap();
        let db = open_db(dir.path()).unwrap();
        for n in 1..=35 {
            task(&db, &format!("Task {n}"));
        }
        let task = get_task(&db, 35).unwrap().unwrap();
        for round in 1..=6 {
            reviews::append(
                dir.path(),
                &task,
                "changes_requested",
                round,
                "Feedback",
                None,
            )
            .unwrap();
        }
        let output = render_progress(&db).unwrap();
        assert_eq!(
            output
                .lines()
                .filter(|line| line.contains("[assigned]"))
                .count(),
            30
        );
        assert!(output.contains("Open tasks: 35"));
        assert!(output.contains("#6 [assigned]"));
        assert!(!output.contains("#5 [assigned]"));
        assert!(output.find("#35 [assigned]") < output.find("#34 [assigned]"));
        assert_eq!(
            output
                .lines()
                .filter(|line| line.contains("changes_requested"))
                .count(),
            5
        );
        assert!(!output.contains("changes_requested r1"));
        assert!(output.contains("changes_requested r6"));
    }

    #[test]
    fn atomic_write_creates_parent_replaces_file_and_cleans_up_on_failure() {
        let dir = tempfile::tempdir().unwrap();
        let db = open_db(dir.path()).unwrap();
        write_progress(dir.path(), &db).unwrap();
        let path = paths(dir.path()).run.join("progress.md");
        let first = fs::read_to_string(&path).unwrap();
        let mut old_file = fs::File::open(&path).unwrap();
        task(&db, "New task");
        write_progress(dir.path(), &db).unwrap();
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            render_progress(&db).unwrap()
        );
        let mut old_content = String::new();
        old_file.read_to_string(&mut old_content).unwrap();
        assert_eq!(old_content, first);
        assert!(!old_content.contains("New task"));
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        assert!(write_progress(dir.path(), &db).is_err());
        assert!(path.is_dir());
        assert_eq!(fs::read_dir(paths(dir.path()).run).unwrap().count(), 1);
    }
}
