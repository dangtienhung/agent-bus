use super::{
    config::{substitute, GenericAgent},
    context::paths,
    db::{self, Agent, Db},
};
use crate::{
    infra::shell::{shq, toml_str},
    prompts::worker::{worker_start_prompt, WORKER_RULES},
};
use std::{collections::BTreeMap, fs, path::Path};

pub const SAFE_CLAUDE_WORKER_ARGS: &str = "--permission-mode acceptEdits";
pub const BYPASS_CLAUDE_WORKER_ARGS: &str = "--dangerously-skip-permissions";
pub const SAFE_GEMINI_WORKER_ARGS: &str = "--approval-mode auto_edit";
pub const BYPASS_GEMINI_WORKER_ARGS: &str = "--yolo";

pub const LEAD_TOOL_TIMEOUT_SEC: u64 = 1800;
// Lead launch wiring consumes these in the next implementation task.
#[allow(dead_code)]
pub const SAFE_CODEX_LEAD_ARGS: &str = "-s workspace-write -a on-request";
#[allow(dead_code)]
pub const BYPASS_GEMINI_LEAD_ARGS: &str = "--yolo";
#[allow(dead_code)]
pub const SAFE_GEMINI_LEAD_ARGS: &str = "";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AgentKind {
    Codex,
    Claude,
    Gemini,
    Generic(String),
}

impl AgentKind {
    pub fn parse(value: &str) -> anyhow::Result<Self> {
        match value {
            "codex" => Ok(Self::Codex),
            "claude" => Ok(Self::Claude),
            "gemini" => Ok(Self::Gemini),
            _ => anyhow::bail!("Unknown worker agent '{value}': expected codex, claude or gemini."),
        }
    }

    pub fn resolve(db: &Db, value: &str) -> anyhow::Result<Self> {
        if let Ok(kind) = Self::parse(value) {
            return Ok(kind);
        }
        let definitions = generic_agents(db)?;
        if definitions.contains_key(value) {
            return Ok(Self::Generic(value.into()));
        }
        let defined = if definitions.is_empty() {
            "none defined".into()
        } else {
            definitions.keys().cloned().collect::<Vec<_>>().join(", ")
        };
        anyhow::bail!("Unknown worker agent '{value}': expected codex, claude, gemini or a generic agent from agent-bus.toml (defined: {defined}).")
    }

    pub fn as_str(&self) -> &str {
        match self {
            Self::Codex => "codex",
            Self::Claude => "claude",
            Self::Gemini => "gemini",
            Self::Generic(name) => name,
        }
    }

    pub fn matches(&self, agent: &Agent) -> bool {
        agent.kind.as_deref().unwrap_or("codex") == self.as_str()
    }
}

pub(super) fn generic_agents(db: &Db) -> anyhow::Result<BTreeMap<String, GenericAgent>> {
    Ok(serde_json::from_str(
        &db::get_meta(db, "generic_agents")?.unwrap_or_else(|| "{}".into()),
    )?)
}

fn substitute_json(
    value: &serde_json::Value,
    replace: &impl Fn(&str) -> String,
) -> serde_json::Value {
    use serde_json::Value;
    match value {
        Value::String(text) => Value::String(substitute(text, replace)),
        Value::Array(items) => {
            Value::Array(items.iter().map(|v| substitute_json(v, replace)).collect())
        }
        Value::Object(items) => Value::Object(
            items
                .iter()
                .map(|(key, value)| (substitute(key, replace), substitute_json(value, replace)))
                .collect(),
        ),
        _ => value.clone(),
    }
}

pub(super) fn generic_agent(db: &Db, agent: &Agent) -> anyhow::Result<GenericAgent> {
    let kind = agent.kind.as_deref().unwrap_or("codex");
    generic_agents(db)?.remove(kind).ok_or_else(|| anyhow::anyhow!(
        "Worker {} uses agent kind '{kind}', which agent-bus.toml no longer defines. Restore [agents.{kind}] and restart the session, or stop_worker it.", agent.name
    ))
}

fn generic_script(db: &Db, agent: &Agent, dir: &Path, cli: &str) -> anyhow::Result<String> {
    let definition = generic_agent(db, agent)?;
    let wt = worktree(agent)?.to_string_lossy();
    let bus = dir.to_string_lossy();
    for path in [bus.as_ref(), cli, wt.as_ref()] {
        anyhow::ensure!(
            !path.contains('$'),
            "Generic workers cannot run from a path containing '$': {path}"
        );
    }
    let run = paths(dir).run;
    fs::create_dir_all(&run)?;
    let mcp = run.join(format!("{}-mcp.json", agent.name));
    let start = worker_start_prompt(&agent.name);
    let prompt = if definition.command.iter().any(|arg| arg.contains("{rules}")) {
        start
    } else {
        format!("{WORKER_RULES}\n\n{start}")
    };
    let hook = |event| {
        format!(
            "AGENT_BUS_DIR={} {} hook {event} --agent {}",
            shq(&bus),
            shq(cli),
            shq(&agent.name)
        )
    };
    let stop = hook("worker-stop");
    let busy = hook("worker-busy");
    let mcp_path = mcp.to_string_lossy();
    let replace = |token: &str| {
        match token {
            "{cli}" => cli,
            "{agent}" => &agent.name,
            "{bus_dir}" => &bus,
            "{worktree}" => &wt,
            "{mcp_config}" => &mcp_path,
            "{prompt}" => &prompt,
            "{rules}" => WORKER_RULES,
            "{hook_stop}" => &stop,
            "{hook_busy}" => &busy,
            _ => token,
        }
        .to_owned()
    };
    if let Some(config) = &definition.mcp_config {
        fs::write(
            &mcp,
            serde_json::to_vec_pretty(&substitute_json(config, &replace))?,
        )?;
    }
    let mut command = format!("export AGENT_NAME={}\n", shq(&agent.name));
    for (key, value) in &definition.env {
        command.push_str(&format!(
            "export {key}={}\n",
            shq(&substitute(value, replace))
        ));
    }
    command.push_str(
        &definition
            .command
            .iter()
            .map(|arg| shq(&substitute(arg, replace)))
            .collect::<Vec<_>>()
            .join(" "),
    );
    worker_shell(agent, dir, cli, &command)
}

