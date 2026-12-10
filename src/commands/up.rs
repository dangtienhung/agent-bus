use crate::commands::args::{flag, int_opt, nonnegative_int_opt, opt};
use crate::commands::run::RunConfig;
use crate::core::adapters::{
    codex_lead_overrides, gemini_lead_settings, BYPASS_CLAUDE_WORKER_ARGS, BYPASS_GEMINI_LEAD_ARGS,
    BYPASS_GEMINI_WORKER_ARGS, SAFE_CLAUDE_WORKER_ARGS, SAFE_CODEX_LEAD_ARGS,
    SAFE_GEMINI_LEAD_ARGS, SAFE_GEMINI_WORKER_ARGS,
};
use crate::core::config::{self, ProjectConfig};
use crate::core::context::{paths, self_exe, Paths, BUS_DIR_NAME};
use crate::core::db::{open_db, set_meta, DEFAULT_STARTUP_STALL_SEC, DEFAULT_WORKER_SILENT_SEC};
use crate::core::workers::DEFAULT_TASK_BUDGET_MIN;
use crate::infra::git::{current_branch, exclude_locally, git_root, has_commits, uncommitted};
use crate::infra::shell::{resolve_bin, shq, which};
use crate::infra::tmux::{Tmux, PANE_BORDER_FORMAT};
use crate::prompts::lead::{lead_prompt, LeadPromptOpts};
use std::fs;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::process::{Command, Stdio};

pub const BYPASS_CODEX_ARGS: &str = "--dangerously-bypass-approvals-and-sandbox";
pub const SAFE_CODEX_ARGS: &str = "-s workspace-write -a never";
pub const DEFAULT_CHECK_TIMEOUT_SEC: u64 = 600;
pub const BYPASS_CLAUDE_ARGS: &str = BYPASS_CLAUDE_WORKER_ARGS;
/// First prompt of an interactive Gemini lead, after its rules (Gemini has no system-prompt flag).
const GEMINI_READY_PROMPT: &str =
    "Reply in one line that you are ready, then wait for the user's request.";

#[derive(Debug, PartialEq, Eq)]
struct SessionSettings {
    lead_kind: String,
    layout: String,
    max_workers: u32,
    max_rounds: u32,
    check_cmd: String,
    task_budget_min: i64,
    safe: bool,
    keep_worktrees: bool,
    codex_bin: String,
    claude_bin: String,
    gemini_bin: String,
    codex_args: String,
    claude_worker_args: String,
    gemini_worker_args: String,
    role_implementer: String,
    role_reviewer: String,
    role_planner: String,
    role_tester: String,
    generic_agents: String,
}

fn session_settings(
    args: &[String],
    env: &dyn Fn(&str) -> Option<String>,
    file: Option<&ProjectConfig>,
) -> anyhow::Result<SessionSettings> {
    let defaults = ProjectConfig::default();
    let file = file.unwrap_or(&defaults);
    file.validate()
        .map_err(|error| anyhow::anyhow!("agent-bus.toml: {error}"))?;
    let limit = |option, variable, value: Option<u32>| -> anyhow::Result<u32> {
        let cli = opt(args, option, None);
        let env_value = env(variable);
        let name = if cli.is_none() && env_value.is_some() {
            format!("{option} / {variable}")
        } else {
            option.into()
        };
        let raw = config::resolve(cli, env_value, value.map(|n| n.to_string()), "3".into());
        Ok(int_opt(&[name.clone(), raw], &name, 3)?.try_into()?)
    };
    let safe = config::resolve(
        flag(args, "--safe").then_some(true),
        env("AGENT_BUS_SAFE_MODE").map(|raw| raw == "1"),
        file.session.safe,
        false,
    );
    let codex = file.agents.get("codex");
    let claude = file.agents.get("claude");
    let gemini = file.agents.get("gemini");
    Ok(SessionSettings {
        lead_kind: lead_kind(args, env("AGENT_BUS_LEAD"), file.session.lead.clone())?,
        layout: layout(
            args,
            env("AGENT_BUS_LAYOUT")
                .or_else(|| file.session.layout.clone())
                .as_deref(),
        )?,
        max_workers: limit(
            "--max-workers",
            "AGENT_BUS_MAX_WORKERS",
            file.session.max_workers,
        )?,
        max_rounds: limit(
            "--max-rounds",
            "AGENT_BUS_MAX_ROUNDS",
            file.session.max_rounds,
        )?,
        check_cmd: config::resolve(
            opt(args, "--check", None),
            env("AGENT_BUS_CHECK_CMD"),
            file.session.check.clone(),
            String::new(),
        )
        .trim_matches(|c: char| (c.is_whitespace() && c != '\u{85}') || c == '\u{feff}')
        .to_owned(),
        task_budget_min: {
            let env = env("AGENT_BUS_TASK_BUDGET_MIN");
            if flag(args, "--task-budget-min") || env.is_some() {
                task_budget(args, env.as_deref())?
            } else {
                file.session
                    .task_budget_min
                    .map(|n| n as i64)
                    .unwrap_or(DEFAULT_TASK_BUDGET_MIN)
            }
        },
        safe,
        keep_worktrees: config::resolve(
            None,
            env("AGENT_BUS_KEEP_WORKTREES").map(|raw| raw == "1"),
            file.session.keep_worktrees,
            false,
        ),
        codex_bin: config::resolve(
            None,
            env("AGENT_BUS_CODEX_BIN"),
            codex.and_then(|a| a.bin.clone()),
            "codex".into(),
        ),
        claude_bin: config::resolve(
            None,
            env("AGENT_BUS_CLAUDE_BIN"),
            claude.and_then(|a| a.bin.clone()),
            "claude".into(),
        ),
        gemini_bin: config::resolve(
            None,
            env("AGENT_BUS_GEMINI_BIN"),
            gemini.and_then(|a| a.bin.clone()),
            "gemini".into(),
        ),
        gemini_worker_args: gemini.and_then(|a| a.args.clone()).unwrap_or_else(|| {
            if safe {
                SAFE_GEMINI_WORKER_ARGS
            } else {
                BYPASS_GEMINI_WORKER_ARGS
            }
            .into()
        }),
        codex_args: config::resolve(
            None,
            env("AGENT_BUS_CODEX_ARGS"),
            codex.and_then(|a| a.args.clone()),
            if safe {
                SAFE_CODEX_ARGS
            } else {
                BYPASS_CODEX_ARGS
            }
            .into(),
        ),
        claude_worker_args: claude.and_then(|a| a.args.clone()).unwrap_or_else(|| {
            if safe {
                SAFE_CLAUDE_WORKER_ARGS
            } else {
                BYPASS_CLAUDE_ARGS
            }
            .into()
        }),
        role_implementer: file
            .roles
            .implementer
            .clone()
            .unwrap_or_else(|| "codex".into()),
        role_reviewer: file.roles.reviewer.clone().unwrap_or_default(),
        role_planner: file.roles.planner.clone().unwrap_or_default(),
        role_tester: file.roles.tester.clone().unwrap_or_default(),
        generic_agents: serde_json::to_string(&file.generic_agents())?,
    })
}

