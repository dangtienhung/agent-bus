use super::{args::nonnegative_int_opt, up};
use crate::{
    core::{
        config,
        context::{paths, Paths, BUS_DIR_NAME},
        db::{get_meta, open_db, set_meta, Db},
    },
    infra::{
        git::{current_branch, git_root, uncommitted},
        shell::{must, RunOptions},
        tmux::Tmux,
    },
    prompts::lead::RunPromptOpts,
};
use anyhow::Context;
use std::{fs, path::Path};

pub const DEFAULT_RUN_BUDGET_MIN: i64 = 240;

pub(super) enum RunConfig {
    New {
        goal: String,
        budget_min: i64,
        pr: bool,
    },
    Resume,
}

fn run_budget(raw: Option<&str>) -> anyhow::Result<i64> {
    let name = "--run-budget-min / AGENT_BUS_RUN_BUDGET_MIN";
    let Some(raw) = raw else {
        return Ok(DEFAULT_RUN_BUDGET_MIN);
    };
    if !raw.is_empty() {
        if let Ok(n) = nonnegative_int_opt(&[name.into(), raw.into()], name, DEFAULT_RUN_BUDGET_MIN)
        {
            return Ok(n);
        }
    }
    anyhow::bail!("{name} must be a non-negative integer (minutes).")
}

fn parse(
    args: &[String],
    env_budget: Option<&str>,
    file_budget: impl FnOnce() -> anyhow::Result<Option<u64>>,
) -> anyhow::Result<(Vec<String>, RunConfig)> {
    let mut up_args = Vec::new();
    let (mut goal, mut spec, mut budget) = (None, None, None);
    let (mut resume, mut pr) = (false, false);
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--resume" => resume = true,
            "--pr" => pr = true,
            "--safe" | "--no-attach" => up_args.push(arg.clone()),
            "--spec" | "--run-budget-min" | "--max-workers" | "--max-rounds" | "--session"
            | "--check" | "--layout" | "--task-budget-min" | "--lead" => {
                let value = args
                    .next()
                    .filter(|s| !s.is_empty() || arg == "--check")
                    .ok_or_else(|| anyhow::anyhow!("{arg} requires a value."))?;
                match arg.as_str() {
                    "--spec" => {
                        anyhow::ensure!(spec.is_none(), "Pass --spec only once.");
                        spec = Some(value.clone());
                    }
                    "--run-budget-min" => budget = Some(value.clone()),
                    _ => up_args.extend([arg.clone(), value.clone()]),
                }
            }
            "--" => {
                let value = args
                    .next()
                    .ok_or_else(|| anyhow::anyhow!("Pass one goal after --."))?;
                anyhow::ensure!(
                    goal.is_none() && args.next().is_none(),
                    "Pass exactly one goal."
                );
                goal = Some(value.clone());
            }
            value if value.starts_with('-') => anyhow::bail!("Unknown run option: {value}"),
            _ => {
                anyhow::ensure!(goal.is_none(), "Pass exactly one goal.");
                goal = Some(arg.clone());
            }
        }
    }
    if resume {
        anyhow::ensure!(
            goal.is_none() && spec.is_none() && budget.is_none() && !pr,
            "--resume cannot be combined with a goal, --spec, --pr or --run-budget-min."
        );
        return Ok((up_args, RunConfig::Resume));
    }
    anyhow::ensure!(
        !(goal.is_some() && spec.is_some()),
        "Pass a goal or --spec FILE, not both."
    );
    let goal = match (goal, spec) {
        (Some(goal), _) => goal,
        (_, Some(file)) => fs::read_to_string(&file)
            .with_context(|| format!("Could not read goal spec '{file}'"))?,
        _ => anyhow::bail!("Pass a goal or --spec FILE, or use agent-bus run --resume."),
    };
    anyhow::ensure!(!goal.trim().is_empty(), "The run goal must not be empty.");
    let budget_min = if budget.is_some() || env_budget.is_some() {
        run_budget(budget.as_deref().or(env_budget))?
    } else {
        file_budget()?
            .map(|n| n as i64)
            .unwrap_or(DEFAULT_RUN_BUDGET_MIN)
    };
    Ok((
        up_args,
        RunConfig::New {
            goal,
            budget_min,
            pr,
        },
    ))
}