/// Process-local Codex overrides; all session values are supplied by the caller.
pub fn codex_overrides(
    agent: &Agent,
    bus_dir: &Path,
    cli: &str,
    path_env: &str,
    trust: bool,
) -> Vec<String> {
    codex_agent_overrides(
        &agent.name,
        agent.worktree.as_deref().unwrap_or_default(),
        bus_dir,
        cli,
        path_env,
        trust,
        300,
    )
}

fn codex_agent_overrides(
    name: &str,
    cwd: &str,
    bus_dir: &Path,
    cli: &str,
    path_env: &str,
    trust: bool,
    tool_timeout_sec: u64,
) -> Vec<String> {
    let env = format!(
        "{{AGENT_NAME={},AGENT_BUS_DIR={},PATH={}}}",
        toml_str(name),
        toml_str(&bus_dir.to_string_lossy()),
        toml_str(path_env)
    );
    let mut overrides = vec![
        format!("mcp_servers.agent_bus.command={}", toml_str(cli)),
        "mcp_servers.agent_bus.args=[\"mcp\"]".into(),
        format!("mcp_servers.agent_bus.env={env}"),
        "mcp_servers.agent_bus.startup_timeout_sec=30".into(),
        format!("mcp_servers.agent_bus.tool_timeout_sec={tool_timeout_sec}"),
        "mcp_servers.agent_bus.default_tools_approval_mode=\"approve\"".into(),
        format!(
            "notify=[{}]",
            [cli, "hook", "codex-notify", "--agent", name]
                .into_iter()
                .map(toml_str)
                .collect::<Vec<_>>()
                .join(",")
        ),
    ];
    if trust {
        overrides.push(format!(
            "projects={{{}={{trust_level=\"trusted\"}}}}",
            toml_str(cwd)
        ));
    }
    overrides
}

/// Runtime adapter for the lead selection/launch wiring in the next task.
#[allow(dead_code)]
pub fn codex_lead_overrides(
    bus_dir: &Path,
    cli: &str,
    path_env: &str,
    root: &Path,
    trust: bool,
    prompt: &str,
) -> Vec<String> {
    let mut overrides = codex_agent_overrides(
        "lead",
        &root.to_string_lossy(),
        bus_dir,
        cli,
        path_env,
        trust,
        LEAD_TOOL_TIMEOUT_SEC,
    );
    overrides.push(format!("developer_instructions={}", toml_str(prompt)));
    overrides
}

/// Runtime adapter for the lead selection/launch wiring in the next task.
#[allow(dead_code)]
pub fn gemini_lead_settings(bus_dir: &Path, cli: &str) -> anyhow::Result<serde_json::Value> {
    for path in [bus_dir.to_string_lossy(), cli.into()] {
        anyhow::ensure!(
            !path.contains('$'),
            "Gemini leads cannot run from a path containing '$': {path}"
        );
    }
    let hook = |kind| {
        serde_json::json!([{"hooks": [{"type": "command", "command": format!(
            "AGENT_BUS_DIR={} {} hook {kind}", shq(&bus_dir.to_string_lossy()), shq(cli)
        )}]}])
    };
    Ok(serde_json::json!({
        "mcpServers": {"agent-bus": {
            "command": cli, "args": ["mcp"], "trust": true,
            "timeout": LEAD_TOOL_TIMEOUT_SEC * 1000,
            "env": {"AGENT_NAME": "lead", "AGENT_BUS_DIR": bus_dir}
        }},
        "hooksConfig": {"enabled": true},
        "hooks": {
            "BeforeAgent": hook("gemini-lead-busy"),
            "AfterAgent": hook("gemini-lead-stop")
        },
        "security": {"folderTrust": {"enabled": false}}
    }))
}

pub(crate) fn worktree(agent: &Agent) -> anyhow::Result<&Path> {
    agent
        .worktree
        .as_deref()
        .map(Path::new)
        .ok_or_else(|| anyhow::anyhow!("Worker '{}' has no worktree.", agent.name))
}

pub(crate) fn worker_script(
    agent: &Agent,
    bus_dir: &Path,
    cli: &str,
    codex_bin: &str,
    codex_args: &str,
    path_env: &str,
    trust: bool,
) -> anyhow::Result<String> {
    let wt = worktree(agent)?.to_string_lossy();
    let mut command = vec![shq(codex_bin), codex_args.into(), "-C".into(), shq(&wt)];
    for value in codex_overrides(agent, bus_dir, cli, path_env, trust) {
        command.extend(["-c".into(), shq(&value)]);
    }
    command.push(shq(&worker_start_prompt(&agent.name)));
    let command = command
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" \\\n  ");
    worker_shell(agent, bus_dir, cli, &command)
}

