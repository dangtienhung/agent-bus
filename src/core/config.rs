use anyhow::Context;
use serde::Deserialize;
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
        for (key, value) in [
            ("roles.implementer", &self.roles.implementer),
            ("roles.reviewer", &self.roles.reviewer),
            ("roles.planner", &self.roles.planner),
            ("roles.tester", &self.roles.tester),
        ] {
            if let Some(kind) = value {
                anyhow::ensure!(
                    matches!(kind.as_str(), "codex" | "claude" | "gemini"),
                    "{key} must be codex, claude or gemini (got '{kind}')"
                );
            }
        }
        for kind in self.agents.keys() {
            anyhow::ensure!(
                matches!(kind.as_str(), "codex" | "claude" | "gemini"),
                "agents.{kind} is unknown; expected codex, claude or gemini"
            );
        }
        Ok(())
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
                "permission_mode",
                self.session
                    .safe
                    .map(|safe| if safe { "safe" } else { "bypass" }.into()),
            ),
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
        let root = fixture("[session]\ntask_budget_min = 0\nrun_budget_min = 0\nsafe = true\nlayout = 'split'\ncheck = ''\n[roles]\nimplementer = 'claude'\nreviewer = 'codex'\n[agents.claude]\nargs = ''\n");
        let config = load(root.path()).unwrap().unwrap();
        assert_eq!(
            config.meta_pairs(),
            [
                ("check_cmd", ""),
                ("task_budget_min", "0"),
                ("run_budget_min", "0"),
                ("layout", "split"),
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
