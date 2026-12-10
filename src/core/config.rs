use anyhow::Context;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap, fs::OpenOptions, io::Read, os::unix::fs::OpenOptionsExt, path::Path,
};

#[derive(Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct ProjectConfig {
    pub session: SessionConfig,
    pub roles: RolesConfig,
    pub agents: BTreeMap<String, AgentConfig>,
}

#[derive(Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct SessionConfig {
    pub max_workers: Option<u32>,
    pub max_rounds: Option<u32>,
    pub check: Option<String>,
    pub task_budget_min: Option<u64>,
    pub run_budget_min: Option<u64>,
    pub layout: Option<String>,
    pub safe: Option<bool>,
    pub keep_worktrees: Option<bool>,
    pub lead: Option<String>,
}

#[derive(Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct RolesConfig {
    pub implementer: Option<String>,
    pub reviewer: Option<String>,
    pub planner: Option<String>,
    pub tester: Option<String>,
}

#[derive(Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct AgentConfig {
    pub bin: Option<String>,
    pub args: Option<String>,
    pub adapter: Option<String>,
    pub command: Option<Vec<String>>,
    pub env: Option<BTreeMap<String, String>>,
    pub turn_end: Option<String>,
    pub idle_after_sec: Option<u64>,
    pub mcp_config: Option<serde_json::Value>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct GenericAgent {
    pub command: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub mcp_config: Option<serde_json::Value>,
    pub turn_end: String,
    pub idle_after_sec: u64,
}

/// Visit only template-shaped tokens; JSON and other braces remain literal.
pub(super) fn substitute(text: &str, mut replace: impl FnMut(&str) -> String) -> String {
    let mut result = String::new();
    let mut rest = text;
    while let Some(start) = rest.find('{') {
        result.push_str(&rest[..start]);
        rest = &rest[start..];
        let token = rest[1..].find(|c: char| !(c.is_ascii_lowercase() || c == '_'));
        if let Some(end) = token.filter(|end| *end > 0 && rest.as_bytes()[end + 1] == b'}') {
            result.push_str(&replace(&rest[..end + 2]));
            rest = &rest[end + 2..];
        } else {
            result.push('{');
            rest = &rest[1..];
        }
    }
    result.push_str(rest);
    result
}

fn validate_template(text: &str, key: &str, has_mcp: bool) -> anyhow::Result<()> {
    let mut error = None;
    substitute(text, |token| {
        if !matches!(
            token,
            "{cli}"
                | "{agent}"
                | "{bus_dir}"
                | "{worktree}"
                | "{mcp_config}"
                | "{prompt}"
                | "{rules}"
                | "{hook_stop}"
                | "{hook_busy}"
        ) {
            error = Some(format!("{key}: unknown placeholder {token}"));
        } else if token == "{mcp_config}" && !has_mcp {
            error = Some(format!("{key}: {{mcp_config}} requires mcp_config"));
        }
        token.into()
    });
    if let Some(error) = error {
        anyhow::bail!("{error}");
    }
    Ok(())
}

fn validate_json(value: &serde_json::Value, key: &str, has_mcp: bool) -> anyhow::Result<()> {
    match value {
        serde_json::Value::String(text) => validate_template(text, key, has_mcp)?,
        serde_json::Value::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                validate_json(item, &format!("{key}[{index}]"), has_mcp)?;
            }
        }
        serde_json::Value::Object(items) => {
            for (name, item) in items {
                validate_template(name, key, has_mcp)?;
                validate_json(item, &format!("{key}.{name}"), has_mcp)?;
            }
        }
        _ => {}
    }
    Ok(())
}