fn worker_shell(agent: &Agent, bus_dir: &Path, cli: &str, command: &str) -> anyhow::Result<String> {
    let wt = worktree(agent)?.to_string_lossy();
    let name = &agent.name;
    let dir = shq(&bus_dir.to_string_lossy());
    let wt = shq(&wt);
    let stopped = format!("{} mark-stopped {}", shq(cli), shq(name));
    Ok(format!(
        r#"#!/usr/bin/env bash
# Generated by agent-bus: worker {name}
cd {wt}
export AGENT_BUS_DIR={dir}
{command}
status=$?
{stopped} >/dev/null 2>&1
echo
echo "[agent-bus] {name} exited (exit $status). The pane is kept so you can read its log."
exec "${{SHELL:-bash}}"
"#
    ))
}

pub fn launch_files(
    db: &Db,
    agent: &Agent,
    dir: &Path,
    cli: &str,
    path_env: &str,
) -> anyhow::Result<String> {
    match AgentKind::parse(agent.kind.as_deref().unwrap_or("codex"))
        .unwrap_or_else(|_| AgentKind::Generic(agent.kind.clone().unwrap_or_default()))
    {
        AgentKind::Generic(_) => generic_script(db, agent, dir, cli),
        AgentKind::Codex => worker_script(
            agent,
            dir,
            cli,
            &db::get_meta(db, "codex_bin")?.unwrap_or_else(|| "codex".into()),
            &db::get_meta(db, "codex_args")?.unwrap_or_default(),
            path_env,
            db::get_meta(db, "codex_trust")?.as_deref().unwrap_or("1") == "1",
        ),
        AgentKind::Gemini => {
            for path in [
                dir.to_string_lossy(),
                cli.into(),
                worktree(agent)?.to_string_lossy(),
            ] {
                anyhow::ensure!(
                    !path.contains('$'),
                    "Gemini workers cannot run from a path containing '$': {path}"
                );
            }

            let run = paths(dir).run;
            fs::create_dir_all(&run)?;
            let settings = run.join(format!("{}-settings.json", agent.name));
            let hook = |kind| {
                serde_json::json!([{"hooks": [{"type": "command", "command": format!(
                    "AGENT_BUS_DIR={} {} hook {kind} --agent {}",
                    shq(&dir.to_string_lossy()), shq(cli), shq(&agent.name))}]}])
            };
            let config = serde_json::json!({
                "mcpServers": {"agent-bus": {
                    "command": cli, "args": ["mcp"], "trust": true,
                    "env": {"AGENT_NAME": agent.name, "AGENT_BUS_DIR": dir}
                }},
                "hooksConfig": {"enabled": true},
                "hooks": {
                    "BeforeAgent": hook("gemini-worker-busy"),
                    "AfterAgent": hook("gemini-worker-stop")
                },
                "security": {"folderTrust": {"enabled": false}}
            });
            fs::write(&settings, serde_json::to_vec_pretty(&config)?)?;
            let bin = db::get_meta(db, "gemini_bin")?.unwrap_or_else(|| "gemini".into());
            let safe = db::get_meta(db, "permission_mode")?.as_deref() == Some("safe");
            let args = db::get_meta(db, "gemini_worker_args")?.unwrap_or_else(|| {
                if safe {
                    SAFE_GEMINI_WORKER_ARGS
                } else {
                    BYPASS_GEMINI_WORKER_ARGS
                }
                .into()
            });
            // Gemini has no append-system-prompt flag; keep rules in the initial prompt.
            let prompt = format!("{WORKER_RULES}\n\n{}", worker_start_prompt(&agent.name));
            let command = format!(
                "export GEMINI_CLI_SYSTEM_SETTINGS_PATH={}\n{} {} -i {}",
                shq(&settings.to_string_lossy()),
                shq(&bin),
                args,
                shq(&prompt)
            );
            worker_shell(agent, dir, cli, &command)
        }
        AgentKind::Claude => {
            let run = paths(dir).run;
            fs::create_dir_all(&run)?;
            let mcp = run.join(format!("{}-mcp.json", agent.name));
            let settings = run.join(format!("{}-settings.json", agent.name));
            let config = serde_json::json!({"mcpServers": {"agent-bus": {
                "type": "stdio", "command": cli, "args": ["mcp"],
                "env": {"AGENT_NAME": agent.name, "AGENT_BUS_DIR": dir}
            }}});
            let hook = |kind| {
                serde_json::json!([{"hooks": [{"type": "command", "command": format!(
                "AGENT_BUS_DIR={} {} hook {kind} --agent {}", shq(&dir.to_string_lossy()), shq(cli), shq(&agent.name))}]}])
            };
            let hooks = serde_json::json!({"hooks": {
                "Stop": hook("claude-worker-stop"), "UserPromptSubmit": hook("claude-worker-busy")
            }, "permissions": {"allow": ["mcp__agent-bus"]}});
            fs::write(&mcp, serde_json::to_vec_pretty(&config)?)?;
            fs::write(&settings, serde_json::to_vec_pretty(&hooks)?)?;
            let bin = db::get_meta(db, "claude_bin")?.unwrap_or_else(|| "claude".into());
            let safe = db::get_meta(db, "permission_mode")?.as_deref() == Some("safe");
            let args = db::get_meta(db, "claude_worker_args")?.unwrap_or_else(|| {
                if safe {
                    SAFE_CLAUDE_WORKER_ARGS.into()
                } else {
                    BYPASS_CLAUDE_WORKER_ARGS.into()
                }
            });
            let command = format!(
                "{} {} --mcp-config {} --settings {} --append-system-prompt {} {}",
                shq(&bin),
                args,
                shq(&mcp.to_string_lossy()),
                shq(&settings.to_string_lossy()),
                shq(WORKER_RULES),
                shq(&worker_start_prompt(&agent.name))
            );
            worker_shell(agent, dir, cli, &command)
        }
    }
}

