pub mod commands;
pub mod core;
pub mod hooks;
pub mod infra;
pub mod mcp;
pub mod prompts;

use crate::core::db::{DEFAULT_STARTUP_STALL_SEC, DEFAULT_WORKER_SILENT_SEC};
use crate::core::workers::DEFAULT_TASK_BUDGET_MIN;
use commands::run::DEFAULT_RUN_BUDGET_MIN;
use commands::up::{
    BYPASS_CLAUDE_ARGS, BYPASS_CODEX_ARGS, DEFAULT_CHECK_TIMEOUT_SEC, SAFE_CODEX_ARGS,
};
use std::fs;
use std::io::Write;
use std::time::{SystemTime, UNIX_EPOCH};

fn help() -> String {
    format!(
        r#"agent-bus {version}: a lead agent (Claude Code by default) delegates to Codex CLI, Claude Code or Gemini CLI workers in tmux, then reviews and merges their work.

Usage (run inside your project's git repository):
  agent-bus up [--lead claude|codex|gemini] [--max-workers 3] [--max-rounds 3] [--session NAME] [--no-attach] [--safe] [--check CMD] [--layout background|split] [--task-budget-min N]
        Open the tmux session: the lead in `lead`, workers in a background `workers` window (default).
        --lead: the CLI that runs the lead (default: claude).
        --layout split: put workers beside the lead. F2 toggles lead/workers when available.
        Agents run without permission prompts or sandbox unless --safe is given.
        --check CMD: shell command run in the worker's worktree before a task is merged (e.g. "npm test");
        the merge is refused when it fails.
  agent-bus run "<goal>" [up options] [--run-budget-min N] [--pr]
  agent-bus run --spec FILE [up options] [--run-budget-min N] [--pr]
        Pursue one goal unattended; --run-budget-min defaults to {DEFAULT_RUN_BUDGET_MIN} minutes (0 disables).
        --pr: require a clean tree, work on a new run branch, then open one pull request.
  agent-bus run --resume [up options]
        Resume the saved goal and progress, or attach if its session is running.
  agent-bus status [--line | --reviews [N] | --progress]
        Show agents and tasks, a compact worker status line, or the last N review decisions (default 10).
  agent-bus view [lead|workers]
        Select and attach to a window (default: workers).
  agent-bus config check
        Validate agent-bus.toml and show its configured values without starting a session.
  agent-bus down [--remove-worktrees | --keep-worktrees]
        Close the session and remove clean, merged worker worktrees without open tasks.
        --remove-worktrees: remove all worker worktrees; --keep-worktrees: keep all.
  agent-bus install-skill [--force]
        Install the bundled worker-codex skill for Claude Code; --force replaces an existing install.
  agent-bus --version

Environment (read by `up` and `run`):
  AGENT_BUS_KEEP_WORKTREES=1  keep worker worktrees and build caches after approval and shutdown
  AGENT_BUS_SAFE_MODE=1     same as --safe
  AGENT_BUS_LAYOUT          background (default) or split; same as --layout
  AGENT_BUS_LEAD            claude (default), codex or gemini; same as --lead
  AGENT_BUS_LEAD_ARGS       extra flags for the lead of any kind (worker arguments never apply to the lead)
  AGENT_BUS_CODEX_BIN       default: codex
  AGENT_BUS_CODEX_ARGS      default: "{BYPASS_CODEX_ARGS}" ("{SAFE_CODEX_ARGS}" with --safe)
  AGENT_BUS_CLAUDE_BIN      default: claude
  AGENT_BUS_GEMINI_BIN      default: gemini
  AGENT_BUS_CLAUDE_ARGS     extra Claude lead flags, e.g. "--model opus" ({BYPASS_CLAUDE_ARGS} is added unless --safe)
  AGENT_BUS_CODEX_TRUST=0   do not mark worker worktrees as trusted in Codex
  AGENT_BUS_CODEX_STEER=0   hold task updates for a busy worker until its turn ends (default: typed at once)
  AGENT_BUS_ENTER_DELAY_MS  default: 700, pause before Enter when typing into a pane
  AGENT_BUS_CHECK_CMD       same as --check
  AGENT_BUS_STARTUP_STALL_SEC  default: {DEFAULT_STARTUP_STALL_SEC}, warn when a worker has not picked up its task; 0 disables
  AGENT_BUS_WORKER_SILENT_SEC  default: {DEFAULT_WORKER_SILENT_SEC}, warn when a busy worker's pane has not changed for this long; 0 disables
  AGENT_BUS_TASK_BUDGET_MIN  default: {DEFAULT_TASK_BUDGET_MIN}, warn once when a task exceeds this many minutes; same as --task-budget-min; 0 disables
  AGENT_BUS_RUN_BUDGET_MIN   default: {DEFAULT_RUN_BUDGET_MIN}, run budget in minutes; same as --run-budget-min; 0 disables
  AGENT_BUS_CHECK_TIMEOUT_SEC  default: {DEFAULT_CHECK_TIMEOUT_SEC}, the check command is killed after this

Internal commands: mcp, hook <codex-notify|claude-stop|claude-busy|claude-worker-stop|claude-worker-busy|gemini-worker-stop|gemini-worker-busy|gemini-lead-busy|gemini-lead-stop|worker-stop|worker-busy>, register-lead, mark-stopped <name>"#,
        version = env!("CARGO_PKG_VERSION")
    )
}

async fn dispatch(args: &[String]) -> anyhow::Result<()> {
    let cmd = args.first().map(String::as_str);
    let rest = args.get(1..).unwrap_or_default();
    match cmd {
        Some("up") => commands::up::up(rest),
        Some("run") => commands::run::run(rest),
        Some("config") => commands::config::config(rest),
        Some("status") if commands::args::flag(rest, "--line") => {
            commands::status::status_line();
            Ok(())
        }
        Some("status") => commands::status::status(),
        Some("view") => commands::view::view(rest),
        Some("down") => commands::down::down(rest),
        Some("install-skill") => commands::install_skill::install_skill(rest),
        Some("mcp") => mcp::server::run_mcp().await,
        Some("hook") => commands::internal::hook(rest).await,
        Some("register-lead") => commands::internal::register_lead(rest),
        Some("mark-stopped") => commands::internal::mark_stopped(rest).await,
        Some("--version" | "-v") => {
            println!("{}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        None | Some("help" | "--help" | "-h") => {
            println!("{}", help());
            Ok(())
        }
        Some(cmd) => anyhow::bail!("Unknown command: {cmd}\n\n{}", help()),
    }
}

// Gregorian civil date from days since 1970-01-01; the clock is UTC, independent of TZ.
fn iso_timestamp(time: SystemTime) -> String {
    let millis = match time.duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_millis() as i128,
        Err(e) => -(e.duration().as_millis() as i128),
    };
    let seconds = millis.div_euclid(1000);
    let z = seconds.div_euclid(86400) + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    year += i128::from(month <= 2);
    let day_seconds = seconds.rem_euclid(86400);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        day_seconds / 3600,
        day_seconds / 60 % 60,
        day_seconds % 60,
        millis.rem_euclid(1000)
    )
}

