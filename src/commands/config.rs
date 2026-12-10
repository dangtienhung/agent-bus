use crate::{core::config::load, infra::git::git_root};
use std::path::Path;

pub fn config(args: &[String]) -> anyhow::Result<()> {
    anyhow::ensure!(args == ["check"], "Usage: agent-bus config check");
    let root = git_root(&std::env::current_dir()?)?;
    print!("{}", check(Path::new(&root))?);
    Ok(())
}

fn check(root: &Path) -> anyhow::Result<String> {
    let Some(config) = load(root)? else {
        return Ok("No agent-bus.toml found.\n".into());
    };
    let pairs = config.meta_pairs();
    if pairs.is_empty() {
        return Ok("No project overrides; session defaults apply.\n".into());
    }
    Ok(pairs
        .into_iter()
        .map(|(key, value)| format!("{key} = {value:?}\n"))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn check_prints_generic_metadata_and_rejects_bad_names_without_bus_state() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("agent-bus.toml");
        fs::write(
            &file,
            "[agents.opencode]\nadapter='generic'\ncommand=['fake','{prompt}']",
        )
        .unwrap();
        assert!(check(root.path()).unwrap().starts_with("generic_agents = "));
        fs::write(
            &file,
            "[agents.op-1]\nadapter='generic'\ncommand=['fake','{prompt}']",
        )
        .unwrap();
        assert!(check(root.path())
            .unwrap_err()
            .to_string()
            .contains("agents.op-1"));
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);
    }

    #[test]
    fn check_prints_planner_and_tester_roles() {
        let root = tempfile::tempdir().unwrap();
        fs::write(
            root.path().join("agent-bus.toml"),
            "[roles]\nplanner='gemini'\ntester='codex'",
        )
        .unwrap();
        assert_eq!(
            check(root.path()).unwrap(),
            "role_planner = \"gemini\"\nrole_tester = \"codex\"\n"
        );
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);
    }

    #[test]
    fn check_prints_lead_kind_and_rejects_unknown_leads() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("agent-bus.toml");
        fs::write(&file, "[session]\nlead = 'codex'").unwrap();
        assert_eq!(check(root.path()).unwrap(), "lead_kind = \"codex\"\n");
        fs::write(&file, "[session]\nlead = 'x'").unwrap();
        assert!(check(root.path())
            .unwrap_err()
            .to_string()
            .contains("session.lead must be codex, claude or gemini (got 'x')"));
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);
    }

    #[test]
    fn check_prints_gemini_keys_without_creating_bus_state() {
        let root = tempfile::tempdir().unwrap();
        fs::write(
            root.path().join("agent-bus.toml"),
            "[agents.gemini]\nbin='custom-gemini'\nargs='-m test'",
        )
        .unwrap();
        assert_eq!(
            check(root.path()).unwrap(),
            "gemini_bin = \"custom-gemini\"\ngemini_worker_args = \"-m test\"\n"
        );
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);
    }

    #[test]
    fn check_shows_configured_values_without_creating_bus_state() {
        let root = tempfile::tempdir().unwrap();
        assert_eq!(check(root.path()).unwrap(), "No agent-bus.toml found.\n");
        let path = root.path().join("agent-bus.toml");
        fs::write(&path, "").unwrap();
        assert_eq!(
            check(root.path()).unwrap(),
            "No project overrides; session defaults apply.\n"
        );
        let source =
            "[session]\ncheck = 'cargo test'\nsafe = false\n[roles]\nreviewer = 'claude'\n";
        fs::write(&path, source).unwrap();
        assert_eq!(check(root.path()).unwrap(), "check_cmd = \"cargo test\"\npermission_mode = \"bypass\"\nrole_reviewer = \"claude\"\n");
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);
        assert_eq!(fs::read_to_string(&path).unwrap(), source);
        fs::write(&path, "[roles]\nreviewer = 'typo'").unwrap();
        assert!(check(root.path()).is_err());
        for args in [
            vec![],
            vec!["bad".into()],
            vec!["check".into(), "extra".into()],
        ] {
            assert_eq!(
                config(&args).unwrap_err().to_string(),
                "Usage: agent-bus config check"
            );
        }
    }
}
