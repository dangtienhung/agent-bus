use crate::{
    core::db::{self, Db},
    infra::{git, tmux::Tmux},
};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock};

pub const BUS_DIR_NAME: &str = ".agent-bus";

pub struct Ctx {
    pub dir: PathBuf,
    db: Mutex<Db>,
    pub tmux: Tmux,
    pub root: PathBuf,
    pub main_branch: String,
    pub max_workers: u32,       // meta max_workers, default 3
    pub max_rounds: u32,        // meta max_rounds, default 3
    pub check_cmd: String,      // meta check_cmd, default ""
    pub check_timeout_sec: u64, // meta check_timeout_sec, default 600
    pub steer_workers: bool,    // meta codex_steer != "0", default true
    pub path_env: String,       // meta path_env, else $PATH
    pub cli: PathBuf,           // meta cli
}
impl Ctx {
    /// Never hold the guard across an .await.
    pub fn db(&self) -> MutexGuard<'_, Db> {
        self.db.lock().expect("agent-bus database lock poisoned")
    }
}
/// Built once per process (OnceLock) from AGENT_BUS_DIR and the meta table.
pub fn ctx() -> anyhow::Result<&'static Ctx> {
    static CACHED: OnceLock<Ctx> = OnceLock::new();
    static INIT: Mutex<()> = Mutex::new(());
    if let Some(context) = CACHED.get() {
        return Ok(context);
    }
    let _init = INIT.lock().map_err(|e| anyhow::anyhow!("{e}"))?;
    if let Some(context) = CACHED.get() {
        return Ok(context);
    }
    let context = load_context(db::bus_dir()?)?;
    let _ = CACHED.set(context);
    Ok(CACHED.get().expect("context was initialized"))
}

pub(crate) fn load_context(dir: PathBuf) -> anyhow::Result<Ctx> {
    let db = db::open_db(&dir)?;
    let context = Ctx {
        tmux: Tmux::new(
            db::get_meta(&db, "tmux_socket")?,
            db::get_meta(&db, "tmux_bin")?.unwrap_or_else(|| "tmux".into()),
        ),
        root: PathBuf::from(db::require_meta(&db, "root")?),
        main_branch: db::require_meta(&db, "main_branch")?,
        max_workers: db::get_meta(&db, "max_workers")?
            .map(|v| v.parse())
            .transpose()?
            .unwrap_or(3),
        max_rounds: db::get_meta(&db, "max_rounds")?
            .map(|v| v.parse())
            .transpose()?
            .unwrap_or(3),
        check_cmd: db::get_meta(&db, "check_cmd")?.unwrap_or_default(),
        check_timeout_sec: db::get_meta(&db, "check_timeout_sec")?
            .map(|v| v.parse())
            .transpose()?
            .unwrap_or(600),
        steer_workers: db::get_meta(&db, "codex_steer")?.as_deref() != Some("0"),
        path_env: db::get_meta(&db, "path_env")?
            .unwrap_or_else(|| std::env::var("PATH").unwrap_or_default()),
        cli: match db::get_meta(&db, "cli")? {
            Some(cli) => PathBuf::from(cli),
            None => self_exe()?,
        },
        dir,
        db: Mutex::new(db),
    };
    Ok(context)
}

pub struct Paths {
    pub db: PathBuf,
    pub worktrees: PathBuf,
    pub run: PathBuf,
    pub logs: PathBuf,
    pub lead_prompt: PathBuf,
    pub mcp_config: PathBuf,
    pub claude_settings: PathBuf,
}
pub fn paths(dir: &Path) -> Paths {
    Paths {
        db: dir.join("bus.db"),
        worktrees: dir.join("worktrees"),
        run: dir.join("run"),
        logs: dir.join("logs"),
        lead_prompt: dir.join("lead-prompt.md"),
        mcp_config: dir.join("claude-mcp.json"),
        claude_settings: dir.join("claude-settings.json"),
    }
}
/// Locate the session state directory, including setting AGENT_BUS_DIR.
pub fn locate_bus_dir() -> anyhow::Result<PathBuf> {
    if let Some(dir) = std::env::var_os("AGENT_BUS_DIR").filter(|s| !s.is_empty()) {
        return Ok(dir.into());
    }
    let dir = PathBuf::from(git::git_root(&std::env::current_dir()?)?).join(BUS_DIR_NAME);
    if !paths(&dir).db.exists() {
        anyhow::bail!("No {BUS_DIR_NAME} in this repo yet. Run `agent-bus up` first.");
    }
    std::env::set_var("AGENT_BUS_DIR", &dir);
    Ok(dir)
}
/// Absolute, canonical path of the running binary (std::env::current_exe + canonicalize). Value of meta.cli.
pub fn self_exe() -> anyhow::Result<PathBuf> {
    Ok(std::env::current_exe()?.canonicalize()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn session_paths() {
        let p = paths(Path::new("/repo/.agent-bus"));
        assert_eq!(p.db, Path::new("/repo/.agent-bus/bus.db"));
        assert_eq!(p.worktrees, Path::new("/repo/.agent-bus/worktrees"));
        assert_eq!(p.run, Path::new("/repo/.agent-bus/run"));
        assert_eq!(p.logs, Path::new("/repo/.agent-bus/logs"));
        assert_eq!(p.lead_prompt, Path::new("/repo/.agent-bus/lead-prompt.md"));
        assert_eq!(p.mcp_config, Path::new("/repo/.agent-bus/claude-mcp.json"));
        assert_eq!(
            p.claude_settings,
            Path::new("/repo/.agent-bus/claude-settings.json")
        );
    }
    #[test]
    fn executable_path_is_absolute_and_canonical() {
        let exe = self_exe().unwrap();
        assert!(exe.is_absolute());
        assert_eq!(exe.canonicalize().unwrap(), exe);
    }
    #[test]
    fn context_accepts_minimal_meta_and_uses_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let db = db::open_db(dir.path()).unwrap();
        db::set_meta(&db, "root", "/repo").unwrap();
        db::set_meta(&db, "main_branch", "main").unwrap();
        let context = load_context(dir.path().to_owned()).unwrap();
        assert_eq!(context.root, Path::new("/repo"));
        assert_eq!(context.main_branch, "main");
        assert_eq!(
            (
                context.max_workers,
                context.max_rounds,
                context.check_timeout_sec
            ),
            (3, 3, 600)
        );
        assert!(context.steer_workers && context.check_cmd.is_empty());
        assert_eq!(context.cli, self_exe().unwrap());
        assert_eq!(
            db::get_meta(&context.db(), "root").unwrap().as_deref(),
            Some("/repo")
        );
        db::set_meta(&db, "max_workers", "5").unwrap();
        db::set_meta(&db, "max_rounds", "4").unwrap();
        db::set_meta(&db, "check_timeout_sec", "60").unwrap();
        db::set_meta(&db, "codex_steer", "0").unwrap();
        db::set_meta(&db, "path_env", "/usr/bin").unwrap();
        db::set_meta(&db, "cli", "/x/agent-bus").unwrap();
        let context = load_context(dir.path().to_owned()).unwrap();
        assert_eq!(
            (
                context.max_workers,
                context.max_rounds,
                context.check_timeout_sec
            ),
            (5, 4, 60)
        );
        assert!(!context.steer_workers);
        assert_eq!(context.path_env, "/usr/bin");
        assert_eq!(context.cli, Path::new("/x/agent-bus"));
    }
}
