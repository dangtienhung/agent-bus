use crate::core::{
    context::{ctx, paths, Ctx},
    db::{
        self, Agent, AgentStatus, NewMessage, TaskStatus, TaskUpdate, OPEN_TASK_STATUSES,
        WORKING_TASK_STATUSES,
    },
    delivery::LEAD,
};
use crate::infra::{git, shell::shq, tmux::Tmux};
use rusqlite::{params, Transaction, TransactionBehavior};
use std::{
    collections::HashMap,
    fs,
    hash::{Hash, Hasher},
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::Path,
    sync::{Mutex, OnceLock, PoisonError},
    time::{Duration, Instant},
};

use super::adapters::{self, worktree, AgentKind};
#[cfg(test)]
use super::adapters::{codex_overrides, worker_script};
#[cfg(test)]
use crate::prompts::worker::worker_start_prompt;

pub fn worker_number(name: &str) -> u64 {
    name.rsplit_once('-')
        .and_then(|(_, n)| n.parse().ok())
        .unwrap_or(u64::MAX)
}
pub const DEFAULT_TASK_BUDGET_MIN: i64 = 60;
pub fn branch_for(name: &str) -> String {
    format!("agent/{name}")
}

pub struct Reuse {
    pub ok: bool,
    pub why: Option<String>,
}

pub fn active_workers() -> anyhow::Result<Vec<Agent>> {
    let c = ctx()?;
    let db = c.db();
    let mut workers = Vec::new();
    for agent in db::list_agents(&db)? {
        if agent.role != "worker" || agent.status == AgentStatus::Stopped {
            continue;
        }
        if agent.pane_id.as_ref().is_some_and(|pane| !pane.is_empty())
            && !c.tmux.pane_alive(agent.pane_id.as_deref())
        {
            db::set_agent_status(&db, &agent.name, AgentStatus::Stopped)?;
            continue;
        }
        workers.push(agent);
    }
    Ok(workers)
}

fn next_name(c: &Ctx, kind: &AgentKind) -> anyhow::Result<String> {
    for n in 1_u64.. {
        let name = format!("{}-{n}", kind.as_str());
        let dir = paths(&c.dir).worktrees.join(&name);
        let registered = db::get_agent(&c.db(), &name)?.is_some();
        if !registered && !git::branch_exists(&c.root, &branch_for(&name)) && !dir.exists() {
            return Ok(name);
        }
    }
    unreachable!("worker names exhausted")
}

pub fn select_worker(
    kind: &AgentKind,
    requested_kind: Option<&AgentKind>,
    worker: Option<&String>,
    excluded: Option<&str>,
) -> anyhow::Result<(String, String, &'static str)> {
    let c = ctx()?;
    let selected = if let Some(worker) = worker.filter(|s| !s.is_empty()) {
        let agent = db::get_agent(&c.db(), worker)?
            .ok_or_else(|| anyhow::anyhow!("No worker named '{worker}'."))?;
        anyhow::ensure!(
            requested_kind.is_none_or(|kind| kind.matches(&agent)),
            "Worker {worker} is not a {} worker.",
            kind.as_str()
        );
        anyhow::ensure!(
            Some(agent.name.as_str()) != excluded,
            "The implementing worker {worker} cannot review its own task."
        );
        if AgentKind::parse(agent.kind.as_deref().unwrap_or("codex")).is_err() {
            adapters::generic_agent(&c.db(), &agent)?;
        }
        if revivable(&agent) {
            anyhow::ensure!(
                active_workers()?.len() < c.max_workers as usize,
                "All {} workers are busy. Wait (wait_for_tasks) or stop a worker.",
                c.max_workers
            );
            let base = revive_worktree(c, &agent)?;
            return Ok((agent.name, base, " (restarted worker)"));
        }
        let reuse = reusable(&agent);
        if !reuse.ok {
            anyhow::bail!(
                "Cannot assign to {worker}: {}.",
                reuse.why.as_deref().unwrap_or("undefined")
            );
        }
        let base = refresh_worktree(&agent)?;
        (agent.name, base, "")
    } else if let Some(idle) = active_workers()?
        .into_iter()
        .find(|a| Some(a.name.as_str()) != excluded && kind.matches(a) && reusable(a).ok)
    {
        let base = refresh_worktree(&idle)?;
        (idle.name, base, "")
    } else {
        let workers = active_workers()?;
        if workers.len() >= c.max_workers as usize {
            let idle = workers
                .iter()
                .filter(|a| !kind.matches(a) && reusable(a).ok)
                .collect::<Vec<_>>();
            if let Some(other) = idle.first() {
                let other_kind = other.kind.as_deref().unwrap_or("codex");
                let names = idle
                    .iter()
                    .map(|a| a.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                anyhow::bail!(
                                "All {} worker slots are used (idle {other_kind} workers: {names}). Stop one with stop_worker to start a {} worker, or delegate with agent \"{other_kind}\".",
                                c.max_workers, kind.as_str()
                            );
            }
            anyhow::bail!(
                "All {} workers are busy. Wait (wait_for_tasks) or stop a worker.",
                c.max_workers
            );
        }
        let mut stopped = db::list_agents(&c.db())?;
        stopped.sort_by_key(|a| worker_number(&a.name));
        if let Some(agent) = stopped
            .into_iter()
            .find(|a| Some(a.name.as_str()) != excluded && kind.matches(a) && revivable(a))
        {
            let base = revive_worktree(c, &agent)?;
            (agent.name, base, " (restarted worker)")
        } else {
            let (agent, base) = prepare_worker(kind)?;
            (agent.name, base, " (new worker)")
        }
    };
    Ok(selected)
}

pub fn prepare_worker(kind: &AgentKind) -> anyhow::Result<(Agent, String)> {
    prepare_worker_at(ctx()?, kind)
}

fn prepare_worker_at(c: &Ctx, kind: &AgentKind) -> anyhow::Result<(Agent, String)> {
    let name = next_name(c, kind)?;
    let branch = branch_for(&name);
    let dir = paths(&c.dir).worktrees.join(&name);
    let base = git::head(&c.root)?;
    fs::create_dir_all(paths(&c.dir).worktrees)?;
    git::add_worktree(&c.root, &dir, &branch, &base)?;
    let db = c.db();
    db.execute("INSERT INTO agents(name, role, worktree, branch, status, kind) VALUES(?, 'worker', ?, ?, 'busy', ?)", params![name, dir.to_string_lossy(), branch, kind.as_str()])?;
    let agent =
        db::get_agent(&db, &name)?.ok_or_else(|| anyhow::anyhow!("No worker named '{name}'."))?;
    Ok((agent, base))
}

pub fn launch_worker(agent: &Agent) -> anyhow::Result<String> {
    let c = ctx()?;
    let (script, target, layout, session) = {
        let db = c.db();
        let cli = db::require_meta(&db, "cli")?;
        let path_env = db::get_meta(&db, "path_env")?
            .unwrap_or_else(|| std::env::var("PATH").unwrap_or_default());
        (
            adapters::launch_files(&db, agent, &c.dir, &cli, &path_env)?,
            db::get_meta(&db, "lead_pane")?,
            db::get_meta(&db, "layout")?.unwrap_or_else(|| "split".into()),
            db::get_meta(&db, "session")?,
        )
    };
    fs::create_dir_all(paths(&c.dir).run)?;
    let file = paths(&c.dir).run.join(format!("{}.sh", agent.name));
    fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o755)
        .open(&file)?
        .write_all(script.as_bytes())?;
    // Fractional UTC timestamps distinguish launches within the same second.
    c.db().execute(
        "UPDATE agents SET status = 'busy', launched_at = strftime('%Y-%m-%d %H:%M:%f','now'), updated_at = datetime('now') WHERE name = ?",
        [&agent.name],
    )?;
    let command = format!("bash {}", shq(&file.to_string_lossy()));
    let launched = (|| {
        if let Some(pane) = agent
            .pane_id
            .as_deref()
            .filter(|pane| Some(*pane) != target.as_deref())
            .filter(|pane| c.tmux.pane_owned_by(pane, &agent.name))
        {
            c.tmux.respawn(pane, worktree(agent)?, &command)?;
            return Ok(pane.to_owned());
        }
        if layout == "background" {
            let session = session.as_deref().ok_or_else(|| {
                anyhow::anyhow!("Missing meta.session. Start agents through `agent-bus up`.")
            })?;
            return c
                .tmux
                .spawn_in_window(session, "workers", worktree(agent)?, &command);
        }
        let target = target
            .filter(|s| !s.is_empty())
            .filter(|pane| c.tmux.pane_alive(Some(pane)))
            .ok_or_else(|| {
                anyhow::anyhow!("Cannot find the lead's pane. Start agents through `agent-bus up`.")
            })?;
        c.tmux.split(&target, worktree(agent)?, &command)
    })();
    let pane = match launched {
        Ok(pane) => pane,
        Err(error) => {
            db::set_agent_status(&c.db(), &agent.name, AgentStatus::Stopped)?;
            return Err(error);
        }
    };
    c.tmux.label(&pane, &agent.name);
    c.db().execute(
        "UPDATE agents SET pane_id = ?, updated_at = datetime('now') WHERE name = ?",
        params![pane, agent.name],
    )?;
    Ok(pane)
}

