use crate::commands::args::flag;
use crate::core::context::{ctx, locate_bus_dir};
use crate::core::db::{get_meta, list_agents, set_agent_status, AgentStatus};
use crate::core::workers::stop_worker;

pub fn down(args: &[String]) -> anyhow::Result<()> {
    locate_bus_dir()?;
    let c = ctx()?;
    let session = get_meta(&c.db(), "session")?;
    let remove_wt = flag(args, "--remove-worktrees");
    let agents = list_agents(&c.db())?;
    for a in agents {
        if a.role == "worker" && remove_wt {
            println!("{}", stop_worker(&a.name, true)?);
        } else {
            set_agent_status(&c.db(), &a.name, AgentStatus::Stopped)?;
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
        } else {
            " Worktrees are kept in .agent-bus/worktrees."
        }
    );
    Ok(())
}
