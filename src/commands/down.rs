use crate::commands::args::flag;
use crate::core::context::{ctx, locate_bus_dir};
use crate::core::db::{get_meta, list_agents, set_agent_status, AgentStatus};
use crate::core::workers::{cleanup_worker, stop_worker};

pub fn down(args: &[String]) -> anyhow::Result<()> {
    locate_bus_dir()?;
    let c = ctx()?;
    let session = get_meta(&c.db(), "session")?;
    let remove_wt = flag(args, "--remove-worktrees");
    let keep_wt = flag(args, "--keep-worktrees");
    anyhow::ensure!(
        !(remove_wt && keep_wt),
        "Choose either --remove-worktrees or --keep-worktrees."
    );
    let keep_wt = keep_wt || get_meta(&c.db(), "keep_worktrees")?.as_deref() == Some("true");
    let agents = list_agents(&c.db())?;
    for a in agents {
        if a.role == "worker" && remove_wt {
            match stop_worker(&a.name, true) {
                Ok(note) => println!("{note}"),
                Err(error) => println!("Could not remove worker {}'s worktree: {error}.", a.name),
            }
        } else {
            if a.role == "worker"
                && a.worktree
                    .as_deref()
                    .is_some_and(|wt| std::path::Path::new(wt).exists())
            {
                if keep_wt {
                    println!(
                        "Kept worker {}'s worktree: keep_worktrees is enabled.",
                        a.name
                    );
                } else {
                    match cleanup_worker(&a.name, true) {
                        Ok(note) => println!("{note}"),
                        Err(error) => println!("Kept worker {}'s worktree: {error}.", a.name),
                    }
                }
            }
        }
        if let Err(error) = set_agent_status(&c.db(), &a.name, AgentStatus::Stopped) {
            println!("Could not mark {} stopped: {error}.", a.name);
        }
    }
    if let Some(session) = session.as_deref().filter(|s| !s.is_empty()) {
        c.tmux.run(&["kill-session", "-t", &format!("={session}")]);
    }
    println!(
        "✔ Closed session {}.{}",
        session.as_deref().unwrap_or(""),
        if remove_wt {
            ""
        } else if keep_wt {
            " Worktrees are kept in .agent-bus/worktrees."
        } else {
            " Removed clean, merged worker worktrees without open tasks; kept the others."
        }
    );
    Ok(())
}