pub fn restart_worker(name: &str, codex_args: Option<&str>) -> anyhow::Result<String> {
    let c = ctx()?;
    let agent = db::get_agent(&c.db(), name)?
        .filter(|a| a.role == "worker")
        .ok_or_else(|| anyhow::anyhow!("No worker named '{name}'."))?;
    anyhow::ensure!(
        worktree(&agent)?.is_dir(),
        "Worker '{name}' worktree is missing."
    );
    let task = {
        let db = c.db();
        if let Some(args) = codex_args {
            db::set_meta(&db, "codex_args", args)?;
        }
        let task = agent
            .current_task
            .map(|id| db::get_task(&db, id))
            .transpose()?
            .flatten()
            .filter(|t| OPEN_TASK_STATUSES.contains(&t.status));
        if let Some(t) = &task {
            db::update_task(
                &db,
                t.id,
                &TaskUpdate {
                    stall_nudges: Some(0),
                    ..Default::default()
                },
            )?;
        }
        task
    };
    let pane = launch_worker(&agent)?;
    Ok(format!(
        "Restarted {name} in pane {pane} (same worktree, branch {}). {}{}",
        agent.branch.as_deref().unwrap_or_default(),
        task.map(|t| format!("It will pick up task #{}.", t.id))
            .unwrap_or_else(|| "It has no task.".into()),
        if codex_args.is_some() && !AgentKind::Codex.matches(&agent) {
            " (codex_args applies to codex workers only)"
        } else {
            ""
        }
    ))
}

/// Check all tasks, including ownership left over from older sessions.
fn holds_open_task(db: &db::Db, a: &Agent) -> anyhow::Result<bool> {
    Ok(db::list_tasks(
        db,
        &db::TaskQuery {
            statuses: OPEN_TASK_STATUSES,
            ..Default::default()
        },
    )?
    .iter()
    .any(|task| task.worker == a.name || a.current_task == Some(task.id)))
}

fn revivable_at(c: &Ctx, a: &Agent) -> anyhow::Result<bool> {
    if a.role != "worker" || a.status != AgentStatus::Stopped || holds_open_task(&c.db(), a)? {
        return Ok(false);
    }
    let dir = worktree(a)?;
    let branch = a.branch.as_deref().unwrap_or_default();
    if !dir.try_exists()? && !git::branch_exists(&c.root, branch) {
        return Ok(dir == paths(&c.dir).worktrees.join(&a.name) && branch == branch_for(&a.name));
    }
    require_worker_branch(a)?;
    Ok(git::is_clean(dir)? && git::is_merged_into_head(&c.root, branch))
}

/// Stopped workers may be refreshed or recreated only when no work would be lost.
pub fn revivable(a: &Agent) -> bool {
    let check = || -> anyhow::Result<bool> {
        if a.role != "worker" || a.status != AgentStatus::Stopped {
            return Ok(false);
        }
        if worktree(a)?.is_dir() {
            require_worker_branch(a)?;
        }
        revivable_at(ctx()?, a)
    };
    check().unwrap_or(false)
}

fn revive_worktree(c: &Ctx, a: &Agent) -> anyhow::Result<String> {
    anyhow::ensure!(
        revivable_at(c, a)?,
        "Worker {} cannot be revived safely.",
        a.name
    );
    let base = git::head(&c.root)?;
    let dir = worktree(a)?;
    if dir.try_exists()? {
        git::reset_to(dir, &base)?;
    } else {
        fs::create_dir_all(paths(&c.dir).worktrees)?;
        git::add_worktree(&c.root, dir, &branch_for(&a.name), &base)?;
        c.db().execute("UPDATE agents SET worktree = ?, branch = ?, pane_id = NULL, current_task = NULL, updated_at = datetime('now') WHERE name = ?",
            params![dir.to_string_lossy(), branch_for(&a.name), a.name])?;
    }
    Ok(base)
}

/// Keep useful final lines without blank terminal padding or oversized output.
fn pane_tail(captured: &str) -> String {
    let lines: Vec<_> = captured.trim_end().lines().rev().take(15).collect();
    let tail = lines.into_iter().rev().collect::<Vec<_>>().join("\n");
    tail.chars()
        .rev()
        .take(1500)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect()
}

pub fn report_worker_not_started(task: &db::Task) -> anyhow::Result<bool> {
    let c = ctx()?;
    let db = c.db();
    let Some(age) = db::startup_stall_age(&db, task.id)? else {
        return Ok(false);
    };
    let Some(agent) = db::get_agent(&db, &task.worker)? else {
        return Ok(false);
    };
    if !c.tmux.pane_alive(agent.pane_id.as_deref())
        || db::has_message_since(
            &db,
            LEAD,
            "worker_not_started",
            task.id,
            agent.launched_at.as_deref(),
        )?
    {
        return Ok(false);
    }
    let tail = agent
        .pane_id
        .as_deref()
        .and_then(|pane| c.tmux.capture(pane, 40).ok())
        .map(|text| pane_tail(&text))
        .unwrap_or_else(|| "(pane could not be read)".into());
    db::post_message(&db, &NewMessage {
        from: &agent.name, to: LEAD, kind: "worker_not_started", task_id: Some(task.id),
        body: &format!("{} has not picked up task #{} after {age}s. It may be waiting at a login, trust or update prompt. Last lines of its pane:\n{tail}\nFix it in the pane, or fix the config and call restart_worker (codex_args can be changed there).", agent.name, task.id),
    })?;
    Ok(true)
}

struct PaneWatch {
    digest: u64,
    since: Instant,
    reported: bool,
}

/// What each busy worker's pane last showed. Only this process (the lead's `wait_for_tasks`)
/// uses it, so it may live in memory: after a lead restart the clock simply starts again.
static PANE_WATCH: OnceLock<Mutex<HashMap<String, PaneWatch>>> = OnceLock::new();

/// How long the pane has shown the same content, the first time that reaches `threshold`.
/// New content starts the clock again, so each silence is reported once.
fn observe(
    watch: &mut HashMap<String, PaneWatch>,
    worker: &str,
    digest: u64,
    now: Instant,
    threshold: Duration,
) -> Option<Duration> {
    match watch.get_mut(worker) {
        Some(seen) if seen.digest == digest => {
            let silent = now.saturating_duration_since(seen.since);
            if seen.reported || silent < threshold {
                return None;
            }
            seen.reported = true;
            Some(silent)
        }
        _ => {
            watch.insert(
                worker.into(),
                PaneWatch {
                    digest,
                    since: now,
                    reported: false,
                },
            );
            None
        }
    }
}

fn generic_idle_after_sec(db: &db::Db, agent: &Agent) -> anyhow::Result<Option<u64>> {
    if agent.role != "worker" || AgentKind::parse(agent.kind.as_deref().unwrap_or("codex")).is_ok()
    {
        return Ok(None);
    }
    let definitions = adapters::generic_agents(db)?;
    let definition = agent.kind.as_ref().and_then(|kind| definitions.get(kind));
    Ok(definition
        .is_none_or(|d| d.turn_end == "idle")
        .then(|| definition.map_or(30, |d| d.idle_after_sec)))
}

/// Cancellation must reach an idle-mode worker even while its CLI is still running.
pub(crate) fn wake_idle_generic_worker(db: &db::Db, name: &str) -> anyhow::Result<()> {
    if let Some(agent) = db::get_agent(db, name)? {
        if agent.status == AgentStatus::Busy && generic_idle_after_sec(db, &agent)?.is_some() {
            db.execute("UPDATE agents SET status = 'idle', updated_at = datetime('now') WHERE name = ? AND status = 'busy'", [name])?;
        }
    }
    Ok(())
}