impl SessionSettings {
    fn meta_pairs(&self) -> [(&'static str, String); 19] {
        [
            ("lead_kind", self.lead_kind.clone()),
            ("layout", self.layout.clone()),
            ("keep_worktrees", self.keep_worktrees.to_string()),
            ("max_workers", self.max_workers.to_string()),
            ("max_rounds", self.max_rounds.to_string()),
            ("check_cmd", self.check_cmd.clone()),
            ("task_budget_min", self.task_budget_min.to_string()),
            (
                "permission_mode",
                if self.safe { "safe" } else { "bypass" }.into(),
            ),
            ("codex_bin", self.codex_bin.clone()),
            ("claude_bin", self.claude_bin.clone()),
            ("gemini_bin", self.gemini_bin.clone()),
            ("gemini_worker_args", self.gemini_worker_args.clone()),
            ("codex_args", self.codex_args.clone()),
            ("claude_worker_args", self.claude_worker_args.clone()),
            ("role_implementer", self.role_implementer.clone()),
            ("role_reviewer", self.role_reviewer.clone()),
            ("role_planner", self.role_planner.clone()),
            ("role_tester", self.role_tester.clone()),
            ("generic_agents", self.generic_agents.clone()),
        ]
    }
}

/// CLI > env > file > claude. File values are already validated by `ProjectConfig::validate`.
fn lead_kind(args: &[String], env: Option<String>, file: Option<String>) -> anyhow::Result<String> {
    let raw = if let Some(i) = args.iter().position(|arg| arg == "--lead") {
        args.get(i + 1).cloned().unwrap_or_default()
    } else {
        config::resolve(None, env, file, "claude".into())
    };
    anyhow::ensure!(
        matches!(raw.as_str(), "codex" | "claude" | "gemini"),
        "--lead / AGENT_BUS_LEAD must be codex, claude or gemini (got '{raw}')."
    );
    Ok(raw)
}

/// Lead flags: the kind's permission default, then `AGENT_BUS_CLAUDE_ARGS` (Claude leads only)
/// and `AGENT_BUS_LEAD_ARGS`. Worker arguments never apply to the lead.
fn lead_args(kind: &str, safe: bool, env: &dyn Fn(&str) -> Option<String>) -> String {
    let default = match (kind, safe) {
        ("codex", false) => BYPASS_CODEX_ARGS,
        ("codex", true) => SAFE_CODEX_LEAD_ARGS,
        ("gemini", false) => BYPASS_GEMINI_LEAD_ARGS,
        ("gemini", true) => SAFE_GEMINI_LEAD_ARGS,
        (_, false) => BYPASS_CLAUDE_ARGS,
        (_, true) => "",
    };
    let claude_extra = (kind == "claude")
        .then(|| env("AGENT_BUS_CLAUDE_ARGS"))
        .flatten();
    [
        Some(default.to_owned()),
        claude_extra,
        env("AGENT_BUS_LEAD_ARGS"),
    ]
    .into_iter()
    .flatten()
    .filter(|s| !s.is_empty())
    .collect::<Vec<_>>()
    .join(" ")
}

fn lead_name(kind: &str) -> &'static str {
    match kind {
        "codex" => "Codex",
        "gemini" => "Gemini",
        _ => "Claude",
    }
}

/// The lead's own bypass flag first, then the Claude and Codex worker flags.
fn bypass_notice(kind: &str) -> String {
    let mut flags = vec![match kind {
        "codex" => BYPASS_CODEX_ARGS,
        "gemini" => BYPASS_GEMINI_LEAD_ARGS,
        _ => BYPASS_CLAUDE_ARGS,
    }];
    for flag in [BYPASS_CLAUDE_ARGS, BYPASS_CODEX_ARGS] {
        if !flags.contains(&flag) {
            flags.push(flag);
        }
    }
    format!(
        "⚠ Agents run without permission prompts or sandbox ({}).",
        flags.join(", ")
    )
}

fn bypasses_permissions(args: &str) -> bool {
    [
        BYPASS_CODEX_ARGS,
        BYPASS_CLAUDE_ARGS,
        BYPASS_GEMINI_WORKER_ARGS,
        "--approval-mode yolo",
        "--approval-mode=yolo",
    ]
    .iter()
    .any(|flag| args.contains(flag))
}

pub fn attach(tmux_bin: &str, socket: Option<&str>, session: &str) {
    let inside = std::env::var_os("TMUX").is_some_and(|s| !s.is_empty());
    let mut command = Command::new(tmux_bin);
    if let Some(socket) = socket {
        command.args(["-S", socket]);
    }
    let _ = command
        .args([
            if inside {
                "switch-client"
            } else {
                "attach-session"
            },
            "-t",
            &format!("={session}"),
        ])
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status();
}

fn layout(args: &[String], env: Option<&str>) -> anyhow::Result<String> {
    let raw = if let Some(i) = args.iter().position(|arg| arg == "--layout") {
        args.get(i + 1).map(String::as_str).unwrap_or("")
    } else {
        env.unwrap_or("background")
    };
    anyhow::ensure!(
        matches!(raw, "background" | "split"),
        "--layout / AGENT_BUS_LAYOUT must be background or split (got '{raw}')."
    );
    Ok(raw.to_owned())
}

fn bind_view_toggle(tmux: &Tmux, target: &str) -> anyhow::Result<bool> {
    let marker = tmux.run(&["set-option", "-t", target, "@agent_bus", "1"]);
    anyhow::ensure!(marker.ok, "{}", marker.stderr.trim());
    let binding = tmux.run(&["list-keys", "-T", "root", "F2"]);
    if binding.ok
        && !binding.stdout.trim().is_empty()
        && !(binding.stdout.contains("#{@agent_bus}")
            && binding.stdout.contains("agent-bus: no workers yet"))
    {
        return Ok(false);
    }
    // Window targets are relative to the invoking client, with exact window names.
    let toggle = r#"if-shell -F '#{==:#{window_name},workers}' 'select-window -t :=lead' { if-shell -F '#{W:#{?#{==:#{window_name},workers},1,}}' 'select-window -t :=workers' "display-message 'agent-bus: no workers yet'" }"#;
    let result = tmux.run(&[
        "bind-key",
        "-n",
        "F2",
        "if-shell",
        "-F",
        "#{@agent_bus}",
        toggle,
        "send-keys F2",
    ]);
    anyhow::ensure!(result.ok, "{}", result.stderr.trim());
    Ok(true)
}

fn check_timeout(raw: Option<&str>) -> anyhow::Result<u64> {
    let name = "AGENT_BUS_CHECK_TIMEOUT_SEC";
    let raw = raw.unwrap_or("600");
    if !raw.is_empty() {
        if let Ok(n) = int_opt(
            &[name.to_owned(), raw.to_owned()],
            name,
            DEFAULT_CHECK_TIMEOUT_SEC as i64,
        ) {
            return Ok(n as u64);
        }
    }
    anyhow::bail!("AGENT_BUS_CHECK_TIMEOUT_SEC must be a positive integer (seconds).")
}

fn startup_stall_timeout(raw: Option<&str>) -> anyhow::Result<u64> {
    let name = "AGENT_BUS_STARTUP_STALL_SEC";
    let default = DEFAULT_STARTUP_STALL_SEC.to_string();
    let raw = raw.unwrap_or(&default);
    if !raw.is_empty() {
        if let Ok(n) =
            nonnegative_int_opt(&[name.into(), raw.into()], name, DEFAULT_STARTUP_STALL_SEC)
        {
            return Ok(n as u64);
        }
    }
    anyhow::bail!("AGENT_BUS_STARTUP_STALL_SEC must be a non-negative integer (seconds).")
}

fn worker_silent_timeout(raw: Option<&str>) -> anyhow::Result<u64> {
    let name = "AGENT_BUS_WORKER_SILENT_SEC";
    let default = DEFAULT_WORKER_SILENT_SEC.to_string();
    let raw = raw.unwrap_or(&default);
    if !raw.is_empty() {
        if let Ok(n) =
            nonnegative_int_opt(&[name.into(), raw.into()], name, DEFAULT_WORKER_SILENT_SEC)
        {
            return Ok(n as u64);
        }
    }
    anyhow::bail!("AGENT_BUS_WORKER_SILENT_SEC must be a non-negative integer (seconds).")
}

fn task_budget(args: &[String], env: Option<&str>) -> anyhow::Result<i64> {
    let name = "--task-budget-min / AGENT_BUS_TASK_BUDGET_MIN";
    let default = DEFAULT_TASK_BUDGET_MIN.to_string();
    let raw = if let Some(i) = args.iter().position(|arg| arg == "--task-budget-min") {
        args.get(i + 1).map(String::as_str).unwrap_or("")
    } else {
        env.unwrap_or(&default)
    };
    if !raw.is_empty() {
        if let Ok(n) =
            nonnegative_int_opt(&[name.into(), raw.into()], name, DEFAULT_TASK_BUDGET_MIN)
        {
            return Ok(n);
        }
    }
    anyhow::bail!("{name} must be a non-negative integer (minutes).")
}

// Fixed layouts preserve JSON.stringify insertion order and omit its trailing newline.
fn mcp_config(cli: &str, dir: &str) -> anyhow::Result<String> {
    Ok(format!(
        r#"{{
  "mcpServers": {{
    "agent-bus": {{
      "type": "stdio",
      "command": {},
      "args": [
        "mcp"
      ],
      "env": {{
        "AGENT_NAME": "lead",
        "AGENT_BUS_DIR": {}
      }}
    }}
  }}
}}"#,
        serde_json::to_string(cli)?,
        serde_json::to_string(dir)?
    ))
}
fn claude_settings(cli: &str, dir: &str) -> anyhow::Result<String> {
    let hook = |kind| {
        serde_json::to_string(&format!(
            "AGENT_BUS_DIR={} {} hook {kind}",
            shq(dir),
            shq(cli)
        ))
    };
    Ok(format!(
        r#"{{
  "hooks": {{
    "Stop": [
      {{
        "hooks": [
          {{
            "type": "command",
            "command": {}
          }}
        ]
      }}
    ],
    "UserPromptSubmit": [
      {{
        "hooks": [
          {{
            "type": "command",
            "command": {}
          }}
        ]
      }}
    ]
  }},
  "permissions": {{
    "allow": [
      "mcp__agent-bus"
    ]
  }}
}}"#,
        hook("claude-stop")?,
        hook("claude-busy")?
    ))
}
fn lead_settings_path(p: &Paths) -> std::path::PathBuf {
    p.run.join("lead-settings.json")
}

