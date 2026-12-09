#![allow(dead_code, unused_variables)]

use crate::core::db::Agent;
pub const WORKER_PREFIX: &str = "codex-";
pub fn branch_for(name: &str) -> String {
    format!("agent/{name}")
} // implement now
pub struct Reuse {
    pub ok: bool,
    pub why: Option<String>,
}
pub fn active_workers() -> anyhow::Result<Vec<Agent>> {
    todo!("Task 3")
}
/// Returns the agent and the base commit.
pub fn prepare_worker() -> anyhow::Result<(Agent, String)> {
    todo!("Task 3")
}
pub fn launch_worker(agent: &Agent) -> anyhow::Result<String> {
    todo!("Task 3")
}
pub fn reusable(a: &Agent) -> Reuse {
    todo!("Task 3")
}
pub fn refresh_worktree(a: &Agent) -> anyhow::Result<String> {
    todo!("Task 3")
}
pub fn report_worker_stopped(name: &str) -> anyhow::Result<bool> {
    todo!("Task 3")
}
pub fn stop_worker(name: &str, remove_wt: bool) -> anyhow::Result<String> {
    todo!("Task 3")
}
/// Port of codexOverrides in workers.ts (pure; made pub for unit tests). No `node` argument: see ground rule 8.
pub fn codex_overrides(agent: &Agent, cli: &str, path_env: &str, trust: bool) -> Vec<String> {
    todo!("Task 3")
}