pub fn run(args: &[String]) -> anyhow::Result<()> {
    let (mut args, config) = parse(
        args,
        std::env::var("AGENT_BUS_RUN_BUDGET_MIN").ok().as_deref(),
        || {
            let root = git_root(&std::env::current_dir()?)?;
            Ok(config::load(Path::new(&root))?.and_then(|file| file.session.run_budget_min))
        },
    )?;
    if matches!(config, RunConfig::Resume) {
        let root = git_root(&std::env::current_dir()?)?;
        let p = paths(&Path::new(&root).join(BUS_DIR_NAME));
        anyhow::ensure!(p.db.is_file() && p.run.join("goal.md").is_file(),
            "No previous run found. Start one with agent-bus run \"<goal>\" or --spec FILE before using --resume.");
        let db = open_db(p.db.parent().unwrap())?;
        resume_goal(&db, &p)?;
        restore_session_args(&db, &mut args, &|env| std::env::var_os(env).is_some())?;
    }
    up::start_session(&args, Some(config))
}

/// Preserve the session's verification gate and settings unless explicitly overridden.
/// A database without a key restores nothing, so an old session resolves as a new one
/// (for `lead_kind`: environment > file > claude, which old sessions always were).
fn restore_session_args(
    db: &Db,
    args: &mut Vec<String>,
    env_set: &dyn Fn(&str) -> bool,
) -> anyhow::Result<()> {
    for (option, key, env) in [
        ("--max-workers", "max_workers", ""),
        ("--max-rounds", "max_rounds", ""),
        ("--session", "session", ""),
        ("--check", "check_cmd", "AGENT_BUS_CHECK_CMD"),
        ("--layout", "layout", "AGENT_BUS_LAYOUT"),
        (
            "--task-budget-min",
            "task_budget_min",
            "AGENT_BUS_TASK_BUDGET_MIN",
        ),
        ("--lead", "lead_kind", "AGENT_BUS_LEAD"),
    ] {
        if !args.iter().any(|arg| arg == option) && (env.is_empty() || !env_set(env)) {
            if let Some(value) = get_meta(db, key)? {
                args.extend([option.into(), value]);
            }
        }
    }
    if get_meta(db, "permission_mode")?.as_deref() == Some("safe") {
        args.push("--safe".into());
    }
    Ok(())
}

fn branch_name(started: &str) -> String {
    format!(
        "agent-bus/run-{}",
        started.replace(['-', ':'], "").replace(' ', "-")
    )
}

fn resume_goal(db: &Db, p: &Paths) -> anyhow::Result<String> {
    let goal = get_meta(db, "run_goal")?.filter(|s| !s.trim().is_empty());
    anyhow::ensure!(goal.is_some() && p.run.join("goal.md").is_file(),
        "No previous run found. Start one with agent-bus run \"<goal>\" or --spec FILE before using --resume.");
    Ok(goal.unwrap())
}

fn start_prompt(goal: &str, resume: bool) -> String {
    format!("{} the unattended run. Read .agent-bus/run/goal.md and .agent-bus/run/progress.md if it exists, then call list_status and continue toward this goal:\n\n{goal}\n\nKeep going until the goal is verified and all tasks are merged, or call finish_run when a stop condition is met.", if resume { "Resume" } else { "Start" })
}

impl RunConfig {
    /// Check the saved session too: --session must not bypass a running run.
    pub(super) fn attach_existing(
        &self,
        db: &Db,
        p: &Paths,
        args: &[String],
        tmux_bin: &str,
    ) -> anyhow::Result<bool> {
        let goal = if matches!(self, Self::Resume) {
            Some(resume_goal(db, p)?)
        } else {
            None
        };
        let Some(session) = get_meta(db, "session")? else {
            return Ok(false);
        };
        let socket = get_meta(db, "tmux_socket")?;
        let bin = get_meta(db, "tmux_bin")?.unwrap_or_else(|| tmux_bin.into());
        if !Tmux::new(socket.clone(), bin.clone()).has_session(&session) {
            return Ok(false);
        }
        let Some(goal) = goal else {
            anyhow::bail!("A session for this repository is already running. Use agent-bus down or agent-bus run --resume.");
        };
        fs::write(
            p.run.join("start-prompt.txt"),
            start_prompt(&goal, matches!(self, Self::Resume)),
        )?;
        set_meta(db, "run_status", "running")?;
        println!("Session '{session}' is already running; attaching.");
        if !super::args::flag(args, "--no-attach") {
            up::attach(&bin, socket.as_deref(), &session);
        }
        Ok(true)
    }

