use super::args::flag;
use anyhow::Context;
use std::{env, ffi::OsString, fs, io::ErrorKind, path::Path, path::PathBuf};

const SKILL: &str = include_str!("../../skills/worker-codex/SKILL.md");

#[derive(Debug, PartialEq)]
enum Outcome {
    Installed,
    Updated,
    UpToDate,
    Differs,
    Symlink,
}

fn skills_dir(config: Option<OsString>, home: Option<OsString>) -> anyhow::Result<PathBuf> {
    if let Some(config) = config.filter(|value| !value.is_empty()) {
        return Ok(PathBuf::from(config).join("skills"));
    }
    let home = home.filter(|value| !value.is_empty()).context(
        "Cannot install the worker-codex skill: set CLAUDE_CONFIG_DIR or HOME to a non-empty path.",
    )?;
    Ok(PathBuf::from(home).join(".claude/skills"))
}

fn install_into(skills_dir: &Path, force: bool) -> anyhow::Result<Outcome> {
    let dir = skills_dir.join("worker-codex");
    let path = dir.join("SKILL.md");
    let mut replaced_symlink = false;
    match fs::symlink_metadata(&dir) {
        Ok(meta) if meta.file_type().is_symlink() => {
            if !force {
                return Ok(Outcome::Symlink);
            }
            fs::remove_file(&dir).with_context(|| format!("Cannot remove {}", dir.display()))?;
            replaced_symlink = true;
        }
        Ok(_) => {}
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => {
            return Err(error).with_context(|| format!("Cannot inspect {}", dir.display()))
        }
    }
    let outcome = match fs::symlink_metadata(&path) {
        Ok(meta) => {
            // A linked SKILL.md must not be written through either.
            if !meta.file_type().is_symlink()
                && fs::read(&path).with_context(|| format!("Cannot read {}", path.display()))?
                    == SKILL.as_bytes()
            {
                return Ok(Outcome::UpToDate);
            }
            if !force {
                return Ok(Outcome::Differs);
            }
            if meta.file_type().is_symlink() {
                fs::remove_file(&path)
                    .with_context(|| format!("Cannot remove {}", path.display()))?;
            }
            Outcome::Updated
        }
        Err(error) if error.kind() == ErrorKind::NotFound => {
            if replaced_symlink {
                Outcome::Updated
            } else {
                Outcome::Installed
            }
        }
        Err(error) => {
            return Err(error).with_context(|| format!("Cannot inspect {}", path.display()))
        }
    };
    fs::create_dir_all(&dir).with_context(|| format!("Cannot create {}", dir.display()))?;
    fs::write(&path, SKILL).with_context(|| format!("Cannot write {}", path.display()))?;
    Ok(outcome)
}