struct LeadLaunch<'a> {
    kind: &'a str,
    bin: &'a str,
    args: &'a str,
    /// Codex leads only: the `-c` overrides, including `developer_instructions`.
    codex_overrides: &'a [String],
}

fn lead_script(root: &str, dir: &str, cli: &str, lead: &LeadLaunch, p: &Paths) -> String {
    let start = p.run.join("start-prompt.txt");
    let start = start
        .is_file()
        .then(|| format!("\"$(cat {})\"", shq(&start.to_string_lossy())));
    let prompt = shq(&p.lead_prompt.to_string_lossy());
    let bin = shq(lead.bin);
    let join = |words: Vec<String>, separator: &str| {
        words
            .into_iter()
            .filter(|word| !word.is_empty())
            .collect::<Vec<_>>()
            .join(separator)
    };
    let (setup, command) = match lead.kind {
        "codex" => {
            let mut words = vec![bin, lead.args.to_owned(), "-C".into(), shq(root)];
            for value in lead.codex_overrides {
                words.extend(["-c".into(), shq(value)]);
            }
            words.extend(start);
            (String::new(), join(words, " \\\n  "))
        }
        "gemini" => {
            // Gemini has no system-prompt flag: the rules open the first prompt.
            let first = match start {
                Some(start) => format!("\"$(cat {prompt})\"{}{start}", shq("\n\n")),
                None => format!(
                    "\"$(cat {prompt})\"{}",
                    shq(&format!("\n\n{GEMINI_READY_PROMPT}"))
                ),
            };
            (
                format!(
                    "export GEMINI_CLI_SYSTEM_SETTINGS_PATH={}\n",
                    shq(&lead_settings_path(p).to_string_lossy())
                ),
                join(vec![bin, lead.args.to_owned(), "-i".into(), first], " "),
            )
        }
        _ => (
            "export MCP_TOOL_TIMEOUT=\"${MCP_TOOL_TIMEOUT:-1800000}\"\n".into(),
            format!(
                "{bin} {args} \\\n  --mcp-config {mcp} \\\n  --settings {settings} \\\n  --append-system-prompt \"$(cat {prompt})\"{initial}",
                args = lead.args,
                mcp = shq(&p.mcp_config.to_string_lossy()),
                settings = shq(&p.claude_settings.to_string_lossy()),
                initial = start
                    .map(|start| format!(" \\\n  {start}"))
                    .unwrap_or_default()
            ),
        ),
    };
    format!(
        r#"#!/usr/bin/env bash
# Generated by agent-bus: {name} lead
cd {root}
export AGENT_BUS_DIR={dir}
{setup}{cli} register-lead --pane "$TMUX_PANE"
{command}
status=$?
{cli} mark-stopped lead >/dev/null 2>&1
echo
echo "[agent-bus] {name} lead exited (exit $status)."
echo "[agent-bus] Restart it here: bash .agent-bus/run/lead.sh   (or close everything: agent-bus down)"
exec "${{SHELL:-bash}}"
"#,
        name = lead_name(lead.kind),
        root = shq(root),
        dir = shq(dir),
        cli = shq(cli),
    )
}

pub fn up(args: &[String]) -> anyhow::Result<()> {
    start_session(args, None)
}

