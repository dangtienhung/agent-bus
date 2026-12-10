use crate::core::context::{ctx, locate_bus_dir, paths};
use crate::core::db::{get_meta, list_agents, list_tasks, AgentStatus, TaskQuery};
use crate::infra::tmux::Tmux;
use rusqlite::{Connection, OpenFlags};
use std::{collections::HashSet, io::Write, time::Duration};

fn compact_line<'a>(
    workers: impl Iterator<Item = (&'a str, AgentStatus, Option<i64>, bool)>,
) -> String {
    workers
        .map(|(name, status, task, alive)| {
            let (symbol, state) = match (status, alive) {
                (AgentStatus::Stopped, _) | (_, false) => ("✕", "stopped"),
                (AgentStatus::Busy, true) => ("●", "busy"),
                (AgentStatus::Idle, true) => ("○", "idle"),
            };
            let task = task
                .filter(|id| *id != 0)
                .map(|id| format!(" #{id}"))
                .unwrap_or_default();
            format!("{name} {symbol} {state}{task}")
        })
        .collect::<Vec<_>>()
        .join("  ")
}

fn read_line() -> anyhow::Result<String> {
    // Poll without creating/migrating a database or waiting on a writer for seconds.
    let dir = locate_bus_dir()?;
    let db = Connection::open_with_flags(paths(&dir).db, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    db.busy_timeout(Duration::from_millis(50))?;
    let workers = list_agents(&db)?
        .into_iter()
        .filter(|a| a.role == "worker")
        .collect::<Vec<_>>();
    if workers.is_empty() {
        return Ok(String::new());
    }
    let tmux = Tmux::new(
        get_meta(&db, "tmux_socket")?,
        get_meta(&db, "tmux_bin")?.unwrap_or_else(|| "tmux".into()),
    );
    let panes = tmux.run(&["list-panes", "-a", "-F", "#{pane_id} #{pane_dead}"]);
    let alive = panes
        .stdout
        .lines()
        .filter_map(|line| line.strip_suffix(" 0"))
        .collect::<HashSet<_>>();
    Ok(compact_line(workers.iter().map(|a| {
        (
            a.name.as_str(),
            a.status,
            a.current_task,
            a.pane_id.as_deref().is_some_and(|id| alive.contains(id)),
        )
    })))
}

pub fn status_line() {
    if let Ok(line) = read_line() {
        if !line.is_empty() {
            let _ = writeln!(std::io::stdout().lock(), "{line}");
        }
    }
}

pub fn status() -> anyhow::Result<()> {
    let args = std::env::args().skip(2).collect::<Vec<_>>();
    if super::args::flag(&args, "--reviews") {
        let count = super::args::int_opt(&args, "--reviews", 10)?;
        let lines = crate::core::reviews::recent(&locate_bus_dir()?, count.try_into()?)?;
        if lines.is_empty() {
            println!("No review decisions yet.");
        } else {
            for line in lines {
                println!("{line}");
            }
        }
        return Ok(());
    }
    if super::args::flag(&args, "--progress") {
        locate_bus_dir()?;
        print!("{}", crate::core::progress::render_progress(&ctx()?.db())?);
        return Ok(());
    }
    locate_bus_dir()?;
    let c = ctx()?;
    println!("AGENTS");
    for a in list_agents(&c.db())? {
        let gone = if a
            .pane_id
            .as_deref()
            .is_some_and(|pane| !pane.is_empty() && !c.tmux.pane_alive(Some(pane)))
        {
            " (pane closed)"
        } else {
            ""
        };
        let task = a
            .current_task
            .filter(|id| *id != 0)
            .map(|id| format!("task #{id}"))
            .unwrap_or_else(|| "-".into());
        println!(
            "  {:10} {:7} {:8} {}  {}{}",
            a.name,
            a.role,
            a.status.as_str(),
            task,
            a.pane_id.as_deref().unwrap_or(""),
            gone
        );
    }
    println!("\nTASKS");
    let tasks = list_tasks(&c.db(), &TaskQuery::default())?;
    for t in &tasks {
        println!(
            "  #{:3} {:18} {:10} r{}  {}",
            t.id.to_string(),
            t.status_with_reason(),
            t.worker,
            t.review_round,
            t.title
        );
    }
    if tasks.is_empty() {
        println!("  (none yet)");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compact_status_formats_states_tasks_and_empty_workers() {
        assert_eq!(compact_line(std::iter::empty()), "");
        assert_eq!(
            compact_line(
                [
                    ("codex-1", AgentStatus::Busy, Some(3), true),
                    ("codex-2", AgentStatus::Idle, None, true),
                    ("codex-3", AgentStatus::Stopped, Some(4), true),
                    ("codex-4", AgentStatus::Busy, Some(0), false),
                ]
                .into_iter()
            ),
            "codex-1 ● busy #3  codex-2 ○ idle  codex-3 ✕ stopped #4  codex-4 ✕ stopped"
        );
    }
}