    pub(super) fn prepare(
        &self,
        db: &Db,
        root: &Path,
        p: &Paths,
        base: &str,
    ) -> anyhow::Result<(String, RunPromptOpts)> {
        let (goal, branch, pr) = match self {
            Self::New {
                goal,
                budget_min,
                pr,
            } => {
                let started: String = db.query_row("SELECT datetime('now')", [], |r| r.get(0))?;
                let branch = if *pr {
                    anyhow::ensure!(
                        uncommitted(root)?.is_empty(),
                        "--pr requires a clean working tree. Commit or stash changes first."
                    );
                    let branch = branch_name(&started);
                    must(
                        "git",
                        &["checkout", "-b", &branch],
                        &RunOptions {
                            cwd: Some(root),
                            ..Default::default()
                        },
                    )?;
                    branch
                } else {
                    base.into()
                };
                for (key, value) in [
                    ("run_goal", goal.clone()),
                    ("run_started_at", started),
                    ("run_budget_min", budget_min.to_string()),
                    ("run_mode", if *pr { "pr" } else { "merge" }.into()),
                    ("run_base_branch", base.into()),
                ] {
                    set_meta(db, key, &value)?;
                }
                fs::write(p.run.join("goal.md"), goal)?;
                (goal.clone(), branch, *pr)
            }
            Self::Resume => {
                let goal = resume_goal(db, p)?;
                let branch = get_meta(db, "main_branch")?
                    .ok_or_else(|| anyhow::anyhow!("Previous run has no main branch."))?;
                anyhow::ensure!(
                    current_branch(root).as_deref() == Some(&branch),
                    "Resume on the run branch '{branch}' first."
                );
                let pr = get_meta(db, "run_mode")?.as_deref() == Some("pr");
                (goal, branch, pr)
            }
        };
        fs::write(
            p.run.join("start-prompt.txt"),
            start_prompt(&goal, matches!(self, Self::Resume)),
        )?;
        set_meta(db, "run_status", "running")?;
        Ok((branch, RunPromptOpts { pr }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|v| (*v).into()).collect()
    }

    #[test]
    fn run_budget_precedence_includes_project_file_and_keeps_resume() {
        for (cli, env, file, expected) in [
            (Some("12"), Some("invalid"), Some(34), 12),
            (None, Some("23"), Some(34), 23),
            (None, None, Some(34), 34),
            (None, None, Some(0), 0),
            (None, None, None, 240),
        ] {
            let mut values = args(&["goal"]);
            if let Some(cli) = cli {
                values.extend(args(&["--run-budget-min", cli]));
            }
            let (_, config) = parse(&values, env, || Ok(file)).unwrap();
            assert!(matches!(config, RunConfig::New { budget_min, .. } if budget_min == expected));
        }
        assert!(matches!(
            parse(&args(&["--resume"]), Some("invalid"), || panic!(
                "Resume must not read file settings"
            ))
            .unwrap()
            .1,
            RunConfig::Resume
        ));
    }

    #[test]
    fn usage_and_explicit_budgets_do_not_load_project_settings() {
        let no_file =
            || -> anyhow::Result<Option<u64>> { panic!("Project settings must not be read") };
        let error = parse(&[], None, no_file).err().unwrap().to_string();
        assert!(error.starts_with("Pass a goal or --spec FILE"));
        assert!(parse(&args(&["goal", "--run-budget-min", "1"]), None, no_file).is_ok());
        assert!(parse(&args(&["goal"]), Some("2"), no_file).is_ok());
        assert!(parse(&args(&["goal"]), Some("invalid"), no_file).is_err());
    }

    #[test]
    fn goals_specs_and_up_options() {
        let values = args(&[
            "--safe",
            "ship it",
            "--max-workers",
            "2",
            "--max-rounds",
            "4",
            "--check",
            "cargo test",
            "--layout",
            "split",
            "--session",
            "team",
            "--no-attach",
            "--task-budget-min",
            "0",
            "--pr",
            "--run-budget-min",
            "12",
        ]);
        let (up, run) = parse(&values, Some("invalid"), || Ok(None)).unwrap();
        assert_eq!(
            up,
            args(&[
                "--safe",
                "--max-workers",
                "2",
                "--max-rounds",
                "4",
                "--check",
                "cargo test",
                "--layout",
                "split",
                "--session",
                "team",
                "--no-attach",
                "--task-budget-min",
                "0"
            ])
        );
        assert!(
            matches!(run, RunConfig::New { goal, budget_min: 12, pr: true } if goal == "ship it")
        );
        let file = tempfile::NamedTempFile::new().unwrap();
        fs::write(file.path(), "Goal\nwith details\n").unwrap();
        let (_, run) = parse(
            &args(&["--spec", file.path().to_str().unwrap()]),
            None,
            || Ok(None),
        )
        .unwrap();
        assert!(
            matches!(run, RunConfig::New { goal, budget_min: 240, pr: false } if goal == "Goal\nwith details\n")
        );
        fs::write(file.path(), " \n").unwrap();
        assert!(parse(
            &args(&["--spec", file.path().to_str().unwrap()]),
            None,
            || Ok(None)
        )
        .is_err());
        for values in [
            vec![],
            vec![""],
            vec!["one", "two"],
            vec!["goal", "--spec", "file"],
            vec!["--spec"],
            vec!["--spec", "/nonexistent/goal.md"],
            vec!["--unknown"],
            vec!["goal", "--max-workers"],
        ] {
            assert!(
                parse(&args(&values), None, || Ok(None)).is_err(),
                "{values:?}"
            );
        }
        assert!(
            matches!(parse(&args(&["--", "--literal goal"]), None, || Ok(None)).unwrap().1, RunConfig::New { goal, .. } if goal == "--literal goal")
        );
        assert!(matches!(
            parse(&args(&["--resume", "--no-attach"]), Some("invalid"), || Ok(
                None
            ))
            .unwrap()
            .1,
            RunConfig::Resume
        ));
        assert_eq!(
            parse(&args(&["goal", "--check", ""]), None, || Ok(None))
                .unwrap()
                .0,
            args(&["--check", ""])
        );
        for values in [
            vec!["--resume", "goal"],
            vec!["--resume", "--pr"],
            vec!["--resume", "--spec", "file"],
            vec!["--resume", "--run-budget-min", "2"],
        ] {
            assert!(parse(&args(&values), None, || Ok(None)).is_err());
        }
    }

    #[test]
    fn run_passes_lead_through_and_resume_restores_it_unless_overridden() {
        let (up, run) = parse(&args(&["--lead", "gemini", "goal"]), None, || Ok(None)).unwrap();
        assert_eq!(up, args(&["--lead", "gemini"]));
        assert!(matches!(run, RunConfig::New { goal, .. } if goal == "goal"));
        let (up, run) = parse(&args(&["--resume", "--lead", "codex"]), None, || Ok(None)).unwrap();
        assert_eq!(up, args(&["--lead", "codex"]));
        assert!(matches!(run, RunConfig::Resume));
        assert!(parse(&args(&["goal", "--lead"]), None, || Ok(None)).is_err());

        let dir = tempfile::tempdir().unwrap();
        let db = open_db(dir.path()).unwrap();
        let restored = |given: &[&str], env: bool| {
            let mut values = args(given);
            restore_session_args(&db, &mut values, &|key| env && key == "AGENT_BUS_LEAD").unwrap();
            values
        };
        // An old database without lead_kind restores nothing: up resolves env > file > claude.
        assert!(restored(&[], false).is_empty());
        set_meta(&db, "lead_kind", "gemini").unwrap();
        assert_eq!(restored(&[], false), args(&["--lead", "gemini"]));
        assert_eq!(
            restored(&["--lead", "codex"], false),
            args(&["--lead", "codex"])
        );
        assert!(restored(&[], true).is_empty());
        set_meta(&db, "layout", "split").unwrap();
        set_meta(&db, "permission_mode", "safe").unwrap();
        assert_eq!(
            restored(&[], false),
            args(&["--layout", "split", "--lead", "gemini", "--safe"])
        );
    }

    #[test]
    fn run_budgets_follow_task_budget_number_rules() {
        assert_eq!(run_budget(None).unwrap(), 240);
        for raw in ["0", "0.0", "0e0", " 0 ", "0x0", "0b0", "0o0"] {
            assert_eq!(run_budget(Some(raw)).unwrap(), 0);
        }
        for raw in ["2", "2.0", "2e0", " 2 ", "0x2", "0b10", "0o2", "+2"] {
            assert_eq!(run_budget(Some(raw)).unwrap(), 2);
        }
        for raw in ["", " ", "-1", "1.5", "NaN", "Infinity", "2x"] {
            assert!(run_budget(Some(raw)).is_err());
        }
        assert!(
            parse(&args(&["goal", "--run-budget-min"]), Some("20"), || Ok(
                None
            ))
            .is_err()
        );
        assert!(matches!(
            parse(&args(&["goal"]), Some("0"), || Ok(None)).unwrap().1,
            RunConfig::New { budget_min: 0, .. }
        ));
    }

    #[test]
    fn utc_branch_names_and_run_state_survive_resume() {
        assert_eq!(
            branch_name("2026-12-10 01:02:03"),
            "agent-bus/run-20261210-010203"
        );
        let repo = tempfile::tempdir().unwrap();
        let root = repo.path();
        let opts = RunOptions {
            cwd: Some(root),
            ..Default::default()
        };
        must("git", &["init", "-q", "-b", "main"], &opts).unwrap();
        must(
            "git",
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "commit",
                "--allow-empty",
                "-qm",
                "base",
            ],
            &opts,
        )
        .unwrap();
        crate::infra::git::exclude_locally(root, ".agent-bus/").unwrap();
        let p = paths(&root.join(BUS_DIR_NAME));
        fs::create_dir_all(&p.run).unwrap();
        let db = open_db(p.db.parent().unwrap()).unwrap();
        assert!(RunConfig::Resume
            .prepare(&db, root, &p, "main")
            .unwrap_err()
            .to_string()
            .contains("No previous run"));
        fs::write(root.join("dirty"), "not committed").unwrap();
        let config = RunConfig::New {
            goal: "Make it work".into(),
            budget_min: 17,
            pr: true,
        };
        assert!(config
            .prepare(&db, root, &p, "main")
            .unwrap_err()
            .to_string()
            .contains("clean working tree"));
        assert_eq!(current_branch(root).as_deref(), Some("main"));
        assert!(get_meta(&db, "run_goal").unwrap().is_none());
        fs::remove_file(root.join("dirty")).unwrap();
        let (branch, prompt) = config.prepare(&db, root, &p, "main").unwrap();
        assert!(prompt.pr);
        assert!(branch.starts_with("agent-bus/run-"));
        assert_eq!(current_branch(root).as_deref(), Some(branch.as_str()));
        let started = get_meta(&db, "run_started_at").unwrap().unwrap();
        assert_eq!(branch, branch_name(&started));
        for (key, value) in [
            ("run_goal", "Make it work"),
            ("run_status", "running"),
            ("run_budget_min", "17"),
            ("run_mode", "pr"),
            ("run_base_branch", "main"),
        ] {
            assert_eq!(get_meta(&db, key).unwrap().as_deref(), Some(value));
        }
        assert_eq!(
            fs::read_to_string(p.run.join("goal.md")).unwrap(),
            "Make it work"
        );
        set_meta(&db, "main_branch", &branch).unwrap();
        set_meta(&db, "run_status", "needs_human").unwrap();
        let resumed = RunConfig::Resume.prepare(&db, root, &p, &branch).unwrap();
        assert_eq!(resumed.0, branch);
        assert!(resumed.1.pr);
        assert_eq!(
            get_meta(&db, "run_started_at").unwrap().as_deref(),
            Some(started.as_str())
        );
        assert_eq!(
            get_meta(&db, "run_budget_min").unwrap().as_deref(),
            Some("17")
        );
        let prompt = fs::read_to_string(p.run.join("start-prompt.txt")).unwrap();
        assert!(prompt.starts_with("Resume"));
        assert!(prompt.contains("progress.md") && prompt.contains("list_status"));
        assert!(!p.run.join("progress.md").exists() && !p.run.join("report.md").exists());
        let (branch, prompt) = RunConfig::New {
            goal: "Next goal".into(),
            budget_min: 0,
            pr: false,
        }
        .prepare(&db, root, &p, &branch)
        .unwrap();
        assert_eq!(current_branch(root).as_deref(), Some(branch.as_str()));
        assert!(!prompt.pr);
        assert_eq!(get_meta(&db, "run_mode").unwrap().as_deref(), Some("merge"));
        assert_eq!(
            get_meta(&db, "run_base_branch").unwrap().as_deref(),
            Some(branch.as_str())
        );
    }
}