pub(super) fn start_session(args: &[String], run: Option<RunConfig>) -> anyhow::Result<()> {
    layout(args, std::env::var("AGENT_BUS_LAYOUT").ok().as_deref())?;
    for bin in ["tmux", "git"] {
        if !which(bin) {
            anyhow::bail!(
                "'{bin}' is not installed. Install it first (macOS: brew install {bin})."
            );
        }
    }
    let codex_bin = std::env::var("AGENT_BUS_CODEX_BIN").unwrap_or_else(|_| "codex".into());
    let claude_bin_before_file =
        std::env::var("AGENT_BUS_CLAUDE_BIN").unwrap_or_else(|_| "claude".into());
    for bin in [&codex_bin, &claude_bin_before_file] {
        if !which(bin) {
            eprintln!("⚠ '{bin}' was not found in PATH.");
        }
    }
    let root = git_root(&std::env::current_dir()?)?;
    let root_path = Path::new(&root);
    if !has_commits(root_path) {
        anyhow::bail!("The repository has no commits yet. Commit at least once first.");
    }
    let mut branch = current_branch(root_path)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow::anyhow!("HEAD is detached. Check out a branch first."))?;
    let dir = root_path.join(BUS_DIR_NAME);
    std::env::set_var("AGENT_BUS_DIR", &dir);
    let p = paths(&dir);
    for d in [&p.worktrees, &p.run, &p.logs] {
        fs::create_dir_all(d)?;
    }
    exclude_locally(root_path, &format!("{BUS_DIR_NAME}/"))?;
    let dirty = uncommitted(root_path)?.len();
    let basename = root_path.file_name().unwrap_or_default().to_string_lossy();
    if dirty > 0 {
        eprintln!("⚠ {dirty} uncommitted change(s) in {root}. Workers start from the last commit and will not see them, and approved work is merged into this checkout. Commit or stash first, or try agent-bus in a separate worktree:\n  git worktree add -b agent-bus-try ../{basename}-agent-bus && cd ../{basename}-agent-bus && agent-bus up");
    }
    let session = opt(args, "--session", None).unwrap_or_else(|| {
        format!(
            "agents-{}",
            basename
                .encode_utf16()
                .map(|c| {
                    if c < 128 && (c as u8).is_ascii_alphanumeric()
                        || c == u16::from(b'_')
                        || c == u16::from(b'-')
                    {
                        char::from(c as u8)
                    } else {
                        '_'
                    }
                })
                .collect::<String>()
        )
    });
    let tmux_bin = resolve_bin("tmux");
    let tmux = Tmux::new(None, tmux_bin.clone());
    if let Some(config) = &run {
        let db = open_db(&dir)?;
        if config.attach_existing(&db, &p, args, &tmux_bin)? {
            return Ok(());
        }
    }
    if tmux.has_session(&session) {
        anyhow::ensure!(
            run.is_none(),
            "A session is already running. Use agent-bus down or agent-bus run --resume."
        );
        println!("Session '{session}' is already running; attaching.");
        if !flag(args, "--no-attach") {
            attach(&tmux_bin, None, &session);
        }
        return Ok(());
    }
    let file = config::load(root_path)?;
    if file.is_some() {
        println!("Using agent-bus.toml.");
    }
    let settings = session_settings(args, &|key| std::env::var(key).ok(), file.as_ref())?;
    let SessionSettings {
        max_workers,
        max_rounds,
        safe,
        ref layout,
        ref check_cmd,
        ref claude_bin,
        ref lead_kind,
        ..
    } = settings;
    for (resolved, original) in [
        (&settings.codex_bin, &codex_bin),
        (claude_bin, &claude_bin_before_file),
    ] {
        if resolved != original && !which(resolved) {
            eprintln!("⚠ '{resolved}' was not found in PATH.");
        }
    }
    // Codex and Claude binaries are checked above; a Gemini binary only matters as the lead.
    if lead_kind == "gemini" && !which(&settings.gemini_bin) {
        eprintln!("⚠ '{}' was not found in PATH.", settings.gemini_bin);
    }
    let generic_agents = file
        .as_ref()
        .map(ProjectConfig::generic_agents)
        .unwrap_or_default();
    for (name, definition) in &generic_agents {
        let binary = &definition.command[0];
        if !binary.contains('{') && !which(binary) {
            eprintln!("⚠ '{binary}' was not found in PATH.");
        }
        if safe && bypasses_permissions(&definition.command.join(" ")) {
            eprintln!("⚠ agents.{name}.command contains a permission-bypass flag that overrides safe-mode defaults.");
        }
    }
    if safe {
        for (name, args) in [
            (
                "codex_args (AGENT_BUS_CODEX_ARGS / agents.codex.args)",
                &settings.codex_args,
            ),
            (
                "claude_worker_args (agents.claude.args)",
                &settings.claude_worker_args,
            ),
            (
                "gemini_worker_args (agents.gemini.args)",
                &settings.gemini_worker_args,
            ),
        ] {
            if bypasses_permissions(args) {
                eprintln!(
                    "⚠ {name} contains a permission-bypass flag that overrides safe-mode defaults."
                );
            }
        }
        if bypasses_permissions(&std::env::var("AGENT_BUS_LEAD_ARGS").unwrap_or_default()) {
            eprintln!("⚠ AGENT_BUS_LEAD_ARGS contains a permission-bypass flag that overrides safe-mode defaults.");
        }
    }
    let db = open_db(&dir)?;
    let cli = self_exe()?.to_string_lossy().into_owned();
    // Refuse unusable Gemini lead paths before the session state changes.
    let gemini_settings = if lead_kind == "gemini" {
        Some(gemini_lead_settings(&dir, &cli)?)
    } else {
        None
    };
    let timeout = check_timeout(std::env::var("AGENT_BUS_CHECK_TIMEOUT_SEC").ok().as_deref())?;
    let startup_stall =
        startup_stall_timeout(std::env::var("AGENT_BUS_STARTUP_STALL_SEC").ok().as_deref())?;
    let worker_silent =
        worker_silent_timeout(std::env::var("AGENT_BUS_WORKER_SILENT_SEC").ok().as_deref())?;
    let run_prompt = if let Some(config) = &run {
        let (run_branch, prompt) = config.prepare(&db, root_path, &p, &branch)?;
        branch = run_branch;
        Some(prompt)
    } else {
        // An interactive up must not replay a previous run's goal.
        let initial = p.run.join("start-prompt.txt");
        if initial.exists() {
            fs::remove_file(initial)?;
        }
        None
    };
    let codex_trust = std::env::var("AGENT_BUS_CODEX_TRUST").unwrap_or_else(|_| "1".into());
    let path_env = std::env::var("PATH").unwrap_or_default();
    let meta = [
        ("root", root.clone()),
        ("main_branch", branch.clone()),
        ("cli", cli.clone()),
        ("tmux_bin", tmux_bin.clone()),
        ("codex_trust", codex_trust.clone()),
        (
            "codex_steer",
            std::env::var("AGENT_BUS_CODEX_STEER").unwrap_or_else(|_| "1".into()),
        ),
        ("path_env", path_env.clone()),
        ("session", session.clone()),
        ("check_timeout_sec", timeout.to_string()),
        ("startup_stall_sec", startup_stall.to_string()),
        ("worker_silent_sec", worker_silent.to_string()),
    ];
    for (k, v) in meta.into_iter().chain(settings.meta_pairs()) {
        set_meta(&db, k, &v)?;
    }
    let prompt = lead_prompt(&LeadPromptOpts {
        lead_kind,
        max_workers,
        max_rounds,
        main_branch: &branch,
        check_cmd: Some(check_cmd),
        run: run_prompt,
        generic_agents: generic_agents.into_keys().collect(),
    });
    fs::write(&p.lead_prompt, &prompt)?;
    let dir_text = dir.to_string_lossy();
    // Write only the files the selected lead reads.
    let codex_overrides = match lead_kind.as_str() {
        "codex" => codex_lead_overrides(
            &dir,
            &cli,
            &path_env,
            root_path,
            codex_trust == "1",
            &prompt,
        ),
        "gemini" => {
            let settings = gemini_settings.expect("Gemini lead settings");
            fs::write(
                lead_settings_path(&p),
                serde_json::to_vec_pretty(&settings)?,
            )?;
            vec![]
        }
        _ => {
            fs::write(&p.mcp_config, mcp_config(&cli, &dir_text)?)?;
            fs::write(&p.claude_settings, claude_settings(&cli, &dir_text)?)?;
            vec![]
        }
    };
    let lead_flags = lead_args(lead_kind, safe, &|key| std::env::var(key).ok());
    let lead = LeadLaunch {
        kind: lead_kind,
        bin: match lead_kind.as_str() {
            "codex" => &settings.codex_bin,
            "gemini" => &settings.gemini_bin,
            _ => claude_bin,
        },
        args: &lead_flags,
        codex_overrides: &codex_overrides,
    };
    let lead_file = p.run.join("lead.sh");
    let mut script = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o755)
        .open(&lead_file)?;
    script.write_all(lead_script(&root, &dir_text, &cli, &lead, &p).as_bytes())?;
    tmux.must(&[
        "new-session",
        "-d",
        "-s",
        &session,
        "-n",
        "lead",
        "-x",
        "240",
        "-y",
        "60",
        "-c",
        &root,
        &format!("bash {}", shq(&lead_file.to_string_lossy())),
    ])?;
    let socket = tmux
        .must(&[
            "display-message",
            "-p",
            "-t",
            &format!("={session}:"),
            "#{socket_path}",
        ])?
        .trim()
        .to_owned();
    set_meta(&db, "tmux_socket", &socket)?;
    let t = Tmux::new(Some(socket.clone()), tmux_bin.clone());
    let target = format!("={session}:");
    t.run(&["set-option", "-t", &target, "mouse", "on"]);
    let status_command = format!(
        "#(AGENT_BUS_DIR={} {} status --line 2>/dev/null)",
        shq(&dir_text),
        shq(&cli)
    );
    let status_setup = [
        ("status-right-length", "120"),
        ("status-interval", "2"),
        ("status-right", status_command.as_str()),
    ]
    .map(|(option, value)| t.run(&["set-option", "-t", &target, option, value]));
    if let Some(result) = status_setup.iter().find(|result| !result.ok) {
        eprintln!("  Could not set up the tmux status line (tmux compatibility?): {}; agent-bus view still works.", result.stderr.trim());
    }
    t.run(&[
        "set-option",
        "-w",
        "-t",
        &target,
        "pane-border-status",
        "top",
    ]);
    t.run(&[
        "set-option",
        "-w",
        "-t",
        &target,
        "pane-border-format",
        PANE_BORDER_FORMAT,
    ]);
    let f2_available = match bind_view_toggle(&t, &target) {
        Ok(true) => true,
        Ok(false) => {
            println!(
                "  F2 was left alone because it is already bound; `agent-bus view` still works."
            );
            false
        }
        Err(error) => {
            eprintln!("  Could not set up the tmux F2 toggle (tmux compatibility?): {error}; agent-bus view still works.");
            false
        }
    };
    if run.is_some() {
        println!("✔ Opened tmux session '{session}' for an unattended run. Follow it with agent-bus status or agent-bus view lead.");
    } else {
        println!(
            "✔ Opened tmux session '{session}'. Type your request in the {} lead's `lead` window.",
            lead_name(lead_kind)
        );
    }
    if !safe {
        println!("{}", bypass_notice(lead_kind));
        println!(
            "  Use `agent-bus up --safe` to keep Codex sandboxed and Claude asking for permission."
        );
    }
    if layout == "background" {
        println!("  Codex workers appear in the background `workers` window when the lead delegates work.");
        if f2_available {
            println!("  Use F2 to toggle lead/workers, or `agent-bus view [lead|workers]`. Quit with: agent-bus down");
        } else {
            println!("  Use `agent-bus view [lead|workers]` to select a window. Quit with: agent-bus down");
        }
    } else {
        println!("  Codex workers appear on the right of the lead (--layout split).");
        println!("  Quit with: agent-bus down");
    }
    if !flag(args, "--no-attach") {
        attach(&tmux_bin, Some(&socket), &session);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::db::get_meta;
    use crate::infra::shell::{run, RunOptions};

    fn claude_lead<'a>(bin: &'a str, args: &'a str) -> LeadLaunch<'a> {
        LeadLaunch {
            kind: "claude",
            bin,
            args,
            codex_overrides: &[],
        }
    }

    /// Runs a lead script up to the CLI call with a fake binary that records its argv and
    /// the given environment variable, NUL-separated: [env value, args...].
    fn lead_argv(script: &str, root: &Path, env: &str) -> Vec<String> {
        let capture = root.join("argv");
        let r = run(
            "bash",
            &[],
            &RunOptions {
                input: script.split_once("status=$?").map(|(before, _)| before),
                env: vec![
                    ("CAPTURE".into(), capture.to_string_lossy().into_owned()),
                    ("CAPTURE_ENV".into(), env.into()),
                ],
                ..Default::default()
            },
        );
        assert!(r.ok, "{}", r.stderr);
        let argv = fs::read_to_string(capture).unwrap();
        argv.split_terminator('\0').map(String::from).collect()
    }

    fn fake_bin(root: &Path, name: &str) -> String {
        use std::os::unix::fs::PermissionsExt;
        let bin = root.join(name);
        fs::write(
            &bin,
            "#!/usr/bin/env bash\nprintf '%s\\0' \"${!CAPTURE_ENV}\" \"$@\" > \"$CAPTURE\"\n",
        )
        .unwrap();
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
        bin.to_string_lossy().into_owned()
    }

    #[test]
    fn session_settings_lead_kind_prefers_cli_then_env_then_file_and_names_its_source() {
        let s = |v: &str| Some(v.to_owned());
        assert_eq!(lead_kind(&[], None, None).unwrap(), "claude");
        assert_eq!(lead_kind(&[], None, s("gemini")).unwrap(), "gemini");
        assert_eq!(lead_kind(&[], s("codex"), s("gemini")).unwrap(), "codex");
        let cli = ["--lead".to_owned(), "gemini".to_owned()];
        assert_eq!(lead_kind(&cli, s("codex"), s("claude")).unwrap(), "gemini");
        for raw in ["", "x", "Codex", " claude", "generic"] {
            let expected =
                format!("--lead / AGENT_BUS_LEAD must be codex, claude or gemini (got '{raw}').");
            assert_eq!(
                lead_kind(&[], s(raw), None).unwrap_err().to_string(),
                expected
            );
            assert_eq!(
                lead_kind(&["--lead".into(), raw.into()], s("codex"), None)
                    .unwrap_err()
                    .to_string(),
                expected
            );
            let error = session_settings(
                &[],
                &|key| (key == "AGENT_BUS_LEAD").then(|| raw.to_owned()),
                None,
            )
            .unwrap_err()
            .to_string();
            assert_eq!(error, expected);
        }
        assert!(lead_kind(&["--lead".into()], None, None).is_err());
        let file: ProjectConfig = toml::from_str("[session]\nlead = 'x'").unwrap();
        assert_eq!(
            session_settings(&[], &|_| None, Some(&file))
                .unwrap_err()
                .to_string(),
            "agent-bus.toml: session.lead must be codex, claude or gemini (got 'x')"
        );
        let settings = session_settings(&["--lead".into(), "codex".into()], &|_| None, None);
        assert!(settings
            .unwrap()
            .meta_pairs()
            .contains(&("lead_kind", "codex".into())));
    }

    #[test]
    fn lead_args_use_lead_defaults_and_never_worker_args() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |key: &str| {
                pairs
                    .iter()
                    .find(|(name, _)| *name == key)
                    .map(|(_, value)| (*value).to_owned())
            }
        };
        let none = env(&[]);
        assert_eq!(lead_args("claude", false, &none), BYPASS_CLAUDE_ARGS);
        assert_eq!(lead_args("claude", true, &none), "");
        assert_eq!(lead_args("codex", false, &none), BYPASS_CODEX_ARGS);
        assert_eq!(lead_args("codex", true, &none), SAFE_CODEX_LEAD_ARGS);
        assert_eq!(lead_args("gemini", false, &none), BYPASS_GEMINI_LEAD_ARGS);
        assert_eq!(lead_args("gemini", true, &none), SAFE_GEMINI_LEAD_ARGS);
        let extra = env(&[
            ("AGENT_BUS_CLAUDE_ARGS", "--model opus"),
            ("AGENT_BUS_LEAD_ARGS", "--lead-extra"),
            ("AGENT_BUS_CODEX_ARGS", "--worker-codex"),
        ]);
        assert_eq!(
            lead_args("claude", false, &extra),
            format!("{BYPASS_CLAUDE_ARGS} --model opus --lead-extra")
        );
        assert_eq!(
            lead_args("claude", true, &extra),
            "--model opus --lead-extra"
        );
        assert_eq!(
            lead_args("codex", true, &extra),
            format!("{SAFE_CODEX_LEAD_ARGS} --lead-extra")
        );
        assert_eq!(lead_args("gemini", true, &extra), "--lead-extra");
        // Worker arguments from the project file never reach the lead either.
        let file: ProjectConfig = toml::from_str(
            "[agents.codex]\nargs='--file-codex'\n[agents.claude]\nargs='--file-claude'\n[agents.gemini]\nargs='--file-gemini'",
        )
        .unwrap();
        let settings = session_settings(&[], &none, Some(&file)).unwrap();
        for kind in ["claude", "codex", "gemini"] {
            let args = lead_args(kind, settings.safe, &none);
            assert!(
                !args.contains("--file-") && !args.contains("--worker"),
                "{args}"
            );
        }
    }

    #[test]
    fn lead_messages_name_the_lead_and_keep_claude_wording() {
        assert_eq!(
            bypass_notice("claude"),
            format!(
                "⚠ Agents run without permission prompts or sandbox ({BYPASS_CLAUDE_ARGS}, {BYPASS_CODEX_ARGS})."
            )
        );
        assert_eq!(
            bypass_notice("codex"),
            format!(
                "⚠ Agents run without permission prompts or sandbox ({BYPASS_CODEX_ARGS}, {BYPASS_CLAUDE_ARGS})."
            )
        );
        assert_eq!(
            bypass_notice("gemini"),
            format!(
                "⚠ Agents run without permission prompts or sandbox ({BYPASS_GEMINI_LEAD_ARGS}, {BYPASS_CLAUDE_ARGS}, {BYPASS_CODEX_ARGS})."
            )
        );
        assert_eq!(lead_name("claude"), "Claude");
        assert_eq!(lead_name("codex"), "Codex");
        assert_eq!(lead_name("gemini"), "Gemini");
    }

    /// The Claude lead script before lead selection existed, kept verbatim as the reference.
    fn previous_claude_lead_script(
        root: &str,
        dir: &str,
        cli: &str,
        claude: &str,
        args: &str,
        p: &Paths,
    ) -> String {
        let initial = p.run.join("start-prompt.txt");
        let initial = if initial.is_file() {
            format!(" \\\n  \"$(cat {})\"", shq(&initial.to_string_lossy()))
        } else {
            String::new()
        };
        format!(
            r#"#!/usr/bin/env bash
# Generated by agent-bus: Claude lead
cd {root}
export AGENT_BUS_DIR={dir}
export MCP_TOOL_TIMEOUT="${{MCP_TOOL_TIMEOUT:-1800000}}"
{cli} register-lead --pane "$TMUX_PANE"
{claude} {args} \
  --mcp-config {mcp} \
  --settings {settings} \
  --append-system-prompt "$(cat {prompt})"{initial}
status=$?
{cli} mark-stopped lead >/dev/null 2>&1
echo
echo "[agent-bus] Claude lead exited (exit $status)."
echo "[agent-bus] Restart it here: bash .agent-bus/run/lead.sh   (or close everything: agent-bus down)"
exec "${{SHELL:-bash}}"
"#,
            root = shq(root),
            dir = shq(dir),
            cli = shq(cli),
            claude = shq(claude),
            mcp = shq(&p.mcp_config.to_string_lossy()),
            settings = shq(&p.claude_settings.to_string_lossy()),
            prompt = shq(&p.lead_prompt.to_string_lossy())
        )
    }

    #[test]
    fn lead_script_for_claude_is_byte_identical_to_before() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("it's $(root)");
        let dir = root.join(BUS_DIR_NAME);
        let p = paths(&dir);
        fs::create_dir_all(&p.run).unwrap();
        let (root, dir) = (root.to_string_lossy(), dir.to_string_lossy());
        for start in [false, true] {
            if start {
                fs::write(p.run.join("start-prompt.txt"), "Start").unwrap();
            }
            for args in [
                "",
                BYPASS_CLAUDE_ARGS,
                "--dangerously-skip-permissions --model 'a b'",
            ] {
                assert_eq!(
                    lead_script(
                        &root,
                        &dir,
                        "/bin/agent bus",
                        &claude_lead("/bin/claude", args),
                        &p
                    ),
                    previous_claude_lead_script(
                        &root,
                        &dir,
                        "/bin/agent bus",
                        "/bin/claude",
                        args,
                        &p
                    )
                );
            }
        }
    }

    #[test]
    fn lead_script_for_codex_passes_overrides_rules_and_goal() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("it's $(root)");
        let dir = root.join(BUS_DIR_NAME);
        let p = paths(&dir);
        fs::create_dir_all(&p.run).unwrap();
        let codex = fake_bin(&root, "fake codex");
        let prompt = "Lead rules with 'quotes', \"double\", $HOME and $(touch INJECTED)\nline two";
        let overrides = codex_lead_overrides(&dir, "/bin/agent-bus", "/bin", &root, true, prompt);
        let script = |args: &str| {
            lead_script(
                &root.to_string_lossy(),
                &dir.to_string_lossy(),
                "true",
                &LeadLaunch {
                    kind: "codex",
                    bin: &codex,
                    args,
                    codex_overrides: &overrides,
                },
                &p,
            )
        };
        let bypass = script(&lead_args("codex", false, &|_| None));
        assert!(bypass.starts_with("#!/usr/bin/env bash\n# Generated by agent-bus: Codex lead\n"));
        assert!(bypass.contains("[agent-bus] Codex lead exited (exit $status)."));
        assert!(!bypass.contains("MCP_TOOL_TIMEOUT") && !bypass.contains("--append-system-prompt"));
        let argv = lead_argv(&bypass, &root, "AGENT_BUS_DIR");
        assert_eq!(argv[0], dir.to_string_lossy());
        let mut expected = vec![
            BYPASS_CODEX_ARGS.to_owned(),
            "-C".into(),
            root.to_string_lossy().into_owned(),
        ];
        for value in &overrides {
            expected.extend(["-c".into(), value.clone()]);
        }
        assert_eq!(argv[1..], expected[..]);
        assert!(argv.contains(&format!(
            "developer_instructions={}",
            crate::infra::shell::toml_str(prompt)
        )));
        assert!(argv
            .iter()
            .any(|a| a == "mcp_servers.agent_bus.tool_timeout_sec=1800"));
        assert!(argv.iter().any(|a| a.contains("\"--agent\",\"lead\"")));
        // Optional: `REAL_CODEX=$(command -v codex) cargo test lead_script` checks that a real
        // Codex accepts the generated lead flags and overrides.
        if let Some(real_codex) = std::env::var_os("REAL_CODEX").filter(|s| !s.is_empty()) {
            let r = std::process::Command::new(real_codex)
                .args(&argv[1..])
                .args(["features", "list"])
                .output()
                .unwrap();
            assert!(
                r.status.success(),
                "Real Codex rejected the lead flags: {}",
                String::from_utf8_lossy(&r.stderr)
            );
        }

        fs::write(
            p.run.join("start-prompt.txt"),
            "Start the run: $(touch INJECTED)\n",
        )
        .unwrap();
        let safe = script(&lead_args("codex", true, &|_| None));
        let argv = lead_argv(&safe, &root, "AGENT_BUS_DIR");
        assert_eq!(
            argv[1..6],
            ["-s", "workspace-write", "-a", "on-request", "-C"]
        );
        assert!(!argv.iter().any(|a| a == BYPASS_CODEX_ARGS));
        assert_eq!(argv.last().unwrap(), "Start the run: $(touch INJECTED)");
        assert!(!root.join("INJECTED").exists());
        let parsed = run(
            "bash",
            &["-n"],
            &RunOptions {
                input: Some(&safe),
                ..Default::default()
            },
        );
        assert!(parsed.ok, "{}", parsed.stderr);
    }

    #[test]
    fn lead_script_for_gemini_exports_settings_and_puts_rules_first() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("it's $(root)");
        let dir = root.join(BUS_DIR_NAME);
        let p = paths(&dir);
        fs::create_dir_all(&p.run).unwrap();
        fs::write(&p.lead_prompt, "Lead rules $(touch INJECTED)\n").unwrap();
        let gemini = fake_bin(&root, "fake gemini");
        let script = |args: &str| {
            lead_script(
                &root.to_string_lossy(),
                &dir.to_string_lossy(),
                "true",
                &LeadLaunch {
                    kind: "gemini",
                    bin: &gemini,
                    args,
                    codex_overrides: &[],
                },
                &p,
            )
        };
        let interactive = script(&lead_args("gemini", false, &|_| None));
        assert!(interactive.contains("# Generated by agent-bus: Gemini lead\n"));
        assert!(interactive.contains("[agent-bus] Gemini lead exited (exit $status)."));
        let argv = lead_argv(&interactive, &root, "GEMINI_CLI_SYSTEM_SETTINGS_PATH");
        assert_eq!(argv[0], lead_settings_path(&p).to_string_lossy());
        assert_eq!(
            argv[1..],
            [
                BYPASS_GEMINI_LEAD_ARGS.to_owned(),
                "-i".into(),
                format!("Lead rules $(touch INJECTED)\n\n{GEMINI_READY_PROMPT}"),
            ]
        );
        fs::write(p.run.join("start-prompt.txt"), "Start the run\n").unwrap();
        let safe = script(&lead_args("gemini", true, &|_| None));
        let argv = lead_argv(&safe, &root, "AGENT_BUS_DIR");
        assert_eq!(argv[0], dir.to_string_lossy());
        assert_eq!(
            argv[1..],
            [
                "-i".to_owned(),
                "Lead rules $(touch INJECTED)\n\nStart the run".into()
            ]
        );
        assert!(!root.join("INJECTED").exists());
    }

    #[test]
    fn detects_bypass_flags_and_example_keeps_safe_permission_defaults() {
        for args in [
            BYPASS_CODEX_ARGS,
            BYPASS_CLAUDE_ARGS,
            "--model fast --dangerously-skip-permissions",
        ] {
            assert!(bypasses_permissions(args));
        }
        for args in ["", SAFE_CODEX_ARGS, SAFE_CLAUDE_WORKER_ARGS, "--model fast"] {
            assert!(!bypasses_permissions(args));
        }
        let mut file: ProjectConfig =
            toml::from_str(include_str!("../../agent-bus.example.toml")).unwrap();
        for cli in [false, true] {
            file.session.safe = Some(!cli);
            let args = if cli { vec!["--safe".into()] } else { vec![] };
            let settings = session_settings(&args, &|_| None, Some(&file)).unwrap();
            assert!(settings.safe);
            assert_eq!(settings.codex_args, SAFE_CODEX_ARGS);
            assert_eq!(settings.claude_worker_args, SAFE_CLAUDE_WORKER_ARGS);
        }
    }

    #[test]
    fn invalid_limit_environment_names_the_variable_but_cli_errors_stay_unchanged() {
        for (flag, variable) in [
            ("--max-workers", "AGENT_BUS_MAX_WORKERS"),
            ("--max-rounds", "AGENT_BUS_MAX_ROUNDS"),
        ] {
            let error = session_settings(&[], &|key| (key == variable).then(|| "bad".into()), None)
                .unwrap_err()
                .to_string();
            assert!(error.contains(flag) && error.contains(variable), "{error}");
            let error = session_settings(&[flag.into(), "bad".into()], &|_| None, None)
                .unwrap_err()
                .to_string();
            assert_eq!(
                error,
                format!("{flag} must be a positive integer (got 'bad').")
            );
        }
    }

    #[test]
    fn gemini_settings_resolve_binary_args_roles_and_permissions() {
        let file: ProjectConfig = toml::from_str(
            "[agents.gemini]\nbin='missing-gemini'\nargs='-m test'\n[roles]\nimplementer='gemini'\nreviewer='gemini'"
        ).unwrap();
        let settings = session_settings(&[], &|_| None, Some(&file)).unwrap();
        assert_eq!(settings.gemini_bin, "missing-gemini");
        assert_eq!(settings.gemini_worker_args, "-m test");
        assert_eq!(settings.role_implementer, "gemini");
        assert_eq!(settings.role_reviewer, "gemini");
        let env = |key: &str| (key == "AGENT_BUS_GEMINI_BIN").then(|| "env-gemini".into());
        assert_eq!(
            session_settings(&[], &env, Some(&file)).unwrap().gemini_bin,
            "env-gemini"
        );
        let safe = session_settings(&["--safe".into()], &|_| None, None).unwrap();
        assert_eq!(safe.gemini_worker_args, SAFE_GEMINI_WORKER_ARGS);
        assert!(safe.meta_pairs().contains(&("gemini_bin", "gemini".into())));
        assert!(safe
            .meta_pairs()
            .contains(&("gemini_worker_args", SAFE_GEMINI_WORKER_ARGS.into())));
        for args in ["--yolo", "--approval-mode yolo", "--approval-mode=yolo"] {
            assert!(bypasses_permissions(args));
        }
    }

    #[test]
    fn session_settings_prefer_cli_then_env_then_file_then_defaults() {
        let mut expected = SessionSettings {
            lead_kind: "claude".into(),
            generic_agents: "{}".into(),
            layout: "background".into(),
            max_workers: 3,
            max_rounds: 3,
            check_cmd: "".into(),
            task_budget_min: 60,
            safe: false,
            keep_worktrees: false,
            codex_bin: "codex".into(),
            claude_bin: "claude".into(),
            gemini_bin: "gemini".into(),
            gemini_worker_args: BYPASS_GEMINI_WORKER_ARGS.into(),
            codex_args: BYPASS_CODEX_ARGS.into(),
            claude_worker_args: BYPASS_CLAUDE_ARGS.into(),
            role_implementer: "codex".into(),
            role_reviewer: "".into(),
            role_planner: "".into(),
            role_tester: "".into(),
        };
        assert_eq!(session_settings(&[], &|_| None, None).unwrap(), expected);
        let file: ProjectConfig = toml::from_str(
            r#"
[session]
max_workers = 5
max_rounds = 6
check = " \uFEFF file-check \n"
task_budget_min = 7
layout = "split"
safe = true
lead = "gemini"
[agents.codex]
bin = "file-codex"
args = "--file-codex"
[agents.claude]
bin = "file-claude"
args = "--file-claude"
[roles]
implementer = "claude"
reviewer = "codex"
"#,
        )
        .unwrap();
        expected.lead_kind = "gemini".into();
        expected.layout = "split".into();
        expected.max_workers = 5;
        expected.max_rounds = 6;
        expected.check_cmd = "file-check".into();
        expected.task_budget_min = 7;
        expected.safe = true;
        expected.gemini_worker_args = SAFE_GEMINI_WORKER_ARGS.into();
        expected.codex_bin = "file-codex".into();
        expected.claude_bin = "file-claude".into();
        expected.codex_args = "--file-codex".into();
        expected.claude_worker_args = "--file-claude".into();
        expected.role_implementer = "claude".into();
        expected.role_reviewer = "codex".into();
        assert_eq!(
            session_settings(&[], &|_| None, Some(&file)).unwrap(),
            expected
        );
        let env = |key: &str| {
            [
                ("AGENT_BUS_LAYOUT", "background"),
                ("AGENT_BUS_MAX_WORKERS", "8"),
                ("AGENT_BUS_MAX_ROUNDS", "9"),
                ("AGENT_BUS_CHECK_CMD", " env-check \n"),
                ("AGENT_BUS_TASK_BUDGET_MIN", "10"),
                ("AGENT_BUS_SAFE_MODE", "0"),
                ("AGENT_BUS_CODEX_BIN", "env-codex"),
                ("AGENT_BUS_CLAUDE_BIN", "env-claude"),
                ("AGENT_BUS_CODEX_ARGS", ""),
                ("AGENT_BUS_CLAUDE_ARGS", "--lead-only"),
                ("AGENT_BUS_LEAD", "codex"),
            ]
            .into_iter()
            .find(|(name, _)| *name == key)
            .map(|(_, value)| value.into())
        };
        expected.lead_kind = "codex".into();
        expected.layout = "background".into();
        expected.max_workers = 8;
        expected.max_rounds = 9;
        expected.check_cmd = "env-check".into();
        expected.task_budget_min = 10;
        expected.safe = false;
        expected.gemini_worker_args = BYPASS_GEMINI_WORKER_ARGS.into();
        expected.codex_bin = "env-codex".into();
        expected.claude_bin = "env-claude".into();
        expected.codex_args = "".into();
        assert_eq!(session_settings(&[], &env, Some(&file)).unwrap(), expected);
        let args = [
            "--layout",
            "split",
            "--max-workers",
            "2",
            "--max-rounds",
            "4",
            "--check",
            " cli-check ",
            "--task-budget-min",
            "0",
            "--safe",
            "--lead",
            "claude",
        ]
        .map(String::from);
        expected.lead_kind = "claude".into();
        expected.layout = "split".into();
        expected.max_workers = 2;
        expected.max_rounds = 4;
        expected.check_cmd = "cli-check".into();
        expected.task_budget_min = 0;
        expected.safe = true;
        expected.gemini_worker_args = SAFE_GEMINI_WORKER_ARGS.into();
        assert_eq!(
            session_settings(&args, &env, Some(&file)).unwrap(),
            expected
        );
    }

    #[test]
    fn keep_worktrees_defaults_and_env_overrides_file() {
        for (file_value, env_value, expected) in [
            (None, None, false),
            (Some(true), None, true),
            (Some(false), Some("1"), true),
            (Some(true), Some("0"), false),
            (Some(true), Some(""), false),
        ] {
            let mut file = ProjectConfig::default();
            file.session.keep_worktrees = file_value;
            let settings = session_settings(
                &[],
                &|key| {
                    (key == "AGENT_BUS_KEEP_WORKTREES")
                        .then_some(env_value)
                        .flatten()
                        .map(str::to_owned)
                },
                Some(&file),
            )
            .unwrap();
            assert_eq!(settings.keep_worktrees, expected);
            assert!(settings
                .meta_pairs()
                .contains(&("keep_worktrees", expected.to_string())));
        }
    }

    #[test]
    fn safe_modes_respect_explicit_false_and_choose_default_worker_args() {
        let mut file = ProjectConfig::default();
        for (file_safe, env_safe, cli_safe, expected) in [
            (None, None, false, false),
            (Some(true), None, false, true),
            (Some(true), Some("0"), false, false),
            (Some(true), Some(""), false, false),
            (Some(false), Some("1"), false, true),
            (Some(false), Some("0"), true, true),
        ] {
            file.session.safe = file_safe;
            let args = if cli_safe {
                vec!["--safe".into()]
            } else {
                vec![]
            };
            let settings = session_settings(
                &args,
                &|key| {
                    (key == "AGENT_BUS_SAFE_MODE")
                        .then_some(env_safe)
                        .flatten()
                        .map(String::from)
                },
                Some(&file),
            )
            .unwrap();
            assert_eq!(settings.safe, expected);
            assert_eq!(
                settings.codex_args,
                if expected {
                    SAFE_CODEX_ARGS
                } else {
                    BYPASS_CODEX_ARGS
                }
            );
            assert_eq!(
                settings.claude_worker_args,
                if expected {
                    SAFE_CLAUDE_WORKER_ARGS
                } else {
                    BYPASS_CLAUDE_ARGS
                }
            );
        }
    }

    #[test]
    fn removed_file_keys_overwrite_old_session_metadata() {
        let dir = tempfile::tempdir().unwrap();
        let db = open_db(dir.path()).unwrap();
        let file: ProjectConfig = toml::from_str(
            "[session]\nkeep_worktrees=true\n[roles]\nimplementer='claude'\nreviewer='codex'\nplanner='gemini'\ntester='claude'\n[agents.claude]\nargs=''\n[agents.gemini]\nbin='custom-gemini'\nargs=''\n[agents.opencode]\nadapter='generic'\ncommand=['fake','{prompt}']\n",
        )
        .unwrap();
        for (key, value) in session_settings(&[], &|_| None, Some(&file))
            .unwrap()
            .meta_pairs()
        {
            set_meta(&db, key, &value).unwrap();
        }
        assert_eq!(
            get_meta(&db, "claude_worker_args").unwrap().as_deref(),
            Some("")
        );
        assert_eq!(
            get_meta(&db, "role_planner").unwrap().as_deref(),
            Some("gemini")
        );
        assert_eq!(
            get_meta(&db, "role_tester").unwrap().as_deref(),
            Some("claude")
        );
        assert!(get_meta(&db, "generic_agents")
            .unwrap()
            .unwrap()
            .contains("opencode"));
        for (key, value) in session_settings(&[], &|_| None, None).unwrap().meta_pairs() {
            set_meta(&db, key, &value).unwrap();
        }
        for (key, value) in [
            ("generic_agents", "{}"),
            ("keep_worktrees", "false"),
            ("role_implementer", "codex"),
            ("role_reviewer", ""),
            ("role_planner", ""),
            ("role_tester", ""),
            ("claude_worker_args", BYPASS_CLAUDE_ARGS),
            ("gemini_worker_args", BYPASS_GEMINI_WORKER_ARGS),
            ("gemini_bin", "gemini"),
        ] {
            assert_eq!(get_meta(&db, key).unwrap().as_deref(), Some(value));
        }
    }

    #[test]
    fn project_file_resolution_smoke_from_a_nested_git_directory_without_tmux() {
        let dir = tempfile::tempdir().unwrap();
        let init = run(
            "git",
            &["init", "-q"],
            &RunOptions {
                cwd: Some(dir.path()),
                ..Default::default()
            },
        );
        assert!(init.ok, "{}", init.stderr);
        let nested = dir.path().join("nested");
        fs::create_dir(&nested).unwrap();
        let source = "[session]\nmax_workers=2\nmax_rounds=4\nsafe=true\ntask_budget_min=0\n[roles]\nreviewer='claude'\n[agents.claude]\nbin='project-claude'\n";
        let path = dir.path().join("agent-bus.toml");
        fs::write(&path, source).unwrap();
        let root = git_root(&nested).unwrap();
        let file = config::load(Path::new(&root)).unwrap().unwrap();
        let settings = session_settings(&[], &|_| None, Some(&file)).unwrap();
        assert_eq!(settings.max_workers, 2);
        assert_eq!(settings.max_rounds, 4);
        assert!(settings.safe);
        assert_eq!(settings.task_budget_min, 0);
        assert_eq!(settings.claude_bin, "project-claude");
        assert_eq!(settings.role_reviewer, "claude");
        assert!(!dir.path().join(BUS_DIR_NAME).exists());
        assert_eq!(fs::read_to_string(&path).unwrap(), source);
        for (source, key) in [
            ("[session]\nmax_workers=0", "session.max_workers"),
            ("[session]\nmax_rounds=0", "session.max_rounds"),
            (
                "[session]\ntask_budget_min=9223372036854775808",
                "session.task_budget_min",
            ),
        ] {
            fs::write(&path, source).unwrap();
            let error = config::load(Path::new(&root)).unwrap_err().to_string();
            assert!(
                error.contains("agent-bus.toml") && error.contains(key),
                "{error}"
            );
            assert!(!dir.path().join(BUS_DIR_NAME).exists());
        }
    }

    #[test]
    fn layouts_validate_cli_env_and_default() {
        assert_eq!(layout(&[], None).unwrap(), "background");
        assert_eq!(layout(&[], Some("split")).unwrap(), "split");
        assert_eq!(
            layout(&["--layout".into(), "background".into()], Some("split")).unwrap(),
            "background"
        );
        for raw in ["", "other", "Background", " split "] {
            assert!(layout(&[], Some(raw)).is_err());
            assert_eq!(
                layout(&["--layout".into(), raw.into()], None)
                    .unwrap_err()
                    .to_string(),
                format!("--layout / AGENT_BUS_LAYOUT must be background or split (got '{raw}').")
            );
        }
        assert!(layout(&["--layout".into()], None).is_err());
    }

    #[test]
    fn worker_silent_timeouts_allow_zero_and_reject_other_values() {
        assert_eq!(worker_silent_timeout(None).unwrap(), 600);
        assert_eq!(worker_silent_timeout(Some("0")).unwrap(), 0);
        assert_eq!(worker_silent_timeout(Some(" 90 ")).unwrap(), 90);
        for raw in ["", " ", "-1", "1.5", "NaN", "2x"] {
            assert_eq!(
                worker_silent_timeout(Some(raw)).unwrap_err().to_string(),
                "AGENT_BUS_WORKER_SILENT_SEC must be a non-negative integer (seconds)."
            );
        }
    }

    #[test]
    fn startup_stall_timeouts_allow_zero_and_match_number_rules() {
        assert_eq!(startup_stall_timeout(None).unwrap(), 90);
        for raw in ["0", "0.0", "0e0", " 0 ", "0x0", "0b0", "0o0"] {
            assert_eq!(startup_stall_timeout(Some(raw)).unwrap(), 0);
        }
        for raw in ["2", "2.0", "2e0", " 2 ", "0x2", "0b10", "0o2", "+2"] {
            assert_eq!(startup_stall_timeout(Some(raw)).unwrap(), 2);
        }
        for raw in ["", " ", "-1", "1.5", "NaN", "Infinity", "2x"] {
            assert_eq!(
                startup_stall_timeout(Some(raw)).unwrap_err().to_string(),
                "AGENT_BUS_STARTUP_STALL_SEC must be a non-negative integer (seconds)."
            );
        }
    }

    #[test]
    fn task_budgets_validate_cli_env_and_default() {
        assert_eq!(task_budget(&[], None).unwrap(), 60);
        for raw in ["0", "0.0", "0e0", " 0 ", "0x0", "0b0", "0o0"] {
            assert_eq!(task_budget(&[], Some(raw)).unwrap(), 0);
        }
        for raw in ["2", "2.0", "2e0", " 2 ", "0x2", "0b10", "0o2", "+2"] {
            assert_eq!(task_budget(&[], Some(raw)).unwrap(), 2);
            assert_eq!(
                task_budget(&["--task-budget-min".into(), raw.into()], Some("invalid")).unwrap(),
                2
            );
        }
        for raw in ["", " ", "-1", "1.5", "NaN", "Infinity", "2x"] {
            for result in [
                task_budget(&[], Some(raw)),
                task_budget(&["--task-budget-min".into(), raw.into()], None),
            ] {
                assert_eq!(result.unwrap_err().to_string(), "--task-budget-min / AGENT_BUS_TASK_BUDGET_MIN must be a non-negative integer (minutes).");
            }
        }
        assert!(task_budget(&["--task-budget-min".into()], Some("60")).is_err());
    }

    #[test]
    fn check_timeouts_match_cli_number_rules() {
        assert_eq!(check_timeout(None).unwrap(), 600);
        for raw in ["2", "2.0", "2e0", "0x2", "0o2", "0b10", " +2 "] {
            assert_eq!(check_timeout(Some(raw)).unwrap(), 2);
        }
        for raw in ["", " ", "0", "-1", "1.2", "NaN", "Infinity", "2x"] {
            assert_eq!(
                check_timeout(Some(raw)).unwrap_err().to_string(),
                "AGENT_BUS_CHECK_TIMEOUT_SEC must be a positive integer (seconds)."
            );
        }
    }

    #[test]
    fn generated_configs_and_script_quote_paths_and_use_binary_directly() {
        let cli = "/bin/it's agent-bus";
        let dir = "/repo/it's $(literal)/.agent-bus";
        let mcp_text = mcp_config(cli, dir).unwrap();
        let mcp: serde_json::Value = serde_json::from_str(&mcp_text).unwrap();
        assert_eq!(mcp["mcpServers"]["agent-bus"]["command"], cli);
        assert_eq!(
            mcp["mcpServers"]["agent-bus"]["args"],
            serde_json::json!(["mcp"])
        );
        assert_eq!(mcp["mcpServers"]["agent-bus"]["env"]["AGENT_BUS_DIR"], dir);
        assert!(!mcp_text.ends_with('\n'));
        let settings_text = claude_settings(cli, dir).unwrap();
        let settings: serde_json::Value = serde_json::from_str(&settings_text).unwrap();
        assert_eq!(
            settings["hooks"]["Stop"][0]["hooks"][0]["command"],
            format!("AGENT_BUS_DIR={} {} hook claude-stop", shq(dir), shq(cli))
        );
        assert_eq!(
            settings["permissions"]["allow"],
            serde_json::json!(["mcp__agent-bus"])
        );
        assert!(!settings_text.ends_with('\n'));
        let p = paths(Path::new(dir));
        let script = lead_script(
            "/repo/it's $(literal)",
            dir,
            cli,
            &claude_lead("claude", "--model opus"),
            &p,
        );
        assert!(script.contains(&format!("{} register-lead --pane \"$TMUX_PANE\"", shq(cli))));
        assert!(script.contains("${MCP_TOOL_TIMEOUT:-1800000}"));
        assert!(script.contains("${SHELL:-bash}"));
        assert!(script.ends_with('\n'));
        let parsed = run(
            "bash",
            &["-n"],
            &RunOptions {
                input: Some(&script),
                ..Default::default()
            },
        );
        assert!(parsed.ok, "{}", parsed.stderr);
        assert!(
            session_settings(&["--safe".into()], &|_| None, None)
                .unwrap()
                .safe
        );
    }

    #[test]
    fn lead_script_passes_goal_as_one_literal_positional_argument() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("it's $(literal)");
        let p = paths(&root.join(BUS_DIR_NAME));
        fs::create_dir_all(&p.run).unwrap();
        fs::write(&p.lead_prompt, "system prompt").unwrap();
        let initial = "Resume\na goal with 'quotes', $HOME and $(touch INJECTED)\n";
        let claude = root.join("fake claude");
        fs::write(
            &claude,
            "#!/usr/bin/env bash\nprintf '%s\\0' \"$@\" > \"$CAPTURE\"\n",
        )
        .unwrap();
        fs::set_permissions(&claude, fs::Permissions::from_mode(0o755)).unwrap();
        let plain = lead_script(
            &root.to_string_lossy(),
            &root.to_string_lossy(),
            "true",
            &claude_lead(&claude.to_string_lossy(), "--model opus"),
            &p,
        );
        assert!(!plain.contains("start-prompt.txt"));
        fs::write(p.run.join("start-prompt.txt"), initial).unwrap();
        let script = lead_script(
            &root.to_string_lossy(),
            &root.to_string_lossy(),
            "true",
            &claude_lead(&claude.to_string_lossy(), "--model opus"),
            &p,
        );
        let capture = root.join("args");
        let r = run(
            "bash",
            &[],
            &RunOptions {
                input: script.split_once("status=$?").map(|(before, _)| before),
                env: vec![("CAPTURE".into(), capture.to_string_lossy().into_owned())],
                ..Default::default()
            },
        );
        assert!(r.ok, "{}", r.stderr);
        let args = fs::read_to_string(capture).unwrap();
        let args = args.split_terminator('\0').collect::<Vec<_>>();
        assert_eq!(args.last(), Some(&initial.trim_end_matches('\n')));
        assert_eq!(args[args.len() - 2], "system prompt");
        assert!(!root.join("INJECTED").exists());
    }
}