fn silence_policy(db: &db::Db, agent: &Agent) -> anyhow::Result<(u64, bool)> {
    if let Some(threshold) = generic_idle_after_sec(db, agent)? {
        return Ok((threshold, true));
    }
    let threshold = db::get_meta(db, "worker_silent_sec")?
        .map(|s| s.parse::<u64>())
        .transpose()?
        .unwrap_or(db::DEFAULT_WORKER_SILENT_SEC as u64);
    Ok((threshold, false))
}

fn idle_turn_end(db: &db::Db, agent: &str) -> anyhow::Result<()> {
    let tx = Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
    super::turns::turn_end(&tx, agent, None)?;
    tx.commit()?;
    Ok(())
}

/// A working built-in worker redraws its pane all the time (spinner, elapsed time). A worker
/// the bus still sees as busy whose pane has stopped changing has lost its turn without the
/// turn-end hook: interrupted, an API error, a usage limit, a prompt waiting for input. Busy
/// never expires by itself, so tell the lead once and mark the worker idle; the caller then
/// calls `deliver`, which types the notices that were held for the end of that turn.
/// Generic idle mode instead uses its configured threshold and the shared turn-end reminders.
pub fn report_worker_silent(task: &db::Task) -> anyhow::Result<bool> {
    let c = ctx()?;
    let db = c.db();
    let mut watch = PANE_WATCH
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let Some(agent) = db::get_agent(&db, &task.worker)? else {
        watch.remove(&task.worker);
        return Ok(false);
    };
    report_agent_silent(&db, &c.tmux, &mut watch, Instant::now(), &agent, Some(task))
}

/// Idle-mode workers also need turn-end detection after reporting or losing their task.
pub fn report_idle_generic_workers(tasks: &[db::Task]) -> anyhow::Result<Vec<String>> {
    let c = ctx()?;
    let db = c.db();
    let mut watch = PANE_WATCH
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    sweep_idle_generic_workers(&db, &c.tmux, &mut watch, Instant::now(), tasks)
}

fn sweep_idle_generic_workers(
    db: &db::Db,
    tmux: &Tmux,
    watch: &mut HashMap<String, PaneWatch>,
    now: Instant,
    tasks: &[db::Task],
) -> anyhow::Result<Vec<String>> {
    let mut idle = Vec::new();
    for agent in db::list_agents(db)? {
        if agent.role == "worker"
            && agent.status == AgentStatus::Busy
            && !tasks.iter().any(|task| {
                task.worker == agent.name && WORKING_TASK_STATUSES.contains(&task.status)
            })
            && report_agent_silent(db, tmux, watch, now, &agent, None)?
        {
            idle.push(agent.name);
        }
    }
    Ok(idle)
}

fn report_agent_silent(
    db: &db::Db,
    tmux: &Tmux,
    watch: &mut HashMap<String, PaneWatch>,
    now: Instant,
    agent: &Agent,
    task: Option<&db::Task>,
) -> anyhow::Result<bool> {
    let (threshold, generic_idle) = silence_policy(db, agent)?;
    if threshold == 0 || agent.status != AgentStatus::Busy || (!generic_idle && task.is_none()) {
        watch.remove(&agent.name);
        return Ok(false);
    }
    let captured = agent
        .pane_id
        .as_deref()
        .and_then(|pane| tmux.capture(pane, 40).ok());
    let Some(captured) = captured else {
        watch.remove(&agent.name);
        return Ok(false);
    };
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    captured.hash(&mut hasher);
    let silent = observe(
        watch,
        &agent.name,
        hasher.finish(),
        now,
        Duration::from_secs(threshold),
    );
    let Some(silent) = silent else {
        return Ok(false);
    };
    if generic_idle {
        idle_turn_end(db, &agent.name)?;
        return Ok(true);
    }
    let Some(task) = task else {
        return Ok(false);
    };
    let silent = match silent.as_secs() {
        seconds if seconds < 120 => format!("{seconds} s"),
        seconds => format!("{} min", seconds / 60),
    };
    let waiting = match db::undelivered(db, &agent.name)?.len() {
        0 => String::new(),
        n => format!(" and types the {n} notice(s) that were waiting for the end of its turn"),
    };
    db::post_message(db, &NewMessage {
        from: &agent.name, to: LEAD, kind: "worker_silent", task_id: Some(task.id),
        body: &format!("{} has been busy on task #{} for {silent} without any change in its pane. Its turn probably ended without telling the bus (interrupted, an API error, a usage limit, or a prompt waiting for input). Last lines of its pane:\n{}\nThe bus now treats it as idle{waiting}. If it does not continue, send_message to nudge it, or restart_worker to relaunch it on the same task.", agent.name, task.id, pane_tail(&captured)),
    })?;
    db::set_agent_status(db, &agent.name, AgentStatus::Idle)?;
    Ok(true)
}

pub fn report_task_over_budget(task: &db::Task) -> anyhow::Result<bool> {
    report_task_over_budget_in_db(&ctx()?.db(), task)
}

fn report_task_over_budget_in_db(db: &db::Db, task: &db::Task) -> anyhow::Result<bool> {
    if !WORKING_TASK_STATUSES.contains(&task.status) {
        return Ok(false);
    }
    let budget = db::get_meta(db, "task_budget_min")?
        .map(|s| s.parse::<i64>())
        .transpose()?
        .unwrap_or(DEFAULT_TASK_BUDGET_MIN);
    if budget == 0 {
        return Ok(false);
    }
    let age: Option<i64> = db.query_row(
        "SELECT strftime('%s','now') - strftime('%s', ?)",
        [&task.created_at],
        |row| row.get(0),
    )?;
    let Some(age) = age.filter(|age| *age > budget.saturating_mul(60)) else {
        return Ok(false);
    };
    let transaction = Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
    if db::has_message(&transaction, LEAD, "task_over_budget", task.id)? {
        return Ok(false);
    }
    db::post_message(&transaction, &NewMessage {
        from: &task.worker, to: LEAD, kind: "task_over_budget", task_id: Some(task.id),
        body: &format!("Task #{} ({}) has been open for {} min, over the {budget} min budget (review round {}). Check it with peek_worker; amend_task to narrow it, or cancel_task.", task.id, task.worker, age / 60, task.review_round),
    })?;
    transaction.commit()?;
    Ok(true)
}

pub fn reusable(a: &Agent) -> Reuse {
    let check = || -> anyhow::Result<Option<String>> {
        if a.role != "worker" {
            return Ok(Some("not a worker".into()));
        }
        require_worker_branch(a)?;
        let c = ctx()?;
        if a.status == AgentStatus::Stopped || !c.tmux.pane_alive(a.pane_id.as_deref()) {
            return Ok(Some("it has stopped".into()));
        }
        if let Some(id) = a.current_task.filter(|id| *id != 0) {
            return Ok(Some(format!("it still holds task #{id}")));
        }
        if !git::is_clean(worktree(a)?)? {
            return Ok(Some("its worktree has uncommitted changes".into()));
        }
        let branch = a.branch.as_deref().unwrap_or_default();
        if !git::is_merged_into_head(&c.root, branch) {
            return Ok(Some(format!(
                "branch {branch} has commits not merged into {}",
                c.main_branch
            )));
        }
        Ok(None)
    };
    match check() {
        Ok(why) => Reuse {
            ok: why.is_none(),
            why,
        },
        Err(error) => Reuse {
            ok: false,
            why: Some(error.to_string()),
        },
    }
}

fn require_worker_branch(a: &Agent) -> anyhow::Result<()> {
    let branch = a
        .branch
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("Worker {} has no branch.", a.name))?;
    anyhow::ensure!(
        git::current_branch(worktree(a)?).as_deref() == Some(branch),
        "its worktree is not on branch {branch}"
    );
    Ok(())
}

pub fn refresh_worktree(a: &Agent) -> anyhow::Result<String> {
    require_worker_branch(a)?;
    let c = ctx()?;
    let base = git::head(&c.root)?;
    git::reset_to(worktree(a)?, &base)?;
    Ok(base)
}

pub fn prepare_review_worktree(agent: &Agent, commit: &str) -> anyhow::Result<()> {
    git::checkout(worktree(agent)?, commit, true)
}