pub fn load(root: &Path) -> anyhow::Result<Option<ProjectConfig>> {
    let path = root.join("agent-bus.toml");
    // Do not follow a config symlink outside the supplied project root.
    let mut file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).with_context(|| format!("Cannot read {}", path.display())),
    };
    anyhow::ensure!(
        file.metadata()?.is_file(),
        "{} must be a regular file",
        path.display()
    );
    let mut source = String::new();
    file.read_to_string(&mut source)
        .with_context(|| format!("Cannot read {}", path.display()))?;
    let config: ProjectConfig =
        toml::from_str(&source).map_err(|error| anyhow::anyhow!("{}: {error}", path.display()))?;
    config
        .validate()
        .map_err(|error| anyhow::anyhow!("{}: {error}", path.display()))?;
    Ok(Some(config))
}

pub fn resolve<T>(cli: Option<T>, env: Option<T>, file: Option<T>, default: T) -> T {
    cli.or(env).or(file).unwrap_or(default)
}

impl ProjectConfig {
    pub fn validate(&self) -> anyhow::Result<()> {
        for (key, value) in [
            ("max_workers", self.session.max_workers),
            ("max_rounds", self.session.max_rounds),
        ] {
            anyhow::ensure!(
                value != Some(0),
                "session.{key} must be a positive integer."
            );
        }
        for (key, value) in [
            ("task_budget_min", self.session.task_budget_min),
            ("run_budget_min", self.session.run_budget_min),
        ] {
            anyhow::ensure!(
                value.is_none_or(|n| n <= i64::MAX as u64),
                "session.{key} must be a non-negative integer no greater than {}.",
                i64::MAX
            );
        }
        if let Some(layout) = &self.session.layout {
            anyhow::ensure!(
                matches!(layout.as_str(), "background" | "split"),
                "session.layout must be background or split (got '{layout}')"
            );
        }
        if let Some(lead) = &self.session.lead {
            anyhow::ensure!(
                matches!(lead.as_str(), "codex" | "claude" | "gemini"),
                "session.lead must be codex, claude or gemini (got '{lead}')"
            );
        }
        for (key, value) in [
            ("roles.implementer", &self.roles.implementer),
            ("roles.reviewer", &self.roles.reviewer),
            ("roles.planner", &self.roles.planner),
            ("roles.tester", &self.roles.tester),
        ] {
            if let Some(kind) = value {
                anyhow::ensure!(
                    matches!(kind.as_str(), "codex" | "claude" | "gemini")
                        || self
                            .agents
                            .get(kind)
                            .is_some_and(|a| a.adapter.as_deref() == Some("generic")),
                    "{key} must be codex, claude, gemini or a defined generic agent (got '{kind}')"
                );
            }
        }
        for (name, agent) in &self.agents {
            let key = format!("agents.{name}");
            anyhow::ensure!(
                !name.is_empty()
                    && name.len() <= 32
                    && name.as_bytes()[0].is_ascii_lowercase()
                    && name
                        .bytes()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_'),
                "{key}: name must match [a-z][a-z0-9_]*"
            );
            anyhow::ensure!(
                !matches!(name.as_str(), "lead" | "bus"),
                "{key}: name is reserved"
            );
            if matches!(name.as_str(), "codex" | "claude" | "gemini") {
                for (field, present) in [
                    ("adapter", agent.adapter.is_some()),
                    ("command", agent.command.is_some()),
                    ("env", agent.env.is_some()),
                    ("turn_end", agent.turn_end.is_some()),
                    ("idle_after_sec", agent.idle_after_sec.is_some()),
                    ("mcp_config", agent.mcp_config.is_some()),
                ] {
                    anyhow::ensure!(
                        !present,
                        "{key}.{field} is only valid with adapter = \"generic\""
                    );
                }
                continue;
            }
            anyhow::ensure!(
                agent.adapter.is_some(),
                "{key} is unknown; expected codex, claude, gemini or adapter = \"generic\""
            );
            anyhow::ensure!(
                agent.adapter.as_deref() == Some("generic"),
                "{key}.adapter must be generic"
            );
            anyhow::ensure!(
                agent.bin.is_none(),
                "{key}.bin is not valid with adapter = \"generic\"; use command"
            );
            anyhow::ensure!(
                agent.args.is_none(),
                "{key}.args is not valid with adapter = \"generic\"; use command"
            );
            let command = agent.command.as_deref().unwrap_or_default();
            anyhow::ensure!(
                !command.is_empty() && !command[0].is_empty(),
                "{key}.command requires a non-empty command[0]"
            );
            anyhow::ensure!(
                command
                    .iter()
                    .map(|s| s.matches("{prompt}").count())
                    .sum::<usize>()
                    == 1,
                "{key}.command must contain {{prompt}} exactly once"
            );
            for (index, text) in command.iter().enumerate() {
                validate_template(
                    text,
                    &format!("{key}.command[{index}]"),
                    agent.mcp_config.is_some(),
                )?;
            }
            for (name, text) in agent.env.iter().flatten() {
                anyhow::ensure!(
                    !name.is_empty()
                        && (name.as_bytes()[0].is_ascii_uppercase() || name.starts_with('_'))
                        && name
                            .bytes()
                            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'_')
                        && !matches!(name.as_str(), "AGENT_BUS_DIR" | "AGENT_NAME"),
                    "{key}.env.{name}: invalid or reserved environment key"
                );
                validate_template(
                    text,
                    &format!("{key}.env.{name}"),
                    agent.mcp_config.is_some(),
                )?;
            }
            let turn_end = agent.turn_end.as_deref().unwrap_or("idle");
            anyhow::ensure!(
                matches!(turn_end, "idle" | "hook"),
                "{key}.turn_end must be idle or hook"
            );
            anyhow::ensure!(
                agent.idle_after_sec.is_none_or(|n| (1..=3600).contains(&n)),
                "{key}.idle_after_sec must be between 1 and 3600"
            );
            anyhow::ensure!(
                turn_end != "hook" || agent.idle_after_sec.is_none(),
                "{key}.idle_after_sec is only valid with turn_end = \"idle\""
            );
            if let Some(value) = &agent.mcp_config {
                anyhow::ensure!(value.is_object(), "{key}.mcp_config must be a table");
                validate_json(value, &format!("{key}.mcp_config"), true)?;
            }
        }
        Ok(())
    }

    pub fn generic_agents(&self) -> BTreeMap<String, GenericAgent> {
        self.agents
            .iter()
            .filter(|(_, agent)| agent.adapter.as_deref() == Some("generic"))
            .map(|(name, agent)| {
                (
                    name.clone(),
                    GenericAgent {
                        command: agent.command.clone().unwrap_or_default(),
                        env: agent.env.clone().unwrap_or_default(),
                        mcp_config: agent.mcp_config.clone(),
                        turn_end: agent.turn_end.clone().unwrap_or_else(|| "idle".into()),
                        idle_after_sec: agent.idle_after_sec.unwrap_or(30),
                    },
                )
            })
            .collect()
    }

    /// Only explicitly configured values contribute metadata. Wiring must keep CLI and
    /// environment precedence over these values (CLI > env > file > default).
    pub fn meta_pairs(&self) -> Vec<(&'static str, String)> {
        let codex = self.agents.get("codex");
        let claude = self.agents.get("claude");
        let gemini = self.agents.get("gemini");
        [
            (
                "max_workers",
                self.session.max_workers.map(|n| n.to_string()),
            ),
            ("max_rounds", self.session.max_rounds.map(|n| n.to_string())),
            ("check_cmd", self.session.check.clone()),
            (
                "task_budget_min",
                self.session.task_budget_min.map(|n| n.to_string()),
            ),
            (
                "run_budget_min",
                self.session.run_budget_min.map(|n| n.to_string()),
            ),
            ("layout", self.session.layout.clone()),
            (
                "keep_worktrees",
                self.session.keep_worktrees.map(|keep| keep.to_string()),
            ),
            (
                "permission_mode",
                self.session
                    .safe
                    .map(|safe| if safe { "safe" } else { "bypass" }.into()),
            ),
            ("lead_kind", self.session.lead.clone()),
            ("codex_bin", codex.and_then(|a| a.bin.clone())),
            ("codex_args", codex.and_then(|a| a.args.clone())),
            ("claude_bin", claude.and_then(|a| a.bin.clone())),
            ("claude_worker_args", claude.and_then(|a| a.args.clone())),
            ("gemini_bin", gemini.and_then(|a| a.bin.clone())),
            ("gemini_worker_args", gemini.and_then(|a| a.args.clone())),
            ("role_implementer", self.roles.implementer.clone()),
            ("role_reviewer", self.roles.reviewer.clone()),
            ("role_planner", self.roles.planner.clone()),
            ("role_tester", self.roles.tester.clone()),
            (
                "generic_agents",
                (!self.generic_agents().is_empty()).then(|| {
                    serde_json::to_string(&self.generic_agents()).expect("generic agent JSON")
                }),
            ),
        ]
        .into_iter()
        .filter_map(|(key, value)| value.map(|value| (key, value)))
        .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn fixture(source: &str) -> tempfile::TempDir {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("agent-bus.toml"), source).unwrap();
        root
    }

    #[test]
    fn generic_definitions_validate_and_store_raw_templates_with_defaults() {
        let root = fixture(
            r#"
[roles]
implementer = "opencode"
reviewer = "opencode"
planner = "opencode"
tester = "opencode"
[agents.opencode]
adapter = "generic"
command = ["fake", "--p", "{prompt}"]
env = { CONFIG = "{mcp_config}" }
[agents.opencode.mcp_config]
"{agent}" = { command = ["{cli}", "mcp"], env = { AGENT_BUS_DIR = "{bus_dir}" } }
"#,
        );
        let config = load(root.path()).unwrap().unwrap();
        let pairs = config.meta_pairs();
        let json = pairs
            .iter()
            .find(|(key, _)| *key == "generic_agents")
            .unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&json.1).unwrap(),
            serde_json::json!({
                "opencode": {
                    "command": ["fake", "--p", "{prompt}"],
                    "env": {"CONFIG": "{mcp_config}"},
                    "mcp_config": {"{agent}": {"command": ["{cli}", "mcp"], "env": {"AGENT_BUS_DIR": "{bus_dir}"}}},
                    "turn_end": "idle", "idle_after_sec": 30
                }
            })
        );
        for role in ["implementer", "reviewer", "planner", "tester"] {
            assert!(pairs
                .iter()
                .any(|(key, value)| *key == format!("role_{role}") && value == "opencode"));
        }
        let hook = fixture(
            "[agents.opencode]\nadapter='generic'\ncommand=['fake','{prompt}']\nturn_end='hook'",
        );
        assert_eq!(
            load(hook.path()).unwrap().unwrap().generic_agents()["opencode"].turn_end,
            "hook"
        );
    }

    #[test]
    fn generic_validation_errors_name_the_file_and_offending_key() {
        for (fields, key) in [
            ("", "command"),
            ("command=[]", "command"),
            ("command=['','{prompt}']", "command"),
            ("command=['fake']", "command"),
            ("command=['{prompt}','{prompt}']", "command"),
            ("command=['fake','--p={prompt}{prompt}']", "command"),
            ("command=['fake','{promt}','{prompt}']", "command[1]"),
            ("command=['fake','{prompt}']\nbin='fake'", "bin"),
            ("command=['fake','{prompt}']\nargs='--x'", "args"),
            ("command=['fake','{prompt}']\nturn_end='other'", "turn_end"),
            (
                "command=['fake','{prompt}']\nidle_after_sec=0",
                "idle_after_sec",
            ),
            (
                "command=['fake','{prompt}']\nidle_after_sec=3601",
                "idle_after_sec",
            ),
            (
                "command=['fake','{prompt}']\nturn_end='hook'\nidle_after_sec=1",
                "idle_after_sec",
            ),
            ("command=['fake','{prompt}','{mcp_config}']", "command[2]"),
            (
                "command=['fake','{prompt}']\nenv={CONFIG='{mcp_config}'}",
                "env.CONFIG",
            ),
            (
                "command=['fake','{prompt}']\nenv={CONFIG='{typo}'}",
                "env.CONFIG",
            ),
            (
                "command=['fake','{prompt}']\nenv={AGENT_NAME='x'}",
                "env.AGENT_NAME",
            ),
            (
                "command=['fake','{prompt}']\nenv={AGENT_BUS_DIR='x'}",
                "env.AGENT_BUS_DIR",
            ),
            ("command=['fake','{prompt}']\nenv={lower='x'}", "env.lower"),
            (
                "command=['fake','{prompt}']\nenv={'BAD-NAME'='x'}",
                "env.BAD-NAME",
            ),
            ("command=['fake','{prompt}']\nenv={'1BAD'='x'}", "env.1BAD"),
            (
                "command=['fake','{prompt}']\nmcp_config={key='{typo}'}",
                "mcp_config.key",
            ),
            (
                "command=['fake','{prompt}']\nmcp_config={'{typo}'='x'}",
                "mcp_config",
            ),
            ("command=['fake','{prompt}']\nmcp_config=[]", "mcp_config"),
        ] {
            let root = fixture(&format!("[agents.opencode]\nadapter='generic'\n{fields}"));
            let error = load(root.path()).unwrap_err().to_string();
            assert!(error.contains(&format!("agents.opencode.{key}")), "{error}");
            assert!(error.contains(root.path().to_str().unwrap()), "{error}");
        }
        for name in [
            "op-1",
            "1op",
            "Op",
            "",
            "abcdefghijklmnopqrstuvwxyzabcdefg",
            "lead",
            "bus",
        ] {
            let root = fixture(&format!(
                "[agents.'{name}']\nadapter='generic'\ncommand=['fake','{{prompt}}']"
            ));
            assert!(load(root.path())
                .unwrap_err()
                .to_string()
                .contains(&format!("agents.{name}")));
        }
        for (source, key) in [
            (
                "[agents.opencode]\ncommand=['fake','{prompt}']",
                "agents.opencode",
            ),
            (
                "[agents.opencode]\nadapter='other'",
                "agents.opencode.adapter",
            ),
            ("[roles]\nimplementer='opencode'", "roles.implementer"),
        ] {
            assert!(load(fixture(source).path())
                .unwrap_err()
                .to_string()
                .contains(key));
        }
        for builtin in ["codex", "claude", "gemini"] {
            for (field, value) in [
                ("adapter", "'generic'"),
                ("command", "['fake','{prompt}']"),
                ("env", "{}"),
                ("mcp_config", "{}"),
                ("turn_end", "'idle'"),
                ("idle_after_sec", "30"),
            ] {
                let root = fixture(&format!("[agents.{builtin}]\n{field}={value}"));
                assert!(load(root.path())
                    .unwrap_err()
                    .to_string()
                    .contains(&format!("agents.{builtin}.{field}")));
            }
        }
        let valid = fixture("[agents.opencode]\nadapter='generic'\ncommand=['fake','{prompt}', '{other1}', '{UPPER}', '{}']\nenv={_OK1='literal'}\nidle_after_sec=3600");
        assert!(load(valid.path()).is_ok());
    }

    #[test]
    fn missing_and_empty_configs_preserve_defaults_without_searching_parents() {
        let parent = fixture("unknown = true");
        let root = parent.path().join("project");
        fs::create_dir(&root).unwrap();
        assert_eq!(load(&root).unwrap(), None);
        assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
        fs::write(root.join("agent-bus.toml"), "").unwrap();
        let config = load(&root).unwrap().unwrap();
        assert_eq!(config, ProjectConfig::default());
        assert!(config.meta_pairs().is_empty());
        assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
    }

    #[test]
    fn example_loads_and_contributes_exact_metadata_keys() {
        let root = fixture(include_str!("../../agent-bus.example.toml"));
        let config = load(root.path()).unwrap().unwrap();
        assert_eq!(config.session.max_workers, Some(3));
        assert_eq!(config.roles.reviewer.as_deref(), Some("claude"));
        assert_eq!(
            config.meta_pairs(),
            [
                ("max_workers", "3"),
                ("max_rounds", "3"),
                ("check_cmd", "cargo test"),
                ("task_budget_min", "60"),
                ("run_budget_min", "240"),
                ("layout", "background"),
                ("permission_mode", "bypass"),
                ("codex_bin", "codex"),
                ("claude_bin", "claude"),
                ("role_implementer", "codex"),
                ("role_reviewer", "claude"),
            ]
            .map(|(key, value)| (key, value.to_owned()))
        );
    }

    #[test]
    fn partial_configs_preserve_zero_false_and_empty_overrides() {
        let root = fixture("[session]\ntask_budget_min = 0\nrun_budget_min = 0\nsafe = true\nkeep_worktrees = false\nlayout = 'split'\ncheck = ''\n[roles]\nimplementer = 'claude'\nreviewer = 'codex'\n[agents.claude]\nargs = ''\n");
        let config = load(root.path()).unwrap().unwrap();
        assert_eq!(
            config.meta_pairs(),
            [
                ("check_cmd", ""),
                ("task_budget_min", "0"),
                ("run_budget_min", "0"),
                ("layout", "split"),
                ("keep_worktrees", "false"),
                ("permission_mode", "safe"),
                ("claude_worker_args", ""),
                ("role_implementer", "claude"),
                ("role_reviewer", "codex"),
            ]
            .map(|(key, value)| (key, value.to_owned()))
        );
    }

    #[test]
    fn parse_errors_name_the_file_key_and_location() {
        for (source, key) in [
            ("typo = true", "typo"),
            ("[session]\nmax_worker = 3", "max_worker"),
            ("[roles]\nunknown = 'codex'", "unknown"),
            ("[agents.codex]\ncommand = 'codex'", "command"),
            ("[session]\nmax_workers = 'three'", "max_workers"),
            ("[session]\nmax_rounds = -1", "max_rounds"),
            ("[session]\nmax_workers = 4294967296", "max_workers"),
            ("[session]\ntask_budget_min = -1", "task_budget_min"),
            ("[session]\nrun_budget_min = 1.5", "run_budget_min"),
            ("[session]\ncheck = false", "check"),
            ("[session]\nsafe = 'false'", "safe"),
            ("[session]\nkeep_worktrees = 'true'", "keep_worktrees"),
            ("[roles]\nimplementer = 1", "implementer"),
            ("[agents.claude]\nargs = []", "args"),
        ] {
            let root = fixture(source);
            let error = load(root.path()).unwrap_err().to_string();
            assert!(
                error.contains(root.path().join("agent-bus.toml").to_str().unwrap()),
                "{error}"
            );
            assert!(error.contains(key), "{error}");
            assert!(
                error.contains("line") && error.contains("column"),
                "{error}"
            );
        }
    }

    #[test]
    fn gemini_config_accepts_binary_args_and_roles_and_prints_metadata() {
        let root = fixture("[agents.gemini]\nbin='custom-gemini'\nargs='-m test'\n[roles]\nimplementer='gemini'\nreviewer='gemini'");
        let config = load(root.path()).unwrap().unwrap();
        assert_eq!(
            config.meta_pairs(),
            vec![
                ("gemini_bin", "custom-gemini".into()),
                ("gemini_worker_args", "-m test".into()),
                ("role_implementer", "gemini".into()),
                ("role_reviewer", "gemini".into()),
            ]
        );
    }

    #[test]
    fn planner_and_tester_roles_accept_all_kinds_and_contribute_metadata() {
        for kind in ["codex", "claude", "gemini"] {
            let root = fixture(&format!("[roles]\nplanner='{kind}'\ntester='{kind}'"));
            assert_eq!(
                load(root.path()).unwrap().unwrap().meta_pairs(),
                vec![("role_planner", kind.into()), ("role_tester", kind.into())]
            );
        }
        for (role, value) in [
            ("planner", "'unknown'"),
            ("tester", "'Gemini'"),
            ("planner", "1"),
            ("tester", "[]"),
        ] {
            let root = fixture(&format!("[roles]\n{role}={value}"));
            assert!(load(root.path()).unwrap_err().to_string().contains(role));
        }
    }

    #[test]
    fn invalid_layout_roles_and_agent_names_identify_the_key_and_file() {
        for (source, key) in [
            ("[session]\nlayout = 'grid'", "session.layout"),
            ("[roles]\nimplementer = 'unknown'", "roles.implementer"),
            ("[roles]\nreviewer = 'Claude'", "roles.reviewer"),
            ("[agents.unknown]\nbin = 'unknown'", "agents.unknown"),
        ] {
            let root = fixture(source);
            let error = load(root.path()).unwrap_err().to_string();
            assert!(
                error.contains(root.path().join("agent-bus.toml").to_str().unwrap()),
                "{error}"
            );
            assert!(error.contains(key), "{error}");
        }
    }

    #[test]
    fn session_lead_accepts_known_kinds_and_rejects_others() {
        for kind in ["codex", "claude", "gemini"] {
            let root = fixture(&format!("[session]\nlead = '{kind}'"));
            assert_eq!(
                load(root.path()).unwrap().unwrap().meta_pairs(),
                vec![("lead_kind", kind.into())]
            );
        }
        for value in ["x", "Codex", "", "generic"] {
            let root = fixture(&format!("[session]\nlead = '{value}'"));
            let error = load(root.path()).unwrap_err().to_string();
            assert!(
                error.contains(root.path().join("agent-bus.toml").to_str().unwrap()),
                "{error}"
            );
            assert!(
                error.ends_with(&format!(
                    "session.lead must be codex, claude or gemini (got '{value}')"
                )),
                "{error}"
            );
        }
        let root = fixture("[session]\nlead = 1");
        assert!(load(root.path()).unwrap_err().to_string().contains("lead"));
    }

    #[test]
    fn linked_configs_and_directories_are_not_read() {
        let outside = fixture("[session]\ncheck = 'outside'");
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("agent-bus.toml");
        std::os::unix::fs::symlink(outside.path().join("agent-bus.toml"), &path).unwrap();
        assert!(load(root.path())
            .unwrap_err()
            .to_string()
            .contains(path.to_str().unwrap()));
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        assert!(load(root.path())
            .unwrap_err()
            .to_string()
            .contains("regular file"));
        assert_eq!(
            fs::read_to_string(outside.path().join("agent-bus.toml")).unwrap(),
            "[session]\ncheck = 'outside'"
        );
    }

    #[test]
    fn resolution_prefers_cli_then_env_then_file_then_default() {
        assert_eq!(resolve(Some(1), Some(2), Some(3), 4), 1);
        assert_eq!(resolve(None, Some(2), Some(3), 4), 2);
        assert_eq!(resolve(None, None, Some(3), 4), 3);
        assert_eq!(resolve(None, None, None, 4), 4);
        assert!(!resolve(Some(false), Some(true), None, true));
        assert_eq!(resolve(None, Some(0), Some(3), 4), 0);
        assert_eq!(
            resolve(None, None, Some(String::new()), "default".into()),
            ""
        );
    }
}