pub fn remove_launch_files(dir: &Path, name: &str) -> anyhow::Result<()> {
    for suffix in [".sh", "-mcp.json", "-settings.json"] {
        match fs::remove_file(paths(dir).run.join(format!("{name}{suffix}"))) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infra::shell::{run, RunOptions};
    use serde_json::{json, Value};
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn codex_lead_has_long_tool_timeout_notify_rules_and_root_trust() {
        let root = Path::new("/it's a root");
        let bus = root.join(".agent-bus");
        let cli = "/it's an agent-bus";
        let prompt = "Lead rules\nwith \"quotes\" and a slash: \\";
        let overrides = codex_lead_overrides(&bus, cli, "/bin:it's path", root, true, prompt);
        assert_eq!(
            overrides,
            [
                format!("mcp_servers.agent_bus.command={}", toml_str(cli)),
                "mcp_servers.agent_bus.args=[\"mcp\"]".into(),
                format!(
                    "mcp_servers.agent_bus.env={{AGENT_NAME=\"lead\",AGENT_BUS_DIR={},PATH={}}}",
                    toml_str(bus.to_str().unwrap()),
                    toml_str("/bin:it's path")
                ),
                "mcp_servers.agent_bus.startup_timeout_sec=30".into(),
                "mcp_servers.agent_bus.tool_timeout_sec=1800".into(),
                "mcp_servers.agent_bus.default_tools_approval_mode=\"approve\"".into(),
                format!(
                    "notify=[{},\"hook\",\"codex-notify\",\"--agent\",\"lead\"]",
                    toml_str(cli)
                ),
                format!(
                    "projects={{{}={{trust_level=\"trusted\"}}}}",
                    toml_str(root.to_str().unwrap())
                ),
                format!("developer_instructions={}", toml_str(prompt)),
            ]
        );
        assert!(
            !codex_lead_overrides(&bus, cli, "/bin", root, false, prompt)
                .iter()
                .any(|arg| arg.starts_with("projects="))
        );
        assert_eq!(SAFE_CODEX_LEAD_ARGS, "-s workspace-write -a on-request");
        assert_eq!(SAFE_GEMINI_LEAD_ARGS, "");
        assert_eq!(BYPASS_GEMINI_LEAD_ARGS, "--yolo");
    }

    #[test]
    fn gemini_lead_settings_use_silent_lead_hooks_long_timeout_and_literal_paths() {
        let bus = Path::new("/it's a bus");
        let cli = "/it's agent-bus";
        let hook = |event| {
            json!([{"hooks": [{"type": "command", "command": format!(
                "AGENT_BUS_DIR={} {} hook {event}", shq(bus.to_str().unwrap()), shq(cli)
            )}]}])
        };
        assert_eq!(
            gemini_lead_settings(bus, cli).unwrap(),
            json!({
                "mcpServers": {"agent-bus": {"command": cli, "args": ["mcp"], "trust": true,
                    "timeout": 1800000, "env": {"AGENT_NAME": "lead", "AGENT_BUS_DIR": bus}}},
                "hooksConfig": {"enabled": true},
                "hooks": {"BeforeAgent": hook("gemini-lead-busy"), "AfterAgent": hook("gemini-lead-stop")},
                "security": {"folderTrust": {"enabled": false}}
            })
        );
        for (bus, cli) in [(Path::new("/$bus"), "/cli"), (bus, "/$cli")] {
            assert!(gemini_lead_settings(bus, cli)
                .unwrap_err()
                .to_string()
                .contains("path containing '$'"));
        }
    }

    #[test]
    fn generic_script_executes_literal_argv_env_and_substituted_mcp_in_its_worktree() {
        for separate_rules in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let bus = dir.path().join("it's a bus");
            let db = db::open_db(&bus).unwrap();
            let wt = dir.path().join("it's a worktree");
            fs::create_dir(&wt).unwrap();
            let binary = dir.path().join("it's a fake");
            let cli = dir.path().join("it's agent-bus");
            let shell = dir.path().join("fake shell");
            fs::write(&binary, "#!/bin/bash\nprintf '%s\\0' \"$PWD\" \"$AGENT_NAME\" \"$AGENT_BUS_DIR\" \"$CONFIG\" \"$EXTRA\" \"$STOP\" \"$BUSY\" \"$@\" > \"$CAPTURE\"\nexit 7\n").unwrap();
            fs::write(&cli, "#!/bin/bash\nexit 0\n").unwrap();
            fs::write(&shell, "#!/bin/bash\nexit 0\n").unwrap();
            for file in [&binary, &cli, &shell] {
                fs::set_permissions(file, fs::Permissions::from_mode(0o755)).unwrap();
            }
            db.execute("INSERT INTO agents(name,role,kind,worktree) VALUES('opencode-1','worker','opencode',?)", [wt.to_str().unwrap()]).unwrap();
            let agent = db::get_agent(&db, "opencode-1").unwrap().unwrap();
            let mut command = vec![
                binary.to_string_lossy().into_owned(),
                "--p".into(),
                "{prompt}".into(),
            ];
            if separate_rules {
                command.extend(["--rules".into(), "{rules}".into()]);
            }
            let extra = "it's literal \"quotes\" ; $(echo injected) {UPPER}";
            let config = json!({
                "opencode": {
                    "command": command,
                    "env": {"CONFIG": "{mcp_config}", "EXTRA": extra,
                        "STOP": "{hook_stop}", "BUSY": "{hook_busy}"},
                    "mcp_config": {
                        "mcp": {"{agent}": {"command": ["{cli}", "mcp"],
                            "env": {"AGENT_NAME": "{agent}", "AGENT_BUS_DIR": "{bus_dir}"},
                            "worktree": "{worktree}", "config": "{mcp_config}",
                            "hook": ["{hook_stop}", "{hook_busy}"], "other": [1, true, null]}},
                    },
                    "turn_end": "idle", "idle_after_sec": 30
                }
            });
            db::set_meta(&db, "generic_agents", &config.to_string()).unwrap();
            let script = launch_files(&db, &agent, &bus, cli.to_str().unwrap(), "/bin").unwrap();
            let capture = dir.path().join("capture");
            let result = run(
                "bash",
                &[],
                &RunOptions {
                    input: Some(&script),
                    env: vec![
                        ("CAPTURE".into(), capture.to_string_lossy().into_owned()),
                        ("SHELL".into(), shell.to_string_lossy().into_owned()),
                    ],
                    ..Default::default()
                },
            );
            assert!(result.ok, "{}", result.stderr);
            assert!(result.stdout.contains("exited (exit 7)"));
            let captured = fs::read_to_string(capture).unwrap();
            let argv = captured.split_terminator('\0').collect::<Vec<_>>();
            let mcp = paths(&bus).run.join("opencode-1-mcp.json");
            let stop = format!(
                "AGENT_BUS_DIR={} {} hook worker-stop --agent 'opencode-1'",
                shq(bus.to_str().unwrap()),
                shq(cli.to_str().unwrap())
            );
            let busy = stop.replace("worker-stop", "worker-busy");
            let prompt = if separate_rules {
                worker_start_prompt("opencode-1")
            } else {
                format!("{WORKER_RULES}\n\n{}", worker_start_prompt("opencode-1"))
            };
            let mut expected = vec![
                wt.to_str().unwrap(),
                "opencode-1",
                bus.to_str().unwrap(),
                mcp.to_str().unwrap(),
                extra,
                &stop,
                &busy,
                "--p",
                &prompt,
            ];
            if separate_rules {
                expected.extend(["--rules", WORKER_RULES]);
            }
            assert_eq!(argv, expected);
            let json: Value = serde_json::from_slice(&fs::read(&mcp).unwrap()).unwrap();
            assert_eq!(
                json,
                json!({"mcp": {"opencode-1": {
                    "command": [cli, "mcp"],
                    "env": {"AGENT_NAME": "opencode-1", "AGENT_BUS_DIR": bus},
                    "worktree": wt, "config": mcp, "hook": [stop, busy], "other": [1, true, null]
                }}})
            );
            assert_eq!(fs::read_dir(&wt).unwrap().count(), 0);
        }
    }

    #[test]
    fn generic_launch_without_mcp_and_missing_definitions_and_dollar_paths() {
        let dir = tempfile::tempdir().unwrap();
        let db = db::open_db(dir.path()).unwrap();
        db.execute("INSERT INTO agents(name,role,kind,worktree) VALUES('opencode-1','worker','opencode','/worktree')", []).unwrap();
        let mut agent = db::get_agent(&db, "opencode-1").unwrap().unwrap();
        let expected = "Worker opencode-1 uses agent kind 'opencode', which agent-bus.toml no longer defines. Restore [agents.opencode] and restart the session, or stop_worker it.";
        assert_eq!(
            launch_files(&db, &agent, dir.path(), "/cli", "")
                .unwrap_err()
                .to_string(),
            expected
        );
        db::set_meta(&db, "generic_agents", r#"{"opencode":{"command":["fake","{prompt}"],"env":{},"mcp_config":null,"turn_end":"idle","idle_after_sec":30}}"#).unwrap();
        assert!(launch_files(&db, &agent, dir.path(), "/cli", "")
            .unwrap()
            .contains("'fake'"));
        assert!(!paths(dir.path()).run.join("opencode-1-mcp.json").exists());
        for (bus, cli, wt) in [
            (dir.path().join("$bus"), "/cli", "/worktree"),
            (dir.path().to_path_buf(), "/$cli", "/worktree"),
            (dir.path().to_path_buf(), "/cli", "/$worktree"),
        ] {
            agent.worktree = Some(wt.into());
            let error = launch_files(&db, &agent, &bus, cli, "")
                .unwrap_err()
                .to_string();
            assert!(error.contains("path containing '$'"), "{error}");
            assert!(!paths(&bus).run.join("opencode-1-mcp.json").exists());
        }
    }

    #[test]
    fn generic_kind_resolution_uses_session_definitions_and_names_unknown_kinds() {
        let dir = tempfile::tempdir().unwrap();
        let db = db::open_db(dir.path()).unwrap();
        let error = AgentKind::resolve(&db, "unknown").unwrap_err().to_string();
        assert!(error.contains("none defined"), "{error}");
        db::set_meta(&db, "generic_agents", r#"{"opencode":{"command":["fake","{prompt}"],"env":{},"mcp_config":null,"turn_end":"idle","idle_after_sec":30}}"#).unwrap();
        assert_eq!(
            AgentKind::resolve(&db, "opencode").unwrap(),
            AgentKind::Generic("opencode".into())
        );
        for name in ["codex", "claude", "gemini"] {
            assert_eq!(
                AgentKind::resolve(&db, name).unwrap(),
                AgentKind::parse(name).unwrap()
            );
        }
        assert!(AgentKind::parse("opencode").is_err());
        assert!(AgentKind::resolve(&db, "unknown")
            .unwrap_err()
            .to_string()
            .contains("defined: opencode"));
    }

    #[test]
    fn failed_launch_cleanup_removes_only_that_workers_generated_files() {
        let dir = tempfile::tempdir().unwrap();
        let run = paths(dir.path()).run;
        fs::create_dir(&run).unwrap();
        for name in [
            "claude-1.sh",
            "claude-1-mcp.json",
            "claude-1-settings.json",
            "claude-2-mcp.json",
        ] {
            fs::write(run.join(name), "generated").unwrap();
        }
        remove_launch_files(dir.path(), "claude-1").unwrap();
        assert_eq!(fs::read_dir(&run).unwrap().count(), 1);
        assert!(run.join("claude-2-mcp.json").exists());
        remove_launch_files(dir.path(), "claude-1").unwrap();
    }

    #[test]
    fn claude_launch_quotes_arguments_writes_worker_configs_and_keeps_the_pane() {
        let dir = tempfile::tempdir().unwrap();
        let bus = dir.path().join("it's a $bus");
        let db = db::open_db(&bus).unwrap();
        let wt = dir.path().join("it's a $worktree");
        fs::create_dir(&wt).unwrap();
        let p = paths(&bus);
        fs::write(&p.mcp_config, "lead MCP sentinel").unwrap();
        fs::write(&p.claude_settings, "lead settings sentinel").unwrap();
        let bin = dir.path().join("fake claude");
        let cli = dir.path().join("fake agent-bus");
        let shell = dir.path().join("fake shell");
        fs::write(&bin, "#!/bin/bash\nprintf '%s\\0' \"$PWD\" \"$AGENT_BUS_DIR\" \"$@\" > \"$CLAUDE_CAPTURE\"\nexit 7\n").unwrap();
        fs::write(
            &cli,
            "#!/bin/bash\nprintf '%s\\0' \"$AGENT_BUS_DIR\" \"$@\" > \"$CLAUDE_HOOK_CAPTURE\"\n",
        )
        .unwrap();
        fs::write(&shell, "#!/bin/bash\nexit 0\n").unwrap();
        for file in [&bin, &cli, &shell] {
            fs::set_permissions(file, fs::Permissions::from_mode(0o755)).unwrap();
        }
        db.execute("INSERT INTO agents(name, role, kind, worktree) VALUES('claude-1', 'worker', 'claude', ?)", [wt.to_str().unwrap()]).unwrap();
        let agent = db::get_agent(&db, "claude-1").unwrap().unwrap();
        db::set_meta(&db, "claude_bin", bin.to_str().unwrap()).unwrap();
        db::set_meta(&db, "claude_worker_args", "--model 'two words'").unwrap();
        let script = launch_files(&db, &agent, &bus, cli.to_str().unwrap(), "/bin").unwrap();
        let capture = dir.path().join("argv");
        let hook_capture = dir.path().join("hook");
        let env = vec![
            (
                "CLAUDE_CAPTURE".into(),
                capture.to_string_lossy().into_owned(),
            ),
            (
                "CLAUDE_HOOK_CAPTURE".into(),
                hook_capture.to_string_lossy().into_owned(),
            ),
            ("SHELL".into(), shell.to_string_lossy().into_owned()),
        ];
        let result = run(
            "bash",
            &[],
            &RunOptions {
                input: Some(&script),
                env: env.clone(),
                ..Default::default()
            },
        );
        assert!(result.ok, "{}", result.stderr);
        assert_eq!(
            result.stdout,
            "\n[agent-bus] claude-1 exited (exit 7). The pane is kept so you can read its log.\n"
        );
        let argv = fs::read_to_string(&capture).unwrap();
        let argv: Vec<_> = argv.split_terminator('\0').collect();
        let mcp = p.run.join("claude-1-mcp.json");
        let settings = p.run.join("claude-1-settings.json");
        assert_eq!(
            argv,
            vec![
                wt.to_str().unwrap(),
                bus.to_str().unwrap(),
                "--model",
                "two words",
                "--mcp-config",
                mcp.to_str().unwrap(),
                "--settings",
                settings.to_str().unwrap(),
                "--append-system-prompt",
                WORKER_RULES,
                &worker_start_prompt("claude-1")
            ]
        );
        assert_eq!(
            fs::read(&hook_capture).unwrap(),
            format!("{}\0mark-stopped\0claude-1\0", bus.display()).as_bytes()
        );
        let config: Value = serde_json::from_slice(&fs::read(mcp).unwrap()).unwrap();
        assert_eq!(
            config,
            json!({"mcpServers": {"agent-bus": {
                "type": "stdio", "command": cli, "args": ["mcp"],
                "env": {"AGENT_NAME": "claude-1", "AGENT_BUS_DIR": bus}
            }}})
        );
        let settings: Value = serde_json::from_slice(&fs::read(settings).unwrap()).unwrap();
        assert_eq!(
            settings["permissions"],
            json!({"allow": ["mcp__agent-bus"]})
        );
        for (event, kind) in [
            ("Stop", "claude-worker-stop"),
            ("UserPromptSubmit", "claude-worker-busy"),
        ] {
            let hooks = &settings["hooks"][event][0]["hooks"];
            assert_eq!(hooks[0]["type"], "command");
            let result = run(
                "bash",
                &["-c", hooks[0]["command"].as_str().unwrap()],
                &RunOptions {
                    env: env.clone(),
                    ..Default::default()
                },
            );
            assert!(result.ok, "{}", result.stderr);
            assert_eq!(
                fs::read(&hook_capture).unwrap(),
                format!("{}\0hook\0{kind}\0--agent\0claude-1\0", bus.display()).as_bytes()
            );
        }
        assert_eq!(
            fs::read_to_string(p.mcp_config).unwrap(),
            "lead MCP sentinel"
        );
        assert_eq!(
            fs::read_to_string(p.claude_settings).unwrap(),
            "lead settings sentinel"
        );
    }

    #[test]
    fn claude_launch_defaults_permissions_and_reloads_current_meta() {
        let dir = tempfile::tempdir().unwrap();
        let db = db::open_db(dir.path()).unwrap();
        db.execute("INSERT INTO agents(name, role, kind, worktree) VALUES('claude-1', 'worker', 'claude', '/repo')", []).unwrap();
        let agent = db::get_agent(&db, "claude-1").unwrap().unwrap();
        let generate = || launch_files(&db, &agent, dir.path(), "/bin/agent-bus", "/bin").unwrap();
        assert!(generate().contains("'claude' --dangerously-skip-permissions --mcp-config"));
        db::set_meta(&db, "permission_mode", "safe").unwrap();
        let script = generate();
        assert!(script.contains("--permission-mode acceptEdits"));
        assert!(!script.contains("--dangerously-skip-permissions"));
        db::set_meta(&db, "claude_worker_args", "--model sonnet").unwrap();
        db::set_meta(&db, "claude_bin", "/new/claude").unwrap();
        assert!(generate().contains("'/new/claude' --model sonnet --mcp-config"));
        db::set_meta(&db, "claude_worker_args", "").unwrap();
        assert!(!generate().contains("--model sonnet"));
        assert!(AgentKind::parse("unknown")
            .unwrap_err()
            .to_string()
            .contains("expected codex, claude or gemini"));
    }

    #[test]
    fn gemini_launch_quotes_arguments_writes_worker_configs_and_keeps_the_pane() {
        let dir = tempfile::tempdir().unwrap();
        let bus = dir.path().join("it's a bus");
        let db = db::open_db(&bus).unwrap();
        let wt = dir.path().join("it's a worktree");
        fs::create_dir(&wt).unwrap();
        let p = paths(&bus);
        fs::write(&p.mcp_config, "lead MCP sentinel").unwrap();
        fs::write(&p.claude_settings, "lead settings sentinel").unwrap();
        let bin = dir.path().join("fake gemini");
        let cli = dir.path().join("fake agent-bus");
        let shell = dir.path().join("fake shell");
        fs::write(&bin, "#!/bin/bash\nprintf '%s\\0' \"$PWD\" \"$AGENT_BUS_DIR\" \"$GEMINI_CLI_SYSTEM_SETTINGS_PATH\" \"$@\" > \"$GEMINI_CAPTURE\"\nexit 7\n").unwrap();
        fs::write(
            &cli,
            "#!/bin/bash\nprintf '%s\\0' \"$AGENT_BUS_DIR\" \"$@\" > \"$GEMINI_HOOK_CAPTURE\"\n",
        )
        .unwrap();
        fs::write(&shell, "#!/bin/bash\nexit 0\n").unwrap();
        for file in [&bin, &cli, &shell] {
            fs::set_permissions(file, fs::Permissions::from_mode(0o755)).unwrap();
        }
        db.execute("INSERT INTO agents(name, role, kind, worktree) VALUES('gemini-1', 'worker', 'gemini', ?)", [wt.to_str().unwrap()]).unwrap();
        let agent = db::get_agent(&db, "gemini-1").unwrap().unwrap();
        db::set_meta(&db, "gemini_bin", bin.to_str().unwrap()).unwrap();
        db::set_meta(&db, "gemini_worker_args", "--model 'two words'").unwrap();
        let script = launch_files(&db, &agent, &bus, cli.to_str().unwrap(), "/bin").unwrap();
        let capture = dir.path().join("argv");
        let hook_capture = dir.path().join("hook");
        let env = vec![
            (
                "GEMINI_CAPTURE".into(),
                capture.to_string_lossy().into_owned(),
            ),
            (
                "GEMINI_HOOK_CAPTURE".into(),
                hook_capture.to_string_lossy().into_owned(),
            ),
            ("SHELL".into(), shell.to_string_lossy().into_owned()),
        ];
        let result = run(
            "bash",
            &[],
            &RunOptions {
                input: Some(&script),
                env: env.clone(),
                ..Default::default()
            },
        );
        assert!(result.ok, "{}", result.stderr);
        assert_eq!(
            result.stdout,
            "\n[agent-bus] gemini-1 exited (exit 7). The pane is kept so you can read its log.\n"
        );
        let argv = fs::read_to_string(&capture).unwrap();
        let argv: Vec<_> = argv.split_terminator('\0').collect();
        let settings = p.run.join("gemini-1-settings.json");
        assert_eq!(
            argv,
            vec![
                wt.to_str().unwrap(),
                bus.to_str().unwrap(),
                settings.to_str().unwrap(),
                "--model",
                "two words",
                "-i",
                &format!("{WORKER_RULES}\n\n{}", worker_start_prompt("gemini-1"))
            ]
        );
        assert_eq!(
            fs::read(&hook_capture).unwrap(),
            format!("{}\0mark-stopped\0gemini-1\0", bus.display()).as_bytes()
        );
        let settings: Value = serde_json::from_slice(&fs::read(settings).unwrap()).unwrap();
        assert_eq!(
            settings["mcpServers"],
            json!({"agent-bus": {
                "command": cli, "args": ["mcp"], "trust": true,
                "env": {"AGENT_NAME": "gemini-1", "AGENT_BUS_DIR": bus}
            }})
        );
        assert_eq!(settings["hooksConfig"], json!({"enabled": true}));
        assert_eq!(
            settings["security"],
            json!({"folderTrust": {"enabled": false}})
        );
        assert_eq!(fs::read_dir(&wt).unwrap().count(), 0);
        assert_eq!(fs::read_dir(&p.run).unwrap().count(), 1);
        for (event, kind) in [
            ("AfterAgent", "gemini-worker-stop"),
            ("BeforeAgent", "gemini-worker-busy"),
        ] {
            let hooks = &settings["hooks"][event][0]["hooks"];
            assert_eq!(hooks[0]["type"], "command");
            let result = run(
                "bash",
                &["-c", hooks[0]["command"].as_str().unwrap()],
                &RunOptions {
                    env: env.clone(),
                    ..Default::default()
                },
            );
            assert!(result.ok, "{}", result.stderr);
            assert_eq!(
                fs::read(&hook_capture).unwrap(),
                format!("{}\0hook\0{kind}\0--agent\0gemini-1\0", bus.display()).as_bytes()
            );
        }
        assert_eq!(
            fs::read_to_string(p.mcp_config).unwrap(),
            "lead MCP sentinel"
        );
        assert_eq!(
            fs::read_to_string(p.claude_settings).unwrap(),
            "lead settings sentinel"
        );
        remove_launch_files(&bus, "gemini-1").unwrap();
        assert_eq!(fs::read_dir(&p.run).unwrap().count(), 0);
        assert_eq!(fs::read_dir(&wt).unwrap().count(), 0);
    }

    #[test]
    fn gemini_launch_rejects_dollars_in_settings_paths_before_writing_files() {
        let dir = tempfile::tempdir().unwrap();
        let db = db::open_db(dir.path()).unwrap();
        for (bus, cli, wt, rejected) in [
            (dir.path().join("$BUS"), "/bin/agent-bus", "/repo", "$BUS"),
            (dir.path().to_owned(), "/bin/${CLI}", "/repo", "/bin/${CLI}"),
            (
                dir.path().to_owned(),
                "/bin/agent-bus",
                "/repo/$WORKTREE",
                "/repo/$WORKTREE",
            ),
        ] {
            db.execute("INSERT OR REPLACE INTO agents(name, role, kind, worktree) VALUES('gemini-1', 'worker', 'gemini', ?)", [wt]).unwrap();
            let agent = db::get_agent(&db, "gemini-1").unwrap().unwrap();
            let error = launch_files(&db, &agent, &bus, cli, "/bin")
                .unwrap_err()
                .to_string();
            assert!(
                error.starts_with("Gemini workers cannot run from a path containing '$': "),
                "{error}"
            );
            assert!(error.ends_with(rejected), "{error}");
            assert!(!paths(&bus).run.exists());
        }
    }

    #[test]
    fn gemini_launch_defaults_permissions_and_reloads_current_meta() {
        let dir = tempfile::tempdir().unwrap();
        let db = db::open_db(dir.path()).unwrap();
        db.execute("INSERT INTO agents(name, role, kind, worktree) VALUES('gemini-1', 'worker', 'gemini', '/repo')", []).unwrap();
        let agent = db::get_agent(&db, "gemini-1").unwrap().unwrap();
        let generate = || launch_files(&db, &agent, dir.path(), "/bin/agent-bus", "/bin").unwrap();
        assert!(generate().contains("'gemini' --yolo -i"));
        db::set_meta(&db, "permission_mode", "safe").unwrap();
        let script = generate();
        assert!(script.contains("--approval-mode auto_edit"));
        assert!(!script.contains("--yolo"));
        db::set_meta(&db, "gemini_worker_args", "--model sonnet").unwrap();
        db::set_meta(&db, "gemini_bin", "/new/gemini").unwrap();
        assert!(generate().contains("'/new/gemini' --model sonnet -i"));
        db::set_meta(&db, "gemini_worker_args", "").unwrap();
        assert!(!generate().contains("--model sonnet"));
        assert!(AgentKind::parse("unknown")
            .unwrap_err()
            .to_string()
            .contains("expected codex, claude or gemini"));
    }
}