pub fn restore_review_worktree(agent: &Agent, commit: &str) -> anyhow::Result<()> {
    restore_review_worktree_at(agent, commit, &ctx()?.root)
}

pub(crate) fn restore_review_worktree_at(
    agent: &Agent,
    commit: &str,
    root: &Path,
) -> anyhow::Result<()> {
    let branch = agent
        .branch
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("Worker {} has no branch.", agent.name))?;
    git::discard_review_changes(worktree(agent)?, commit)?;
    git::checkout(worktree(agent)?, branch, false)?;
    git::reset_to(worktree(agent)?, &git::head(root)?)?;
    Ok(())
}

/// Refuse and discard edits before accepting a read-only plan or review result.
pub fn review_is_unchanged(agent: &Agent, task: &db::Task) -> anyhow::Result<bool> {
    let (label, snapshot) = if task.kind.as_deref() == Some("plan") {
        ("Plan", "plan")
    } else {
        ("Review", "review")
    };
    anyhow::ensure!(git::current_branch(worktree(agent)?).is_none(),
        "{label} not reported: the worktree must be detached at its {snapshot} snapshot; no branch was reset.");
    if Some(git::snapshot_tree(worktree(agent)?)?.as_str()) == task.reviewed_tree.as_deref() {
        return Ok(true);
    }
    git::discard_review_changes(worktree(agent)?, &task.base_commit)?;
    Ok(false)
}

pub fn report_worker_stopped(name: &str) -> anyhow::Result<bool> {
    let c = ctx()?;
    let db = c.db();
    let Some(agent) = db::get_agent(&db, name)? else {
        return Ok(false);
    };
    let Some(id) = agent.current_task.filter(|id| *id != 0) else {
        return Ok(false);
    };
    let Some(task) = db::get_task(&db, id)? else {
        return Ok(false);
    };
    if !WORKING_TASK_STATUSES.contains(&task.status)
        || db::has_message_since(
            &db,
            LEAD,
            "worker_stopped",
            task.id,
            agent.launched_at.as_deref(),
        )?
    {
        return Ok(false);
    }
    db::post_message(&db, &NewMessage {
        from: name, to: LEAD, kind: "worker_stopped", task_id: Some(task.id),
        body: &format!("{name} stopped while task #{} was {}. Check its pane (peek_worker), fix the cause, then restart_worker to relaunch it on the same task; or cancel_task and delegate again.", task.id, task.status.as_str()),
    })?;
    Ok(true)
}

pub fn stop_worker(name: &str, remove_wt: bool) -> anyhow::Result<String> {
    stop_worker_at(ctx()?, name, remove_wt, false, git::remove_worktree)
}

/// Cleanup errors are notes: approval has already succeeded.
pub fn approval_cleanup_note(task: &db::Task, merged: bool) -> String {
    let cleanup = || -> anyhow::Result<String> {
        let c = ctx()?;
        if !merged || db::get_meta(&c.db(), "keep_worktrees")?.as_deref() == Some("true") {
            return Ok(String::new());
        }
        let reviewers = {
            let db = c.db();
            let reviews = db::task_reviews(&db, task.id)?;
            let all = db::list_tasks(&db, &db::TaskQuery::default())?;
            db::list_agents(&db)?
                .into_iter()
                .filter(|a| {
                    a.role == "worker"
                        && a.status == AgentStatus::Idle
                        && all
                            .iter()
                            .filter(|t| t.worker == a.name)
                            .max_by_key(|t| t.id)
                            .is_some_and(|last| reviews.iter().any(|r| r.id == last.id))
                })
                .map(|a| a.name)
                .collect::<Vec<_>>()
        };
        let mut notes = String::new();
        for name in std::iter::once(task.worker.clone()).chain(reviewers) {
            let note = match cleanup_worker(&name, merged) {
                Ok(note) => note,
                Err(error) => format!("Could not clean up worker {name}: {error}."),
            };
            notes.push_str(&format!("\n{note}"));
        }
        Ok(notes)
    };
    cleanup().unwrap_or_else(|error| {
        format!("\nApproval succeeded, but worker cleanup failed: {error}.")
    })
}

/// Automatic cleanup is deliberately stricter than the explicit force-removal tool.
pub fn cleanup_worker(name: &str, merged: bool) -> anyhow::Result<String> {
    cleanup_worker_at(ctx()?, name, merged)
}

fn cleanup_worker_at(c: &Ctx, name: &str, merged: bool) -> anyhow::Result<String> {
    anyhow::ensure!(merged, "approval did not merge the worker's branch");
    stop_worker_at(c, name, true, true, git::remove_worktree)
}

fn require_safe_cleanup(c: &Ctx, db: &db::Db, a: &Agent) -> anyhow::Result<()> {
    anyhow::ensure!(
        db::get_meta(db, "keep_worktrees")?.as_deref() != Some("true"),
        "keep_worktrees is enabled"
    );
    anyhow::ensure!(!holds_open_task(db, a)?, "it holds an open task");
    require_managed_worktree(c, a)?;
    require_worker_branch(a)?;
    anyhow::ensure!(
        git::is_clean(worktree(a)?)?,
        "its worktree has uncommitted changes"
    );
    anyhow::ensure!(
        git::is_merged_into_head(&c.root, a.branch.as_deref().unwrap_or_default()),
        "its branch has unmerged commits"
    );
    Ok(())
}

fn require_managed_worktree(c: &Ctx, a: &Agent) -> anyhow::Result<()> {
    let managed = paths(&c.dir).worktrees.canonicalize()?;
    let dir = worktree(a)?.canonicalize()?;
    anyhow::ensure!(
        dir != c.root.canonicalize()?
            && dir == managed.join(&a.name)
            && a.branch.as_deref() == Some(branch_for(&a.name).as_str()),
        "its worktree is outside .agent-bus/worktrees or does not match its worker branch"
    );
    Ok(())
}