fn log_hook_error(dir: &std::path::Path, message: &str) -> anyhow::Result<()> {
    let logs = dir.join("logs");
    fs::create_dir_all(&logs)?;
    let mut log = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(logs.join("hooks.log"))?;
    writeln!(log, "{} {message}", iso_timestamp(SystemTime::now()))?;
    Ok(())
}

fn panic_message(payload: &(dyn std::any::Any + Send)) -> &str {
    payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("Unknown panic")
}

fn record_hook_error(message: &str) {
    let dir = std::env::var_os("AGENT_BUS_DIR").unwrap_or_else(|| ".".into());
    let _ = log_hook_error(std::path::Path::new(&dir), message);
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let is_hook = args.first().is_some_and(|cmd| cmd == "hook");
    let result = if is_hook {
        std::panic::set_hook(Box::new(|info| {
            record_hook_error(panic_message(info.payload()))
        }));
        match tokio::spawn(async move { dispatch(&args).await }).await {
            Ok(result) => result,
            Err(error) if error.is_panic() => Ok(()), // The panic hook already logged it.
            Err(error) => Err(error.into()),
        }
    } else {
        dispatch(&args).await
    };
    if let Err(error) = result {
        if is_hook {
            record_hook_error(&error.to_string());
            return;
        }
        eprintln!("agent-bus: {error}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn help_lists_all_commands_and_environment_variables() {
        let help = help();
        for name in [
            "up",
            "run",
            "--spec",
            "--resume",
            "--pr",
            "--run-budget-min",
            "AGENT_BUS_RUN_BUDGET_MIN",
            "config check",
            "status",
            "--reviews",
            "--progress",
            "view",
            "down",
            "install-skill",
            "mcp",
            "hook",
            "codex-notify",
            "claude-stop",
            "claude-busy",
            "gemini-worker-stop",
            "gemini-worker-busy",
            "gemini-lead-busy",
            "gemini-lead-stop",
            "|worker-stop|worker-busy>",
            "--lead claude|codex|gemini",
            "AGENT_BUS_LEAD ",
            "AGENT_BUS_LEAD_ARGS",
            "register-lead",
            "mark-stopped",
            "--version",
            "AGENT_BUS_SAFE_MODE",
            "AGENT_BUS_LAYOUT",
            "AGENT_BUS_CODEX_BIN",
            "AGENT_BUS_CODEX_ARGS",
            "AGENT_BUS_CLAUDE_BIN",
            "AGENT_BUS_GEMINI_BIN",
            "AGENT_BUS_CLAUDE_ARGS",
            "AGENT_BUS_CODEX_TRUST",
            "AGENT_BUS_CODEX_STEER",
            "AGENT_BUS_ENTER_DELAY_MS",
            "AGENT_BUS_CHECK_CMD",
            "AGENT_BUS_CHECK_TIMEOUT_SEC",
            "AGENT_BUS_STARTUP_STALL_SEC",
            "AGENT_BUS_WORKER_SILENT_SEC",
            "AGENT_BUS_TASK_BUDGET_MIN",
            "--task-budget-min",
        ] {
            assert!(help.contains(name), "help missing {name}");
        }
    }

    #[test]
    fn iso_timestamps_match_javascript_in_utc() {
        assert_eq!(iso_timestamp(UNIX_EPOCH), "1970-01-01T00:00:00.000Z");
        assert_eq!(
            iso_timestamp(UNIX_EPOCH - Duration::from_millis(1)),
            "1969-12-31T23:59:59.999Z"
        );
        assert_eq!(
            iso_timestamp(UNIX_EPOCH + Duration::from_millis(1709210096789)),
            "2024-02-29T12:34:56.789Z"
        );
        assert_eq!(
            iso_timestamp(UNIX_EPOCH + Duration::from_secs(4107542400)),
            "2100-03-01T00:00:00.000Z"
        );
    }

    #[test]
    fn hook_errors_create_log_directory_and_append_without_overwriting() {
        let dir = tempfile::tempdir().unwrap();
        log_hook_error(dir.path(), "first error").unwrap();
        log_hook_error(dir.path(), "second error").unwrap();
        let log = fs::read_to_string(dir.path().join("logs/hooks.log")).unwrap();
        let lines: Vec<_> = log.lines().collect();
        assert_eq!(lines.len(), 2);
        assert!(lines[0].ends_with("Z first error"));
        assert!(lines[1].ends_with("Z second error"));
        assert_eq!(lines[0].find(' '), Some(24));
        fs::write(dir.path().join("file"), "occupied").unwrap();
        assert!(log_hook_error(&dir.path().join("file"), "unwritable").is_err());
    }

    #[test]
    fn panic_messages_preserve_string_payloads() {
        assert_eq!(panic_message(&"borrowed panic"), "borrowed panic");
        assert_eq!(panic_message(&String::from("owned panic")), "owned panic");
        assert_eq!(panic_message(&42_u32), "Unknown panic");
    }
}