pub fn install_skill(args: &[String]) -> anyhow::Result<()> {
    for arg in args {
        anyhow::ensure!(
            arg == "--force",
            "Unknown argument for install-skill: {arg}. Usage: agent-bus install-skill [--force]"
        );
    }
    let skills = skills_dir(env::var_os("CLAUDE_CONFIG_DIR"), env::var_os("HOME"))?;
    let path = skills.join("worker-codex/SKILL.md");
    let message = match install_into(&skills, flag(args, "--force"))? {
        Outcome::Installed => "Installed the worker-codex skill",
        Outcome::Updated => "Updated the worker-codex skill",
        Outcome::UpToDate => "The worker-codex skill is up to date",
        Outcome::Differs => "The worker-codex skill differs from the bundled version; run `agent-bus install-skill --force` to replace it",
        Outcome::Symlink => "The worker-codex skill directory is a symlink; run `agent-bus install-skill --force` to replace only the link",
    };
    println!("{message}: {}", path.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fresh_install_and_idempotent_runs_preserve_other_files() {
        let temp = tempfile::tempdir().unwrap();
        let skills = temp.path().join("skills");
        assert_eq!(install_into(&skills, false).unwrap(), Outcome::Installed);
        let path = skills.join("worker-codex/SKILL.md");
        assert_eq!(fs::read(&path).unwrap(), SKILL.as_bytes());
        fs::write(skills.join("worker-codex/notes"), "keep").unwrap();
        fs::create_dir(skills.join("another-skill")).unwrap();
        let modified = fs::metadata(&path).unwrap().modified().unwrap();
        for force in [false, true] {
            assert_eq!(install_into(&skills, force).unwrap(), Outcome::UpToDate);
            assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), modified);
        }
        assert_eq!(
            fs::read(skills.join("worker-codex/notes")).unwrap(),
            b"keep"
        );
        assert!(skills.join("another-skill").is_dir());
    }

    #[test]
    fn differing_content_requires_force() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("worker-codex");
        fs::create_dir(&dir).unwrap();
        let path = dir.join("SKILL.md");
        fs::write(&path, "custom skill").unwrap();
        assert_eq!(install_into(temp.path(), false).unwrap(), Outcome::Differs);
        assert_eq!(fs::read(&path).unwrap(), b"custom skill");
        assert_eq!(install_into(temp.path(), true).unwrap(), Outcome::Updated);
        assert_eq!(fs::read(&path).unwrap(), SKILL.as_bytes());
    }

    #[cfg(unix)]
    #[test]
    fn symlink_directory_requires_force_and_preserves_target() {
        let temp = tempfile::tempdir().unwrap();
        let target = temp.path().join("clone");
        fs::create_dir(&target).unwrap();
        fs::write(target.join("SKILL.md"), "clone skill").unwrap();
        let skills = temp.path().join("skills");
        fs::create_dir(&skills).unwrap();
        let link = skills.join("worker-codex");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert_eq!(install_into(&skills, false).unwrap(), Outcome::Symlink);
        assert_eq!(fs::read_link(&link).unwrap(), target);
        assert_eq!(fs::read(target.join("SKILL.md")).unwrap(), b"clone skill");
        assert_eq!(install_into(&skills, true).unwrap(), Outcome::Updated);
        assert!(!fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(fs::read(link.join("SKILL.md")).unwrap(), SKILL.as_bytes());
        assert_eq!(fs::read(target.join("SKILL.md")).unwrap(), b"clone skill");
    }

    #[cfg(unix)]
    #[test]
    fn linked_file_and_dangling_directory_never_write_through() {
        let temp = tempfile::tempdir().unwrap();
        let target = temp.path().join("custom.md");
        fs::write(&target, "custom skill").unwrap();
        let dir = temp.path().join("worker-codex");
        fs::create_dir(&dir).unwrap();
        let path = dir.join("SKILL.md");
        std::os::unix::fs::symlink(&target, &path).unwrap();
        assert_eq!(install_into(temp.path(), false).unwrap(), Outcome::Differs);
        assert_eq!(fs::read_link(&path).unwrap(), target);
        assert_eq!(install_into(temp.path(), true).unwrap(), Outcome::Updated);
        assert_eq!(fs::read(&path).unwrap(), SKILL.as_bytes());
        assert_eq!(fs::read(&target).unwrap(), b"custom skill");

        fs::remove_dir_all(&dir).unwrap();
        let missing = temp.path().join("missing-clone");
        std::os::unix::fs::symlink(&missing, &dir).unwrap();
        assert_eq!(install_into(temp.path(), false).unwrap(), Outcome::Symlink);
        assert_eq!(install_into(temp.path(), true).unwrap(), Outcome::Updated);
        assert!(!missing.exists());
    }

    #[test]
    fn destination_uses_nonempty_config_then_home() {
        assert_eq!(
            skills_dir(Some("config".into()), Some("home".into())).unwrap(),
            PathBuf::from("config/skills")
        );
        for config in [None, Some("".into())] {
            assert_eq!(
                skills_dir(config.clone(), Some("home".into())).unwrap(),
                PathBuf::from("home/.claude/skills")
            );
            assert!(skills_dir(config.clone(), None).is_err());
            assert!(skills_dir(config, Some("".into())).is_err());
        }
        assert!(skills_dir(Some("config".into()), None).is_ok());
    }

    #[test]
    fn rejects_unknown_arguments_before_installing() {
        for arg in ["--unknown", "unexpected"] {
            let error = install_skill(&[arg.into()]).unwrap_err().to_string();
            assert!(error.contains(arg));
            assert!(error.contains("Usage: agent-bus install-skill [--force]"));
        }
    }

    #[test]
    fn bundled_content_matches_source() {
        assert_eq!(
            SKILL.as_bytes(),
            fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("skills/worker-codex/SKILL.md"))
                .unwrap()
        );
    }
}
