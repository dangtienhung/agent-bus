use crate::core::context::{ctx, locate_bus_dir};
use crate::core::db::{list_agents, list_tasks, TaskQuery};

pub fn status() -> anyhow::Result<()> {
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
            t.status.as_str(),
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