fn stop_worker_at(
    c: &Ctx,
    name: &str,
    remove_wt: bool,
    automatic: bool,
    remove: impl FnOnce(&Path, &Path),
) -> anyhow::Result<String> {
    let connection = c.db();
    let db = Transaction::new_unchecked(&connection, TransactionBehavior::Immediate)?;
    let a = db::get_agent(&db, name)?
        .filter(|a| a.role == "worker")
        .ok_or_else(|| anyhow::anyhow!("No worker named '{name}'."))?;
    if remove_wt && !automatic && worktree(&a)?.exists() {
        require_managed_worktree(c, &a)?;
    }
    if automatic {
        require_safe_cleanup(c, &db, &a)?;
    }
    if let Some(pane) = a.pane_id.as_deref().filter(|p| !p.is_empty()) {
        if c.tmux.pane_alive(Some(pane)) {
            let killed = c.tmux.run(&["kill-pane", "-t", pane]);
            anyhow::ensure!(
                !automatic || killed.ok,
                "could not close the worker's pane: {}",
                killed.stderr.trim()
            );
        }
    }
    if automatic {
        // The worker cannot write between this last check and worktree removal.
        require_safe_cleanup(c, &db, &a)?;
    }
    db::set_agent_status(&db, name, AgentStatus::Stopped)?;
    let mut note = format!("Stopped {name}.");
    let task = a
        .current_task
        .filter(|id| *id != 0)
        .map(|id| db::get_task(&db, id))
        .transpose()?
        .flatten();
    if let Some(t) = task.filter(|t| OPEN_TASK_STATUSES.contains(&t.status)) {
        if t.is_read_only() && worktree(&a)?.is_dir() {
            restore_review_worktree(&a, &t.base_commit)?;
        }
        db::update_task(
            &db,
            t.id,
            &TaskUpdate {
                status: Some(TaskStatus::Cancelled),
                stop_reason: Some(Some("cancelled".into())),
                stop_detail: Some(None),
                ..Default::default()
            },
        )?;
        note.push_str(&format!(" Task #{} cancelled.", t.id));
    }
    db::set_current_task(&db, name, None)?;
    db.commit()?;
    drop(connection);
    // Removing ignored build output can take minutes; release the write lock first.
    if let Some(wt) = a
        .worktree
        .as_deref()
        .filter(|wt| remove_wt && !wt.is_empty())
    {
        remove(&c.root, Path::new(wt));
        let branch = a.branch.as_deref().unwrap_or_default();
        note.push_str(&if git::delete_merged_branch(&c.root, branch) {
            format!(" Removed its worktree and branch {branch}.")
        } else {
            format!(" Removed its worktree; kept branch {branch} because it has unmerged commits.")
        });
    }
    if automatic {
        anyhow::ensure!(
            !worktree(&a)?.try_exists()?,
            "git could not remove the worktree"
        );
        anyhow::ensure!(
            !git::branch_exists(&c.root, a.branch.as_deref().unwrap_or_default()),
            "git could not remove the merged branch"
        );
        return Ok(format!(
            "Removed worker {name}'s worktree and branch {}.",
            a.branch.as_deref().unwrap_or_default()
        ));
    }
    Ok(note)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::db::AgentStatus;

    fn cleanup_fixture() -> (tempfile::TempDir, Ctx, Agent) {
        use crate::infra::shell::{must, RunOptions};
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        for args in [
            vec!["init", "-q", "-b", "main"],
            vec!["config", "user.email", "test@example.com"],
            vec!["config", "user.name", "Test"],
            vec!["commit", "--allow-empty", "-qm", "Initial"],
        ] {
            must(
                "git",
                &args,
                &RunOptions {
                    cwd: Some(&root),
                    ..Default::default()
                },
            )
            .unwrap();
        }
        let bus = root.join(".agent-bus");
        fs::create_dir(&bus).unwrap();
        let db = db::open_db(&bus).unwrap();
        db::set_meta(&db, "root", root.to_str().unwrap()).unwrap();
        db::set_meta(&db, "main_branch", "main").unwrap();
        drop(db);
        let c = crate::core::context::load_context(bus).unwrap();
        let (agent, _) = prepare_worker_at(&c, &AgentKind::Codex).unwrap();
        (tmp, c, agent)
    }

    #[test]
    fn cleanup_removes_clean_merged_worktree_and_branch_and_revives_same_name() {
        let (_tmp, c, a) = cleanup_fixture();
        fs::write(worktree(&a).unwrap().join(".gitignore"), "target/\n").unwrap();
        git::commit_all(worktree(&a).unwrap(), "Ignore build output").unwrap();
        assert!(git::merge_branch(&c.root, "agent/codex-1", "Merge worker").ok);
        fs::create_dir(worktree(&a).unwrap().join("target")).unwrap();
        fs::write(worktree(&a).unwrap().join("target/cache"), "build output").unwrap();
        assert_eq!(
            cleanup_worker_at(&c, &a.name, true).unwrap(),
            "Removed worker codex-1's worktree and branch agent/codex-1."
        );
        assert!(!worktree(&a).unwrap().exists());
        assert!(!git::branch_exists(&c.root, "agent/codex-1"));
        let stopped = db::get_agent(&c.db(), &a.name).unwrap().unwrap();
        assert!(revivable_at(&c, &stopped).unwrap());
        let base = revive_worktree(&c, &stopped).unwrap();
        let revived = db::get_agent(&c.db(), &a.name).unwrap().unwrap();
        assert_eq!(revived.name, "codex-1");
        assert_eq!(revived.kind, Some("codex".into()));
        assert_eq!(revived.branch, a.branch);
        assert_eq!(git::head(worktree(&revived).unwrap()).unwrap(), base);
        assert_eq!(
            git::current_branch(worktree(&revived).unwrap()).as_deref(),
            Some("agent/codex-1")
        );
        assert_eq!(db::list_agents(&c.db()).unwrap().len(), 1);
        assert!(!git::branch_exists(&c.root, "agent/codex-2"));
    }

    #[test]
    fn cleanup_commits_before_removing_the_directory() {
        for automatic in [false, true] {
            let (_tmp, c, a) = cleanup_fixture();
            let removed = std::cell::Cell::new(false);
            stop_worker_at(&c, &a.name, true, automatic, |root, dir| {
                assert!(
                    dir.is_dir(),
                    "the directory still exists when removal begins"
                );
                let mut writer = db::open_db(&c.dir).unwrap();
                writer.busy_timeout(Duration::ZERO).unwrap();
                let tx = writer
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .unwrap();
                assert_eq!(
                    db::get_agent(&tx, &a.name).unwrap().unwrap().status,
                    AgentStatus::Stopped
                );
                db::set_meta(&tx, "concurrent_write", "succeeded").unwrap();
                tx.commit().unwrap();
                // Also verify the in-process connection mutex was released.
                assert_eq!(
                    db::get_meta(&c.db(), "concurrent_write")
                        .unwrap()
                        .as_deref(),
                    Some("succeeded")
                );
                removed.set(true);
                git::remove_worktree(root, dir);
            })
            .unwrap();
            assert!(removed.get());
            assert!(!worktree(&a).unwrap().exists());
            assert!(!git::branch_exists(&c.root, "agent/codex-1"));
        }
    }

    #[test]
    fn cleanup_accepts_symlinked_bus_and_worktrees_directories() {
        use std::os::unix::fs::symlink;
        for link_bus in [false, true] {
            for automatic in [false, true] {
                let (_tmp, c, a) = cleanup_fixture();
                let bus = c.dir.clone();
                let source = if link_bus {
                    bus.clone()
                } else {
                    paths(&bus).worktrees
                };
                let target = c.root.join("cache");
                drop(c);
                fs::rename(&source, &target).unwrap();
                symlink(&target, &source).unwrap();
                let c = crate::core::context::load_context(bus).unwrap();
                let note =
                    stop_worker_at(&c, &a.name, true, automatic, git::remove_worktree).unwrap();
                assert!(note.contains("worktree and branch agent/codex-1."));
                assert!(!worktree(&a).unwrap().exists());
                assert!(!git::branch_exists(&c.root, "agent/codex-1"));
                assert!(
                    source.is_symlink(),
                    "the managed directory symlink is preserved"
                );
                assert!(target.is_dir());
            }
        }
    }

    #[test]
    fn cleanup_refuses_dirty_unmerged_open_detached_opted_out_and_unmerged_approval() {
        for reason in [
            "dirty",
            "unmerged",
            "open task",
            "detached",
            "keep_worktrees",
            "merge=false",
        ] {
            let (_tmp, c, a) = cleanup_fixture();
            match reason {
                "dirty" => fs::write(worktree(&a).unwrap().join("untracked"), "keep me").unwrap(),
                "unmerged" => {
                    fs::write(worktree(&a).unwrap().join("committed"), "keep me").unwrap();
                    git::commit_all(worktree(&a).unwrap(), "Unmerged work").unwrap();
                }
                "open task" => {
                    // Check task ownership even when current_task is NULL.
                    db::create_task(
                        &c.db(),
                        &db::NewTask {
                            title: "Open",
                            brief: "Keep",
                            acceptance: None,
                            worker: &a.name,
                            base: "HEAD",
                        },
                    )
                    .unwrap();
                }
                "detached" => git::checkout(worktree(&a).unwrap(), "HEAD", true).unwrap(),
                "keep_worktrees" => db::set_meta(&c.db(), "keep_worktrees", "true").unwrap(),
                _ => {}
            }
            assert!(
                cleanup_worker_at(&c, &a.name, reason != "merge=false").is_err(),
                "{reason}"
            );
            assert!(worktree(&a).unwrap().exists(), "{reason}");
            assert!(git::branch_exists(&c.root, "agent/codex-1"), "{reason}");
            assert_eq!(
                db::get_agent(&c.db(), &a.name).unwrap().unwrap().status,
                AgentStatus::Busy
            );
        }
    }

    #[test]
    fn cleanup_never_removes_main_external_or_symlinked_worktrees() {
        use std::os::unix::fs::symlink;
        for external in [false, true] {
            let (_tmp, c, mut a) = cleanup_fixture();
            let original = worktree(&a).unwrap().to_owned();
            if external {
                let other = c.root.join("outside");
                git::add_worktree(&c.root, &other, "agent/other", "HEAD").unwrap();
                a.worktree = Some(other.to_string_lossy().into_owned());
            } else {
                a.worktree = Some(c.root.to_string_lossy().into_owned());
            }
            c.db()
                .execute(
                    "UPDATE agents SET worktree = ? WHERE name = ?",
                    params![a.worktree, a.name],
                )
                .unwrap();
            assert!(cleanup_worker_at(&c, &a.name, true).is_err());
            assert!(worktree(&a).unwrap().exists());
            assert!(c.root.join(".git").exists());
            assert!(original.exists());
            // A symlink inside the managed directory must not bypass the boundary.
            fs::rename(&original, c.root.join("moved-worker")).unwrap();
            symlink(c.root.join("moved-worker"), &original).unwrap();
            c.db()
                .execute(
                    "UPDATE agents SET worktree = ? WHERE name = ?",
                    params![original.to_string_lossy(), a.name],
                )
                .unwrap();
            assert!(cleanup_worker_at(&c, &a.name, true).is_err());
            assert!(c.root.join("moved-worker").exists());
        }
    }

    #[test]
    fn idle_generic_sweep_handles_no_task_and_finished_tasks_without_reminders() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let db = db::open_db(dir.path()).unwrap();
        let fake = dir.path().join("tmux");
        fs::write(&fake, "#!/bin/sh\nprintf 'unchanged pane\\n'\n").unwrap();
        fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
        let tmux = Tmux::new(None, fake.to_string_lossy().into_owned());
        db::set_meta(&db, "generic_agents", r#"{
            "opencode":{"command":["fake","{prompt}"],"env":{},"mcp_config":null,"turn_end":"idle","idle_after_sec":2},
            "hooked":{"command":["fake","{prompt}"],"env":{},"mcp_config":null,"turn_end":"hook","idle_after_sec":30}
        }"#).unwrap();
        for (name, kind, status) in [
            ("opencode-1", "opencode", "busy"),
            ("opencode-2", "opencode", "busy"),
            ("opencode-3", "opencode", "busy"),
            ("opencode-4", "opencode", "busy"),
            ("opencode-5", "opencode", "idle"),
            ("opencode-6", "opencode", "stopped"),
            ("old-1", "old", "busy"),
            ("hooked-1", "hooked", "busy"),
            ("codex-1", "codex", "busy"),
        ] {
            db.execute(
                "INSERT INTO agents(name,role,kind,status,pane_id) VALUES(?,'worker',?,?,'%1')",
                params![name, kind, status],
            )
            .unwrap();
        }
        for (worker, status) in [
            ("opencode-2", TaskStatus::Done),
            ("opencode-3", TaskStatus::Cancelled),
            ("opencode-4", TaskStatus::InProgress),
        ] {
            let task = db::create_task(
                &db,
                &db::NewTask {
                    title: "Task",
                    brief: "Work",
                    acceptance: None,
                    worker,
                    base: "base",
                },
            )
            .unwrap();
            db::set_current_task(&db, worker, Some(task)).unwrap();
            db::update_task(
                &db,
                task,
                &TaskUpdate {
                    status: Some(status),
                    ..Default::default()
                },
            )
            .unwrap();
        }
        db::post_message(
            &db,
            &NewMessage {
                from: LEAD,
                to: "opencode-2",
                kind: "message",
                task_id: None,
                body: "Follow up after reporting",
            },
        )
        .unwrap();
        let tasks = db::list_tasks(&db, &db::TaskQuery::default()).unwrap();
        let now = Instant::now();
        let mut watch = HashMap::new();
        assert!(
            sweep_idle_generic_workers(&db, &tmux, &mut watch, now, &tasks)
                .unwrap()
                .is_empty()
        );
        assert_eq!(watch.len(), 4); // Three idle-mode workers and one removed definition.
        let mut idle = sweep_idle_generic_workers(
            &db,
            &tmux,
            &mut watch,
            now + Duration::from_secs(2),
            &tasks,
        )
        .unwrap();
        idle.sort();
        assert_eq!(idle, ["opencode-1", "opencode-2", "opencode-3"]);
        for name in idle {
            assert_eq!(
                db::get_agent(&db, &name).unwrap().unwrap().status,
                AgentStatus::Idle
            );
            let notices = db::undelivered(&db, &name).unwrap();
            assert_eq!(notices.len(), usize::from(name == "opencode-2"));
            assert!(notices.iter().all(|message| message.kind == "message"));
        }
        assert!(db::undelivered(&db, LEAD).unwrap().is_empty());
        for task in &tasks {
            assert_eq!(db::get_task(&db, task.id).unwrap().unwrap().stall_nudges, 0);
        }
        assert_eq!(
            sweep_idle_generic_workers(
                &db,
                &tmux,
                &mut watch,
                now + Duration::from_secs(30),
                &tasks
            )
            .unwrap(),
            ["old-1"]
        );
        for name in ["opencode-4", "hooked-1", "codex-1"] {
            assert_eq!(
                db::get_agent(&db, name).unwrap().unwrap().status,
                AgentStatus::Busy
            );
        }
    }

    #[test]
    fn generic_silence_uses_idle_threshold_and_shared_turn_end_without_lead_noise() {
        let dir = tempfile::tempdir().unwrap();
        let db = db::open_db(dir.path()).unwrap();
        db.execute("INSERT INTO agents(name,role,kind,status,last_output) VALUES('opencode-1','worker','opencode','busy','preserved')", []).unwrap();
        let task = db::create_task(
            &db,
            &db::NewTask {
                title: "Work",
                brief: "Work",
                acceptance: None,
                worker: "opencode-1",
                base: "base",
            },
        )
        .unwrap();
        db::set_current_task(&db, "opencode-1", Some(task)).unwrap();
        db::set_meta(&db, "worker_silent_sec", "0").unwrap();
        db::set_meta(&db, "generic_agents", r#"{"opencode":{"command":["fake","{prompt}"],"env":{},"mcp_config":null,"turn_end":"idle","idle_after_sec":2}}"#).unwrap();
        let mut watch = HashMap::new();
        let start = Instant::now();
        let agent = db::get_agent(&db, "opencode-1").unwrap().unwrap();
        let (threshold, idle) = silence_policy(&db, &agent).unwrap();
        assert_eq!((threshold, idle), (2, true));
        assert!(observe(
            &mut watch,
            &agent.name,
            1,
            start,
            Duration::from_secs(threshold)
        )
        .is_none());
        assert!(observe(
            &mut watch,
            &agent.name,
            1,
            start + Duration::from_secs(1),
            Duration::from_secs(threshold)
        )
        .is_none());
        assert!(observe(
            &mut watch,
            &agent.name,
            1,
            start + Duration::from_secs(2),
            Duration::from_secs(threshold)
        )
        .is_some());
        for expected in 1..=3 {
            idle_turn_end(&db, &agent.name).unwrap();
            let worker = db::get_agent(&db, &agent.name).unwrap().unwrap();
            assert_eq!(worker.status, AgentStatus::Idle);
            assert_eq!(worker.last_output.as_deref(), Some("preserved"));
            assert_eq!(
                db::get_task(&db, task).unwrap().unwrap().stall_nudges,
                expected
            );
            let messages = db::read_inbox(&db, &agent.name).unwrap();
            assert_eq!(messages.len(), usize::from(expected <= 2));
            assert!(messages.iter().all(|m| m.kind == "reminder"));
            db::set_agent_status(&db, &agent.name, AgentStatus::Busy).unwrap();
        }
        let lead = db::read_inbox(&db, LEAD).unwrap();
        assert_eq!(lead.len(), 1);
        assert_eq!(lead[0].kind, "worker_stalled");
        db::set_meta(&db, "generic_agents", "{}").unwrap();
        assert_eq!(silence_policy(&db, &agent).unwrap(), (30, true));
        db::set_meta(&db, "generic_agents", r#"{"opencode":{"command":["fake","{prompt}"],"env":{},"mcp_config":null,"turn_end":"hook","idle_after_sec":30}}"#).unwrap();
        assert_eq!(silence_policy(&db, &agent).unwrap(), (0, false));
        db::set_meta(&db, "worker_silent_sec", "90").unwrap();
        assert_eq!(silence_policy(&db, &agent).unwrap(), (90, false));
    }

    #[test]
    fn an_unchanged_pane_is_reported_once_per_silence() {
        let mut watch = HashMap::new();
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        let limit = Duration::from_secs(600);
        let mut see =
            |worker: &str, digest, seconds| observe(&mut watch, worker, digest, at(seconds), limit);
        assert_eq!(see("codex-1", 1, 0), None);
        assert_eq!(see("codex-1", 1, 599), None);
        // A pane that keeps changing is a worker at work, however long it takes.
        assert_eq!(see("codex-2", 1, 0), None);
        assert_eq!(see("codex-2", 2, 599), None);
        assert_eq!(see("codex-2", 3, 1300), None);
        assert_eq!(see("codex-1", 1, 600), Some(Duration::from_secs(600)));
        assert_eq!(see("codex-1", 1, 5000), None);
        // New content (a typed notice, a restart) starts the clock again.
        assert_eq!(see("codex-1", 2, 5001), None);
        assert_eq!(see("codex-1", 2, 5600), None);
        assert_eq!(see("codex-1", 2, 5700), Some(Duration::from_secs(699)));
        assert_eq!(see("codex-2", 3, 1900), Some(Duration::from_secs(600)));
    }

    #[test]
    fn detached_workers_cannot_be_reused_revived_or_refreshed() {
        use crate::infra::shell::{must, RunOptions};
        let dir = tempfile::tempdir().unwrap();
        must(
            "git",
            &["init", "-q", "-b", "agent/codex-1"],
            &RunOptions {
                cwd: Some(dir.path()),
                ..Default::default()
            },
        )
        .unwrap();
        fs::write(dir.path().join("code"), "base").unwrap();
        git::commit_all(dir.path(), "base").unwrap();
        let base = git::head(dir.path()).unwrap();
        let bus = tempfile::tempdir().unwrap();
        let db = db::open_db(bus.path()).unwrap();
        db.execute("INSERT INTO agents(name, role, status, worktree, branch) VALUES ('codex-1', 'worker', 'idle', ?, 'agent/codex-1')",
            [dir.path().to_str().unwrap()]).unwrap();
        let mut agent = db::get_agent(&db, "codex-1").unwrap().unwrap();
        git::checkout(dir.path(), &base, true).unwrap();
        assert!(git::is_clean(dir.path()).unwrap());
        let reuse = reusable(&agent);
        assert!(!reuse.ok);
        assert_eq!(
            reuse.why.as_deref(),
            Some("its worktree is not on branch agent/codex-1")
        );
        assert!(refresh_worktree(&agent)
            .unwrap_err()
            .to_string()
            .contains("not on branch"));
        agent.status = AgentStatus::Stopped;
        assert!(!revivable(&agent));
        assert_eq!(git::head(dir.path()).unwrap(), base);
        assert!(git::current_branch(dir.path()).is_none());
    }

    #[test]
    fn review_snapshot_is_exact_edits_are_discarded_and_branch_is_restored() {
        use crate::infra::shell::{must, RunOptions};
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("repo");
        fs::create_dir(&root).unwrap();
        let run = |dir: &Path, args: &[&str]| {
            must(
                "git",
                args,
                &RunOptions {
                    cwd: Some(dir),
                    ..Default::default()
                },
            )
            .unwrap()
            .trim()
            .to_owned()
        };
        run(&root, &["init", "-q", "-b", "main"]);
        fs::write(root.join(".gitignore"), "target/\n").unwrap();
        fs::write(root.join("app"), "base\n").unwrap();
        git::commit_all(&root, "base").unwrap();
        let base = git::head(&root).unwrap();
        let implementation = tmp.path().join("implementation");
        let reviewer = tmp.path().join("reviewer");
        git::add_worktree(&root, &implementation, "agent/codex-1", &base).unwrap();
        git::add_worktree(&root, &reviewer, "agent/claude-1", &base).unwrap();
        fs::write(implementation.join("app"), "staged\n").unwrap();
        run(&implementation, &["add", "app"]);
        fs::write(implementation.join("app"), "unstaged\n").unwrap();
        fs::write(implementation.join("new"), "new\n").unwrap();
        let index_path =
            implementation.join(run(&implementation, &["rev-parse", "--git-path", "index"]));
        let index = fs::read(&index_path).unwrap();
        let tree = git::snapshot_tree(&implementation).unwrap();
        let commit = git::review_commit(&implementation, &tree, &base).unwrap();
        assert_eq!(fs::read(&index_path).unwrap(), index);
        assert_eq!(git::head(&implementation).unwrap(), base);
        assert_eq!(
            run(&implementation, &["rev-parse", &format!("{commit}^")]),
            base
        );
        let db = db::open_db(&tmp.path().join("bus")).unwrap();
        db.execute("INSERT INTO agents(name, role, kind, worktree, branch) VALUES ('claude-1', 'worker', 'claude', ?, 'agent/claude-1')", [reviewer.to_str().unwrap()]).unwrap();
        let agent = db::get_agent(&db, "claude-1").unwrap().unwrap();
        let id = db::create_task(
            &db,
            &db::NewTask {
                acceptance: None,
                title: "review",
                brief: "review",
                worker: "claude-1",
                base: &commit,
            },
        )
        .unwrap();
        db::update_task(
            &db,
            id,
            &TaskUpdate {
                kind: Some("review".into()),
                reviewed_tree: Some(tree.clone()),
                ..Default::default()
            },
        )
        .unwrap();
        let task = db::get_task(&db, id).unwrap().unwrap();
        prepare_review_worktree(&agent, &commit).unwrap();
        assert!(git::current_branch(&reviewer).is_none());
        assert_eq!(git::snapshot_tree(&reviewer).unwrap(), tree);
        assert_eq!(run(&root, &["rev-parse", "agent/claude-1"]), base);
        fs::create_dir(reviewer.join("target")).unwrap();
        fs::write(reviewer.join("target/build"), "allowed build output").unwrap();
        assert!(review_is_unchanged(&agent, &task).unwrap());
        for change in ["modify", "delete", "create"] {
            match change {
                "modify" => fs::write(reviewer.join("app"), "edited").unwrap(),
                "delete" => fs::remove_file(reviewer.join("app")).unwrap(),
                _ => fs::write(reviewer.join("stray"), "untracked").unwrap(),
            }
            assert!(!review_is_unchanged(&agent, &task).unwrap());
            assert!(review_is_unchanged(&agent, &task).unwrap());
            assert_eq!(git::head(&reviewer).unwrap(), commit);
            assert!(git::current_branch(&reviewer).is_none());
            assert!(db::get_task(&db, id)
                .unwrap()
                .unwrap()
                .review_result
                .is_none());
        }
        // The main branch can advance while the review runs.
        fs::write(root.join("main-new"), "main\n").unwrap();
        git::commit_all(&root, "advance main").unwrap();
        restore_review_worktree_at(&agent, &commit, &root).unwrap();
        assert_eq!(
            git::current_branch(&reviewer).as_deref(),
            Some("agent/claude-1")
        );
        assert_eq!(git::head(&reviewer).unwrap(), git::head(&root).unwrap());
        assert!(git::is_clean(&reviewer).unwrap());
        assert!(git::is_merged_into_head(&root, "agent/claude-1"));
        let branch_head = git::head(&reviewer).unwrap();
        fs::write(
            reviewer.join("app"),
            "branch changes must survive a report retry",
        )
        .unwrap();
        assert!(review_is_unchanged(&agent, &task)
            .unwrap_err()
            .to_string()
            .contains("no branch was reset"));
        assert_eq!(git::head(&reviewer).unwrap(), branch_head);
        assert_eq!(
            fs::read_to_string(reviewer.join("app")).unwrap(),
            "branch changes must survive a report retry"
        );
        assert_eq!(fs::read(&index_path).unwrap(), index);
        assert_eq!(
            fs::read_to_string(implementation.join("app")).unwrap(),
            "unstaged\n"
        );
        assert!(implementation.join("new").exists());
    }

    fn budget_task(age: &str) -> (tempfile::TempDir, db::Db, db::Task) {
        let dir = tempfile::tempdir().unwrap();
        let db = db::open_db(dir.path()).unwrap();
        let id = db::create_task(
            &db,
            &db::NewTask {
                acceptance: None,
                title: "budget test",
                brief: "brief",
                worker: "codex-1",
                base: "abc",
            },
        )
        .unwrap();
        db.execute(
            "UPDATE tasks SET created_at = datetime('now', ?), review_round = 3 WHERE id = ?",
            params![age, id],
        )
        .unwrap();
        let task = db::get_task(&db, id).unwrap().unwrap();
        (dir, db, task)
    }

    #[test]
    fn task_budget_under_budget_does_not_report() {
        let (_dir, db, task) = budget_task("-59 minutes");
        assert!(!report_task_over_budget_in_db(&db, &task).unwrap());
        assert!(db::task_messages(&db, LEAD, "task_over_budget", task.id)
            .unwrap()
            .is_empty());
        db::set_meta(&db, "task_budget_min", "120").unwrap();
        assert!(!report_task_over_budget_in_db(&db, &task).unwrap());
    }

    #[test]
    fn task_budget_reports_once_even_after_reading_and_review() {
        let (_dir, db, mut task) = budget_task("-61 minutes");
        assert!(report_task_over_budget_in_db(&db, &task).unwrap());
        let messages = db::read_inbox(&db, LEAD).unwrap();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].kind, "task_over_budget");
        assert_eq!(messages[0].task_id, Some(task.id));
        assert!(messages[0].body.contains("codex-1"));
        assert!(messages[0]
            .body
            .contains("61 min, over the 60 min budget (review round 3)"));
        assert!(messages[0].body.contains("peek_worker; amend_task"));
        assert!(messages[0].body.contains("cancel_task"));
        for status in WORKING_TASK_STATUSES {
            db.execute(
                "UPDATE tasks SET status = ?, review_round = 4 WHERE id = ?",
                params![status.as_str(), task.id],
            )
            .unwrap();
            task = db::get_task(&db, task.id).unwrap().unwrap();
            assert!(!report_task_over_budget_in_db(&db, &task).unwrap());
        }
        assert_eq!(
            db::task_messages(&db, LEAD, "task_over_budget", task.id)
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn task_budget_zero_disables_reporting() {
        let (_dir, db, task) = budget_task("-2 days");
        db::set_meta(&db, "task_budget_min", "0").unwrap();
        assert!(!report_task_over_budget_in_db(&db, &task).unwrap());
        assert!(db::task_messages(&db, LEAD, "task_over_budget", task.id)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn task_budget_finished_or_blocked_tasks_do_not_report() {
        let (_dir, db, task) = budget_task("-2 days");
        for status in [
            TaskStatus::Done,
            TaskStatus::Blocked,
            TaskStatus::Approved,
            TaskStatus::Merged,
            TaskStatus::Cancelled,
        ] {
            db.execute(
                "UPDATE tasks SET status = ? WHERE id = ?",
                params![status.as_str(), task.id],
            )
            .unwrap();
            let task = db::get_task(&db, task.id).unwrap().unwrap();
            assert!(!report_task_over_budget_in_db(&db, &task).unwrap());
        }
        assert!(db::task_messages(&db, LEAD, "task_over_budget", task.id)
            .unwrap()
            .is_empty());
    }

    fn agent() -> Agent {
        Agent {
            kind: None,
            name: "codex-1".into(),
            role: "worker".into(),
            pane_id: None,
            worktree: Some("/repo/.agent-bus/worktrees/codex-1".into()),
            branch: Some("agent/codex-1".into()),
            status: AgentStatus::Busy,
            current_task: None,
            last_output: None,
            launched_at: None,
            created_at: String::new(),
            updated_at: String::new(),
        }
    }
    #[test]
    fn pane_tail_trims_padding_limits_lines_and_preserves_unicode() {
        let text = (1..=20).map(|n| format!("line {n}\n")).collect::<String>() + "\n  \n";
        assert_eq!(
            pane_tail(&text),
            (6..=20)
                .map(|n| format!("line {n}"))
                .collect::<Vec<_>>()
                .join("\n")
        );
        assert_eq!(pane_tail("\n \n"), "");
        assert_eq!(pane_tail("first\n\nlast\n\n"), "first\n\nlast");
        assert_eq!(pane_tail(&"界".repeat(2000)), "界".repeat(1500));
    }

    #[test]
    fn regenerating_worker_script_uses_current_codex_args() {
        let generate = |args| {
            worker_script(
                &agent(),
                Path::new("/bus"),
                "/bin/agent-bus",
                "/bin/codex",
                args,
                "/bin",
                true,
            )
            .unwrap()
        };
        let original = generate("--old-profile");
        let updated = generate("-p cx");
        assert!(original.contains("--old-profile"));
        assert!(updated.contains("-p cx"));
        assert!(!updated.contains("--old-profile"));
        assert!(!generate("").contains("-p cx"));
    }

    #[test]
    fn codex_overrides_use_only_the_binary() {
        let overrides = codex_overrides(
            &agent(),
            Path::new("/repo/.agent-bus"),
            "/x/agent-bus",
            "/usr/bin",
            true,
        );
        assert_eq!(
            overrides,
            vec![
                r#"mcp_servers.agent_bus.command="/x/agent-bus""#,
                r#"mcp_servers.agent_bus.args=["mcp"]"#,
                r#"mcp_servers.agent_bus.env={AGENT_NAME="codex-1",AGENT_BUS_DIR="/repo/.agent-bus",PATH="/usr/bin"}"#,
                "mcp_servers.agent_bus.startup_timeout_sec=30",
                "mcp_servers.agent_bus.tool_timeout_sec=300",
                r#"mcp_servers.agent_bus.default_tools_approval_mode="approve""#,
                r#"notify=["/x/agent-bus","hook","codex-notify","--agent","codex-1"]"#,
                r#"projects={"/repo/.agent-bus/worktrees/codex-1"={trust_level="trusted"}}"#,
            ]
        );
        assert_eq!(
            codex_overrides(
                &agent(),
                Path::new("/bus"),
                "/x/agent-bus",
                "/usr/bin",
                false
            )
            .len(),
            7
        );
        assert!(!overrides.join(" ").contains("node"));
    }
    #[test]
    fn generated_script_preserves_arguments_and_marks_the_worker_stopped() {
        use crate::infra::shell::{run, RunOptions};
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let worktree = dir.path().join("it's a $worktree");
        fs::create_dir(&worktree).unwrap();
        let codex = dir.path().join("fake codex");
        let cli = dir.path().join("fake agent-bus");
        let keep_shell = dir.path().join("fake shell");
        fs::write(&keep_shell, "#!/bin/bash\nexit 0\n").unwrap();
        fs::set_permissions(&keep_shell, fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(&codex, "#!/bin/bash\nprintf '%s\\0' \"$@\" > \"$BUS_ARGV\"\nprintf '%s' \"$AGENT_BUS_DIR\" > \"$BUS_ENV\"\nexit 7\n").unwrap();
        fs::write(&cli, "#!/bin/bash\nprintf '%s\\0' \"$@\" > \"$BUS_STOP\"\n").unwrap();
        fs::set_permissions(&codex, fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(&cli, fs::Permissions::from_mode(0o755)).unwrap();
        let mut agent = agent();
        agent.worktree = Some(worktree.to_string_lossy().into_owned());
        let script = worker_script(
            &agent,
            dir.path(),
            cli.to_str().unwrap(),
            codex.to_str().unwrap(),
            "--sample 'two words'",
            "/usr/bin",
            true,
        )
        .unwrap();
        let result = run(
            "bash",
            &[],
            &RunOptions {
                input: Some(&script),
                env: vec![
                    (
                        "BUS_ARGV".into(),
                        dir.path().join("argv").to_string_lossy().into_owned(),
                    ),
                    (
                        "BUS_ENV".into(),
                        dir.path().join("env").to_string_lossy().into_owned(),
                    ),
                    (
                        "BUS_STOP".into(),
                        dir.path().join("stop").to_string_lossy().into_owned(),
                    ),
                    ("SHELL".into(), keep_shell.to_string_lossy().into_owned()),
                ],
                ..Default::default()
            },
        );
        assert!(result.ok, "{}", result.stderr);
        assert_eq!(
            result.stdout,
            "\n[agent-bus] codex-1 exited (exit 7). The pane is kept so you can read its log.\n"
        );
        let argv = fs::read_to_string(dir.path().join("argv")).unwrap();
        let argv: Vec<_> = argv.split_terminator('\0').collect();
        assert_eq!(
            &argv[..4],
            ["--sample", "two words", "-C", worktree.to_str().unwrap()]
        );
        assert_eq!(
            argv.last().copied(),
            Some(worker_start_prompt("codex-1").as_str())
        );
        assert!(argv
            .windows(2)
            .any(|pair| pair == ["-c", r#"mcp_servers.agent_bus.args=["mcp"]"#]));
        assert_eq!(
            fs::read_to_string(dir.path().join("env")).unwrap(),
            dir.path().to_str().unwrap()
        );
        assert_eq!(
            fs::read(dir.path().join("stop")).unwrap(),
            b"mark-stopped\0codex-1\0"
        );
    }
}
