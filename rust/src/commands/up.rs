#![allow(dead_code, unused_variables)]

pub const BYPASS_CODEX_ARGS: &str = "--dangerously-bypass-approvals-and-sandbox";
pub const SAFE_CODEX_ARGS: &str = "-s workspace-write -a never";
pub const DEFAULT_CHECK_TIMEOUT_SEC: u64 = 600;
pub const BYPASS_CLAUDE_ARGS: &str = "--dangerously-skip-permissions";
pub fn is_safe_mode(args: &[String]) -> bool {
    todo!("Task 5")
}
pub fn attach(tmux_bin: &str, session: &str) {
    todo!("Task 5")
}
pub fn up(args: &[String]) -> anyhow::Result<()> {
    todo!("Task 5")
}
