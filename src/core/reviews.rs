use super::db::Task;
use serde::Deserialize;
use std::{fs, io::Write, path::Path, time::SystemTime};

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
    let mut line = serde_json::to_vec(&entry)?;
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
