use crate::commands::up::attach;
use crate::core::{
    context::{ctx, locate_bus_dir},
    db,
};

pub fn view(args: &[String]) -> anyhow::Result<()> {
    let window = args.first().map(String::as_str).unwrap_or("workers");
    anyhow::ensure!(
        args.len() <= 1 && matches!(window, "lead" | "workers"),
        "Usage: agent-bus view [lead|workers]"
    );
    locate_bus_dir()?;
    let c = ctx()?;
    let (session, bin, socket) = {
        let db = c.db();
        (
            db::require_meta(&db, "session")?,
            db::get_meta(&db, "tmux_bin")?.unwrap_or_else(|| "tmux".into()),
            db::get_meta(&db, "tmux_socket")?,
        )
    };
    anyhow::ensure!(
        c.tmux.has_session(&session),
        "Session '{session}' is not running. Run `agent-bus up` first."
    );
    anyhow::ensure!(
        c.tmux.has_window(&session, window),
        "Window '{window}' does not exist in session '{session}' yet."
    );
    c.tmux
        .must(&["select-window", "-t", &format!("={session}:={window}")])?;
    attach(&bin, socket.as_deref(), &session);
    Ok(())
}
