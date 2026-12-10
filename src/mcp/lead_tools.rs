use super::{
    params::*,
    result::{fail, fmt_messages, fmt_task, nullable, require_task, safe, text},
    server::BusServer,
};
use crate::{
    core::{
        adapters::AgentKind,
        context::ctx,
        db::*,
        delivery::{deliver, LEAD},
        tasks::{cancel_task, TaskRole},
        workers::*,
    },
    infra::{
        git::*,
        shell::{run_shell, sleep, ShellOptions},
    },
};
use rmcp::{
    handler::server::wrapper::Parameters, model::CallToolResult, service::RequestContext, tool,
    tool_router, RoleServer,
};
use std::{
    path::Path,
    time::{Duration, Instant},
};

const POLL_MS: u64 = 2500;
pub const WAIT_TIMEOUT_SEC: i64 = 110;
pub const INLINE_DIFF_CHARS: usize = 12000;
pub const CHECK_OUTPUT_CHARS: usize = 4000;

struct MergeCheck {
    line: String,
    conflicts: Vec<String>,
    /// The main branch commit the check compared against.
    main: String,
    /// The main branch moved and the change merges cleanly onto it.
    movable: bool,
}

fn check_merge(t: &Task, worktree: &Path, tree: &str) -> anyhow::Result<MergeCheck> {
    let c = ctx()?;
    let main = rev_parse(&c.root, &format!("refs/heads/{}", c.main_branch))?;
    if main == t.base_commit {
        return Ok(MergeCheck {
            line: format!(
                "Merge check: {} has not moved since the task started.",
                c.main_branch
            ),
            conflicts: vec![],
            main,
            movable: false,
        });
    }
    let Some(m) = merge_preview(worktree, &t.base_commit, &main, tree)? else {
        return Ok(MergeCheck {
            line: "Merge check: unavailable (needs git 2.38 or later).".into(),
            conflicts: vec![],
            main,
            movable: false,
        });
    };
    if m.clean {
        return Ok(MergeCheck {
            line: format!(
                "Merge check: {} moved since the task started; the change still merges cleanly.",
                c.main_branch
            ),
            conflicts: vec![],
            main,
            movable: true,
        });
    }
    Ok(MergeCheck {
        line: format!(
            "⚠ Merge check: {} moved since the task started and the change would \
        CONFLICT in: {}. approve_task would fail: call request_changes with \
        update_base: true so the worker resolves it on top of {}.",
            c.main_branch,
            m.conflicts.join(", "),
            c.main_branch
        ),
        conflicts: m.conflicts,
        main,
        movable: false,
    })
}

fn acceptance_section(heading: &str, criteria: &[Criterion]) -> String {
    if criteria.is_empty() {
        return String::new();
    }
    let numbered = criteria
        .iter()
        .enumerate()
        .map(|(i, criterion)| format!("{}. {criterion}", i + 1))
        .collect::<Vec<_>>()
        .join("\n");
    format!("\n\n{heading}\n{numbered}")
}

struct OverlapTask {
    id: i64,
    worker: String,
    base_commit: String,
    worktree: String,
}

fn overlap_tasks(db: &Db, task_id: i64) -> anyhow::Result<Vec<OverlapTask>> {
    let mut tasks = Vec::new();
    for other in list_tasks(
        db,
        &TaskQuery {
            statuses: OPEN_TASK_STATUSES,
            ..Default::default()
        },
    )? {
        if other.id == task_id || other.kind.as_deref() == Some("plan") {
            continue;
        }
        let Some(worktree) = get_agent(db, &other.worker)
            .ok()
            .flatten()
            .and_then(|worker| worker.worktree)
            .filter(|dir| !dir.is_empty())
        else {
            continue;
        };
        tasks.push(OverlapTask {
            id: other.id,
            worker: other.worker,
            base_commit: other.base_commit,
            worktree,
        });
    }
    Ok(tasks)
}

fn overlap_warnings(tasks: Vec<OverlapTask>, files: &[String]) -> String {
    if files.is_empty() {
        return String::new();
    }
    let mut warnings = String::new();
    for other in tasks {
        let dir = Path::new(&other.worktree);
        let other_files =
            snapshot_tree(dir).and_then(|tree| changed_files(dir, &other.base_commit, &tree));
        let Ok(other_files) = other_files else {
            continue;
        };
        let overlaps = files
            .iter()
            .filter(|path| other_files.contains(path))
            .map(String::as_str)
            .collect::<Vec<_>>();
        if !overlaps.is_empty() {
            warnings.push_str(&format!("\nOverlap with task #{} ({}): {}. Merge one first, then request_changes with update_base on the other.", other.id, other.worker, overlaps.join(", ")));
        }
    }
    warnings
}

fn default_worker_kind(db: &Db, implementer: Option<&str>) -> AgentKind {
    implementer
        .and_then(|value| AgentKind::resolve(db, value).ok())
        .unwrap_or(AgentKind::Codex)
}

fn delegated_kind(
    db: &Db,
    role: TaskRole,
    requested: Option<&AgentKind>,
    worker: Option<&str>,
) -> anyhow::Result<AgentKind> {
    if let Some(kind) = requested {
        return Ok(kind.clone());
    }
    if let Some(name) = worker.filter(|name| !name.is_empty()) {
        let worker =
            get_agent(db, name)?.ok_or_else(|| anyhow::anyhow!("No worker named '{name}'."))?;
        return Ok(AgentKind::parse(worker.kind.as_deref().unwrap_or("codex"))
            .unwrap_or_else(|_| AgentKind::Generic(worker.kind.unwrap_or_default())));
    }
    let configured = get_meta(db, role.meta_key())?.filter(|kind| !kind.is_empty());
    Ok(default_worker_kind(
        db,
        configured.or(get_meta(db, "role_implementer")?).as_deref(),
    ))
}

fn delegated_brief(role: TaskRole, brief: &str, criteria: &[Criterion]) -> String {
    let rules = match role {
        TaskRole::Planner => crate::prompts::worker::PLANNER_RULES,
        TaskRole::Tester => crate::prompts::worker::TESTER_RULES,
        TaskRole::Implementer => "",
    };
    format!(
        "{}{}{}{}",
        rules,
        if rules.is_empty() { "" } else { "\n\n" },
        brief,
        acceptance_section("## Acceptance criteria", criteria)
    )
}

fn review_brief(
    task: &Task,
    amendments: &[Message],
    focus: Option<&str>,
) -> anyhow::Result<String> {
    let criteria = crate::core::acceptance::parse(task.acceptance.as_deref())?;
    let updates = amendments
        .iter()
        .map(|m| m.body.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    Ok(format!(
        "Review task #{}: {}\n\nImplementation brief:\n{}\n\nAmendments:\n{}{}\n\nImplementer summary and verification:\n{}\n\nFocus:\n{}\n\n\
        The worktree is checked out at the exact change under review. `git diff HEAD^` shows the change; \
        `git diff HEAD^ --stat` lists its files. Read the code and run the project's tests/check. \
        Do NOT modify, create or delete tracked or untracked files; build output in ignored directories is fine. \
        Verify every finding against the code before reporting. End with report_review (verdict, summary, findings, verification). \
        The lead makes the final approval decision.",
        task.id, task.title, task.brief, if updates.is_empty() { "(none)" } else { &updates },
        acceptance_section("Acceptance criteria", &criteria), task.summary.as_deref().unwrap_or("(none)"),
        focus.unwrap_or("Review correctness, regressions, and acceptance criteria.")
    ))
}

async fn assign_worker(agent_name: &str, id: i64, title: &str, launch: &str) -> anyhow::Result<()> {
    let c = ctx()?;
    if !launch.is_empty() {
        let agent = get_agent(&c.db(), agent_name)?
            .ok_or_else(|| anyhow::anyhow!("No worker named '{agent_name}'."))?;
        if let Err(error) = launch_worker(&agent) {
            stop_worker(agent_name, launch == " (new worker)")?;
            if launch == " (new worker)" {
                crate::core::adapters::remove_launch_files(&c.dir, agent_name)?;
            }
            return Err(error);
        }
    } else {
        post_message(
            &c.db(),
            &NewMessage {
                from: LEAD,
                to: agent_name,
                kind: "task_assigned",
                task_id: Some(id),
                body: title,
            },
        )?;
        deliver(agent_name).await?;
    }
    Ok(())
}

#[tool_router(router = lead_router, vis = "pub(super)")]
impl BusServer {
    #[tool(description = DELEGATE_TASK_DESCRIPTION)]
    async fn delegate_task(&self, Parameters(a): Parameters<DelegateTask>) -> CallToolResult {
        safe(async {
            let c = ctx()?;
            let requested_kind = a
                .agent
                .as_deref()
                .filter(|s| !s.is_empty())
                .map(|value| AgentKind::resolve(&c.db(), value))
                .transpose()?;
            let role = TaskRole::parse(a.role.as_deref())?;
            role.validate_acceptance(a.acceptance.as_deref().unwrap_or_default())?;
            let kind = delegated_kind(&c.db(), role, requested_kind.as_ref(), a.worker.as_deref())?;
            let (agent_name, base, launch) =
                select_worker(&kind, requested_kind.as_ref(), a.worker.as_ref(), None)?;
            let planner = if role == TaskRole::Planner {
                Some(
                    get_agent(&c.db(), &agent_name)?
                        .ok_or_else(|| anyhow::anyhow!("No worker named '{agent_name}'."))?,
                )
            } else {
                None
            };
            let base = if planner.is_some() {
                rev_parse(&c.root, &format!("refs/heads/{}", c.main_branch))?
            } else {
                base
            };
            let tree = if let Some(planner) = &planner {
                let tree = tree_at(&c.root, &base)?;
                prepare_review_worktree(planner, &base)?;
                Some(tree)
            } else {
                None
            };
            let brief =
                delegated_brief(role, &a.brief, a.acceptance.as_deref().unwrap_or_default());
            let created = (|| -> anyhow::Result<i64> {
                let mut db = c.db();
                let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
                let id = create_task(
                    &tx,
                    &NewTask {
                        title: &a.title,
                        brief: &brief,
                        acceptance: a.acceptance.as_deref(),
                        worker: &agent_name,
                        base: &base,
                    },
                )?;
                update_task(
                    &tx,
                    id,
                    &TaskUpdate {
                        kind: role.kind().map(str::to_owned),
                        reviewed_tree: tree,
                        ..Default::default()
                    },
                )?;
                set_current_task(&tx, &agent_name, Some(id))?;
                tx.commit()?;
                Ok(id)
            })();
            let id = match created {
                Ok(id) => id,
                Err(error) => {
                    if let Some(planner) = &planner {
                        restore_review_worktree(planner, &base)?;
                    }
                    if !launch.is_empty() {
                        stop_worker(&agent_name, launch == " (new worker)")?;
                    }
                    if launch == " (new worker)" {
                        crate::core::adapters::remove_launch_files(&c.dir, &agent_name)?;
                    }
                    return Err(error);
                }
            };
            assign_worker(&agent_name, id, &a.title, launch).await?;
            let agent = get_agent(&c.db(), &agent_name)?
                .ok_or_else(|| anyhow::anyhow!("No worker named '{agent_name}'."))?;
            Ok(text(format!(
                "Task #{id} assigned to {agent_name}{}. Pane {}, worktree {}, branch {}, \
                base {}. Use wait_for_tasks to wait for the result.",
                launch,
                nullable(agent.pane_id.as_deref()),
                nullable(agent.worktree.as_deref()),
                nullable(agent.branch.as_deref()),
                short(&base)
            )))
        })
        .await
    }

    #[tool(description = REQUEST_REVIEW_DESCRIPTION)]
    async fn request_review(&self, Parameters(a): Parameters<RequestReview>) -> CallToolResult {
        safe(async {
            let c = ctx()?;
            let task = require_task(a.task_id)?;
            crate::core::reviews::require_reviewable(&c.db(), &task, a.worker.as_deref())?;
            let implementer = get_agent(&c.db(), &task.worker)?
                .ok_or_else(|| anyhow::anyhow!("No worker named '{}'.", task.worker))?;
            let requested_kind = a.agent.as_deref().filter(|s| !s.is_empty()).map(|value| AgentKind::resolve(&c.db(), value)).transpose()?;
            let kind = match requested_kind.as_ref() {
                Some(kind) => kind.clone(),
                None if a.worker.as_deref().is_some_and(|s| !s.is_empty()) => {
                    let worker = get_agent(&c.db(), a.worker.as_deref().unwrap())?
                        .ok_or_else(|| anyhow::anyhow!("No worker named '{}'.", a.worker.as_deref().unwrap()))?;
                    AgentKind::parse(worker.kind.as_deref().unwrap_or("codex"))
                        .unwrap_or_else(|_| AgentKind::Generic(worker.kind.unwrap_or_default()))
                }
                None => {
                    let db = c.db();
                    crate::core::reviews::reviewer_kind(
                        &db, None, get_meta(&db, "role_reviewer")?.as_deref(),
                        &AgentKind::parse(implementer.kind.as_deref().unwrap_or("codex"))
                            .unwrap_or_else(|_| AgentKind::Generic(implementer.kind.clone().unwrap_or_default()))
                    )?
                }

            };
            let worktree = crate::core::adapters::worktree(&implementer)?;
            let tree = snapshot_tree(worktree)?;
            let commit = review_commit(worktree, &tree, &task.base_commit)?;
            let amendments = task_messages(&c.db(), &task.worker, "task_amended", task.id)?;
            let brief = review_brief(&task, &amendments, a.focus.as_deref())?;
            let title = format!("Review of task #{}: {}", task.id, task.title);
            let (name, _, launch) = select_worker(&kind, requested_kind.as_ref(), a.worker.as_ref(), Some(&task.worker))?;
            let reviewer = get_agent(&c.db(), &name)?.ok_or_else(|| anyhow::anyhow!("No worker named '{name}'."))?;
            prepare_review_worktree(&reviewer, &commit)?;
            let created = (|| -> anyhow::Result<i64> {
                let mut db = c.db();
                let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
                let current = get_task(&tx, task.id)?.ok_or_else(|| anyhow::anyhow!("No task #{}.", task.id))?;
                crate::core::reviews::require_reviewable(&tx, &current, Some(&name))?;
                let id = create_task(&tx, &NewTask { title: &title, brief: &brief, acceptance: None, worker: &name, base: &commit })?;
                update_task(&tx, id, &TaskUpdate { kind: Some("review".into()), review_of: Some(task.id), reviewed_tree: Some(tree), ..Default::default() })?;
                set_current_task(&tx, &name, Some(id))?;
                tx.commit()?;
                Ok(id)
            })();
            let id = match created {
                Ok(id) => id,
                Err(error) => {
                    restore_review_worktree(&reviewer, &commit)?;
                    if !launch.is_empty() { stop_worker(&name, launch == " (new worker)")?; }
                    if launch == " (new worker)" {
                        crate::core::adapters::remove_launch_files(&c.dir, &name)?;
                    }
                    return Err(error);
                }
            };
            assign_worker(&name, id, &title, launch).await?;
            Ok(text(format!("Review task #{id} of task #{} assigned to {name}{launch}. Worktree {}, snapshot {}. Use wait_for_tasks to wait for the result.",
                task.id, nullable(reviewer.worktree.as_deref()), short(&commit))))
        }).await
    }

    #[tool(description = FINISH_RUN_DESCRIPTION)]
    async fn finish_run(&self, Parameters(a): Parameters<FinishRun>) -> CallToolResult {
        safe(async {
            let c = ctx()?;
            let finished = crate::core::run::finish_run(&c.db(), &c.dir, &a.status, &a.summary)?;
            let mut result = format!(
                "Run status: {}\nReport: {}",
                a.status,
                finished.report_path.display()
            );
            if let Some(pr) = finished.pull_request {
                result.push_str(&crate::core::run::publish_pull_request(
                    &c.root,
                    &pr,
                    &finished.report_path,
                ));
            }
            Ok(text(result))
        })
        .await
    }

    #[tool(description = WAIT_FOR_TASKS_DESCRIPTION)]
    async fn wait_for_tasks(
        &self,
        Parameters(a): Parameters<WaitForTasks>,
        call: RequestContext<RoleServer>,
    ) -> CallToolResult {
        safe(async {
            let c = ctx()?;
            let deadline = Instant::now() + Duration::from_secs(a.timeout_sec as u64);
            loop {
                if call.ct.is_cancelled() {
                    return Ok(fail("wait_for_tasks was cancelled."));
                }
                let tasks = {
                    let db = c.db();
                    if let Some(ids) = a.task_ids.as_ref().filter(|ids| !ids.is_empty()) {
                        ids.iter()
                            .map(|&id| get_task(&db, id))
                            .collect::<anyhow::Result<Vec<_>>>()?
                            .into_iter()
                            .flatten()
                            .collect::<Vec<_>>()
                    } else {
                        let mut tasks = list_tasks(&db, &TaskQuery::default())?;
                        let done = tasks
                            .iter()
                            .filter(|t| t.status == TaskStatus::Done)
                            .map(|t| t.id)
                            .collect::<Vec<_>>();
                        tasks.retain(|t| {
                            OPEN_TASK_STATUSES.contains(&t.status)
                                || (t.status == TaskStatus::Reviewed
                                    && t.review_of.is_some_and(|id| done.contains(&id)))
                        });
                        tasks
                    }
                };
                let mut in_flight = 0;
                let mut stopped = Vec::new();
                for t in &tasks {
                    if !WORKING_TASK_STATUSES.contains(&t.status) {
                        continue;
                    }
                    let w = get_agent(&c.db(), &t.worker)?;
                    let dead = w.as_ref().is_none_or(|w| {
                        w.status == AgentStatus::Stopped
                            || (w.pane_id.is_some() && !c.tmux.pane_alive(w.pane_id.as_deref()))
                    });
                    if dead {
                        stopped.push(t.id);
                        if let Some(w) = w {
                            set_agent_status(&c.db(), &w.name, AgentStatus::Stopped)?;
                            report_worker_stopped(&w.name)?;
                        }
                    } else {
                        in_flight += 1;
                        report_worker_not_started(t)?;
                        report_task_over_budget(t)?;
                        if report_worker_silent(t)? {
                            // The lead is told either way; a pane that cannot be typed into
                            // keeps its notices for the next delivery.
                            let _ = deliver(&t.worker).await;
                        }
                    }
                }
                for worker in report_idle_generic_workers(&tasks)? {
                    let _ = deliver(&worker).await;
                }
                crate::core::run::report_run_over_budget(&c.db())?;
                let unread = count_unread(&c.db(), LEAD, &UnreadFilter::default())?;
                if unread > 0 || in_flight == 0 || Instant::now() >= deadline {
                    // Cancellation must not consume a message that the caller will never receive.
                    if call.ct.is_cancelled() {
                        return Ok(fail("wait_for_tasks was cancelled."));
                    }
                    let inbox = read_inbox(&c.db(), LEAD)?;
                    return Ok(text(wait_report(&tasks, &inbox, a.timeout_sec, &stopped)));
                }
                sleep(POLL_MS, Some(&call.ct)).await;
            }
        })
        .await
    }

    #[tool(description = GET_TASK_DIFF_DESCRIPTION)]
    async fn get_task_diff(&self, Parameters(a): Parameters<GetTaskDiff>) -> CallToolResult {
        safe(async {
            let c = ctx()?;
            let t = require_task(a.task_id)?;
            if t.kind.as_deref() == Some("plan") {
                return Ok(text(format!("Task #{} \"{}\": worker {}, status {}, round {}{}\nPlanner tasks are read-only; no diff or merge check.\n\nPlan:\n{}{}",
                    t.id, t.title, t.worker, t.status.as_str(), t.review_round, t.stop_description(),
                    t.summary.as_deref().unwrap_or("(not reported yet)"),
                    acceptance_section("Acceptance criteria", &crate::core::acceptance::parse(t.acceptance.as_deref())?))));
            }

            let w = get_agent(&c.db(), &t.worker)?;
            let worktree = w
                .as_ref()
                .and_then(|w| w.worktree.as_deref())
                .filter(|s| !s.is_empty())
                .ok_or_else(|| anyhow::anyhow!("Worker {} has no worktree.", t.worker))?;
            let dir = Path::new(worktree);
            let mut from = t.base_commit.as_str();
            let mut label = format!("task base {} → current worktree", short(&t.base_commit));
            let reviewed = t
                .review_tree
                .as_deref()
                .filter(|tree| !tree.is_empty() && object_exists(dir, tree));
            if a.scope == DiffScope::SinceReview && reviewed.is_none() {
                return Ok(fail(format!(
                    "Task #{} has no review snapshot yet. Use scope 'full'.",
                    t.id
                )));
            }
            if a.scope != DiffScope::Full {
                if let Some(tree) = reviewed {
                    from = tree;
                    label = format!(
                        "your last review (round {}) → current worktree. \
                        Use scope 'full' for the whole change",
                        t.review_round
                    );
                }
            }
            let tree = snapshot_tree(dir)?;
            let d = tree_diff(dir, from, &tree, a.max_chars as usize, a.files.as_deref())?;
            let merge = check_merge(&t, dir, &tree)?;
            let acceptance = crate::core::acceptance::parse(t.acceptance.as_deref())?;
            let acceptance = acceptance_section(
                "Acceptance criteria (check each before approve_task):",
                &acceptance,
            );
            let others = overlap_tasks(&c.db(), t.id)?;
            let overlaps = overlap_warnings(others, &d.files);
            let independent = crate::core::reviews::section(&task_reviews(&c.db(), t.id)?, &tree)?;
            let head = format!(
                "Task #{} \"{}\": worker {}, status {}, round {}{}\nWorktree (read files / run \
                tests here): {}\nComparing: {}\n{}{}\n\nWorker summary:\n{}\n\nChanged files \
                ({}):\n{}{}{}",
                t.id,
                t.title,
                t.worker,
                t.status.as_str(),
                t.review_round,
                t.stop_description(),
                worktree,
                label,
                merge.line,
                acceptance,
                t.summary.as_deref().unwrap_or("(none)"),
                d.files.len(),
                if d.stat.is_empty() {
                    "(no changes)\n"
                } else {
                    &d.stat
                },
                overlaps,
                independent
            );
            if a.files.as_ref().is_none_or(|files| files.is_empty())
                && d.total_chars > INLINE_DIFF_CHARS
            {
                return Ok(text(format!(
                    "{head}\nThe patch is {} characters, so it is not shown. Call get_task_diff \
                    again with `files` for the paths you want to review, or read them in the \
                    worktree.",
                    d.total_chars
                )));
            }
            let cut = if d.truncated {
                format!(
                    "\n(Patch cut at {} of {} characters: ask for fewer files, \
                    or read them in the worktree.)\n",
                    a.max_chars, d.total_chars
                )
            } else {
                String::new()
            };
            Ok(text(format!(
                "{head}{cut}\n{}",
                if d.diff.is_empty() {
                    "(empty patch)"
                } else {
                    &d.diff
                }
            )))
        })
        .await
    }

    #[tool(description = REQUEST_CHANGES_DESCRIPTION)]
    async fn request_changes(
        &self,
        Parameters(mut a): Parameters<RequestChanges>,
    ) -> CallToolResult {
        safe(async {
            let c = ctx()?;
            let t = require_task(a.task_id)?;
            crate::core::reviews::require_lead_implementation_task(&t)?;
            anyhow::ensure!(t.kind.as_deref() != Some("plan") || !a.update_base,
                "Planner tasks cannot use update_base; their worktree stays at the plan snapshot.");
            if ![TaskStatus::Done, TaskStatus::Blocked].contains(&t.status) {
                return Ok(fail(format!(
                    "Task #{} is {}; changes can only be requested on a done or blocked task.",
                    t.id,
                    t.status.as_str()
                )));
            }
            // Moving the work onto a main branch that moved is not review feedback: it uses no round.
            if !a.update_base && t.review_round >= i64::from(c.max_rounds) {
                return Ok(fail(format!(
                    "Task #{} has used all {} review rounds. Fix the rest yourself, \
                    approve it, or ask the user.",
                    t.id, c.max_rounds
                )));
            }
            let round = t.review_round + i64::from(!a.update_base);
            let w = get_agent(&c.db(), &t.worker)?;
            let worktree = w
                .as_ref()
                .and_then(|w| w.worktree.as_deref())
                .filter(|s| !s.is_empty());
            let mut review_tree = if t.kind.as_deref() == Some("plan") { None } else {
                worktree.map(|dir| snapshot_tree(Path::new(dir))).transpose()?
            };
            let mut base = t.base_commit.clone();
            let mut moved = String::new();
            if a.update_base {
                let worktree = worktree
                    .ok_or_else(|| anyhow::anyhow!("Worker {} has no worktree.", t.worker))?;
                let main = rev_parse(&c.root, &format!("refs/heads/{}", c.main_branch))?;
                if main == t.base_commit {
                    return Ok(fail(format!(
                        "{} has not moved since task #{} started: nothing to update. \
                        Drop update_base.",
                        c.main_branch, t.id
                    )));
                }
                let conflicts = move_changes_onto(
                    Path::new(worktree),
                    &t.base_commit,
                    &main,
                    Some(&c.main_branch),
                )?;
                base = main.clone();
                review_tree = None;
                let files = if conflicts.is_empty() {
                    String::new()
                } else {
                    format!(
                        " Resolve the conflict markers (<<<<<<< ======= >>>>>>>) in: {}.",
                        conflicts.join(", ")
                    )
                };
                a.feedback = format!(
                    "{} moved on: the bus moved your changes onto it ({}).{}\n\n{}",
                    c.main_branch,
                    short(&main),
                    files,
                    a.feedback
                );
                moved = format!(
                    " Moved its changes onto {} {}{}.",
                    c.main_branch,
                    short(&main),
                    if conflicts.is_empty() {
                        ", no conflicts".into()
                    } else {
                        format!("; conflicts to resolve in: {}", conflicts.join(", "))
                    }
                );
            }
            {
                let db = c.db();
                update_task(
                    &db,
                    t.id,
                    &TaskUpdate {
                        status: Some(TaskStatus::ChangesRequested),
                        stop_reason: Some(None),
                        stop_detail: Some(None),
                        feedback: Some(Some(a.feedback.clone())),
                        review_round: Some(round),
                        stall_nudges: Some(0),
                        review_tree: Some(review_tree),
                        base_commit: Some(base),
                        ..Default::default()
                    },
                )?;
                let _ = crate::core::reviews::append(
                    &c.dir,
                    &t,
                    "changes_requested",
                    round,
                    &a.feedback,
                    None,
                );
                post_message(
                    &db,
                    &NewMessage {
                        from: LEAD,
                        to: &t.worker,
                        kind: "changes_requested",
                        task_id: Some(t.id),
                        body: &a.feedback,
                    },
                )?;
            }
            let sent = deliver(&t.worker).await?;
            let lessons = if !a.update_base && round >= 2 {
                format!(
                    "\nThis task needed feedback {round} times. If the cause is a pattern (not a one-off), \
                    add a one-line rule to AGENTS.md or CLAUDE.md so future briefs and workers avoid it."
                )
            } else {
                String::new()
            };
            let what = if a.update_base {
                format!("Sent to {} without using a review round", t.worker)
            } else {
                format!("Sent round {round} feedback to {}", t.worker)
            };
            Ok(text(format!(
                "{what}{}.{moved}{lessons}",
                if sent {
                    ""
                } else {
                    " (worker is busy; it will get it when its turn ends)"
                }
            )))
        })
        .await
    }

    #[tool(description = APPROVE_TASK_DESCRIPTION)]
    async fn approve_task(
        &self,
        Parameters(a): Parameters<ApproveTask>,
        call: RequestContext<RoleServer>,
    ) -> CallToolResult {
        safe(async {
            let c = ctx()?;
            let t = require_task(a.task_id)?;
            crate::core::reviews::require_lead_implementation_task(&t)?;
            if t.status != TaskStatus::Done {
                return Ok(fail(format!(
                    "Task #{} is {}; only a done task can be approved.",
                    t.id,
                    t.status.as_str()
                )));
            }
            if t.kind.as_deref() == Some("plan") {
                let (plan, restore_error) = crate::core::tasks::accept_plan(&c.db(), t.id, &c.root)?;
                let mut note = format!("Plan for task #{} accepted (approved). Nothing was merged.", plan.id);
                if let Some(error) = restore_error {
                    note.push_str(&format!("\nPlan accepted, but restoring {}'s worktree failed: {error}. Check it before reusing the worker.", plan.worker));
                }
                if let Err(error) = crate::core::reviews::append(&c.dir, &plan, "approved", plan.review_round,
                    a.rationale.as_deref().unwrap_or_default(), Some(("none", false))) {
                    note.push_str(&format!("\nPlan accepted, but writing the review decision log failed: {error}."));
                }
                note.push_str(&plan.partial_approval_note());
                note.push_str(&crate::core::workers::approval_cleanup_note(&plan, a.merge));
                return Ok(text(note));
            }
            if a.merge {
                let branch = current_branch(&c.root);
                if branch.as_deref() != Some(&c.main_branch) {
                    return Ok(fail(format!(
                        "The main repo is on {}, not {}. Ask the user to check out {} again, or \
                        approve with merge=false and merge by hand.",
                        branch.as_deref().unwrap_or("a detached HEAD"),
                        c.main_branch,
                        c.main_branch
                    )));
                }
            }
            let w = get_agent(&c.db(), &t.worker)?
                .ok_or_else(|| anyhow::anyhow!("Worker {} has no worktree.", t.worker))?;
            let worktree = w
                .worktree
                .as_deref()
                .filter(|dir| !dir.is_empty())
                .ok_or_else(|| anyhow::anyhow!("Worker {} has no worktree.", t.worker))?;
            let dir = Path::new(worktree);
            // What gets merged must be what was checked. When the main branch moved, the worker's
            // changes are first moved onto it, so the checks below run on the tree that will land.
            let mut moved = String::new();
            let mut verified_main = None;
            if a.merge {
                let m = check_merge(&t, dir, &snapshot_tree(dir)?)?;
                if !m.conflicts.is_empty() {
                    return Ok(fail(format!(
                        "Not merged: nothing was committed.\n{}",
                        m.line
                    )));
                }
                if m.movable {
                    let conflicts =
                        move_changes_onto(dir, &t.base_commit, &m.main, Some(&c.main_branch))?;
                    update_task(
                        &c.db(),
                        t.id,
                        &TaskUpdate {
                            base_commit: Some(m.main.clone()),
                            review_tree: Some(None),
                            ..Default::default()
                        },
                    )?;
                    if !conflicts.is_empty() {
                        return Ok(fail(format!(
                            "Not merged: nothing was committed. Moving the changes onto {} {} left \
                            conflict markers in: {}. Call request_changes so the worker resolves them.",
                            c.main_branch,
                            short(&m.main),
                            conflicts.join(", ")
                        )));
                    }
                    moved = format!(
                        " The changes were moved onto {} {} before the checks.",
                        c.main_branch,
                        short(&m.main)
                    );
                }
                if m.movable || m.main == t.base_commit {
                    verified_main = Some(m.main);
                }
            }
            let mut checked = String::new();
            if !c.check_cmd.is_empty() && !a.skip_check {
                let r = run_shell(
                    &c.check_cmd,
                    ShellOptions {
                        cwd: dir,
                        env: vec![("PATH".into(), c.path_env.clone())],
                        timeout_ms: c.check_timeout_sec * 1000,
                        cancel: Some(call.ct.clone()),
                        keep_chars: CHECK_OUTPUT_CHARS,
                    },
                )
                .await;
                if r.cancelled {
                    return Ok(fail(
                        "approve_task was cancelled while the check was running. \
                        Nothing was committed.",
                    ));
                }
                if !r.ok {
                    let why = if r.timed_out {
                        format!("did not finish within {} s", c.check_timeout_sec)
                    } else {
                        format!(
                            "failed (exit code {})",
                            r.code
                                .map(|code| code.to_string())
                                .unwrap_or_else(|| "null".into())
                        )
                    };
                    let output = r.output.trim();
                    return Ok(fail(format!(
                        "Not approved: the check `{}` {} in {}. Nothing was committed.{moved}\nLast \
                        output:\n{}\n\nSend the failure to the worker with request_changes. Use \
                        skip_check only if the failure is not caused by this task.",
                        c.check_cmd,
                        why,
                        worktree,
                        if output.is_empty() { "(none)" } else { output }
                    )));
                }
                checked = format!(" Check `{}` passed.", c.check_cmd);
            } else if !c.check_cmd.is_empty() {
                checked = " Check skipped.".into();
            }
            if !a.skip_check {
                use crate::core::acceptance::{self, Failure};
                let criteria = acceptance::parse(t.acceptance.as_deref())?;
                match acceptance::run(&criteria, ShellOptions {
                    cwd: dir,
                    env: vec![("PATH".into(), c.path_env.clone())],
                    timeout_ms: c.check_timeout_sec.min(270) * 1000,
                    cancel: Some(call.ct.clone()),
                    keep_chars: CHECK_OUTPUT_CHARS,
                }).await {
                    Ok(note) if !note.is_empty() => checked.push_str(&format!(" {note}")),
                    Ok(_) => {},
                    Err(Failure::Cancelled) => return Ok(fail("approve_task was cancelled while the acceptance commands were running. Nothing was committed.")),
                    Err(Failure::Failed(detail) | Failure::TimedOut(detail)) => return Ok(fail(format!("Not approved: {detail}\nNothing was committed.{moved}\n\nSend the failure to the worker with request_changes. Use skip_check only if the failure is not caused by this task."))),
                }
            }
            if let Some(expected) = &verified_main {
                let now = rev_parse(&c.root, &format!("refs/heads/{}", c.main_branch))?;
                if &now != expected {
                    return Ok(fail(format!(
                        "Not merged: {} moved to {} while the checks ran. Nothing was committed. \
                        Call approve_task again to check the new result.",
                        c.main_branch,
                        short(&now)
                    )));
                }
            }
            let committed = commit_all(
                dir,
                &a.commit_message.unwrap_or_else(|| {
                    format!("{}\n\nagent-bus task #{} by {}", t.title, t.id, t.worker)
                }),
            )?;
            let branch = nullable(w.branch.as_deref());
            let mut note = if committed {
                format!("Committed on {branch}.")
            } else {
                "Nothing to commit.".into()
            };
            note.push_str(&moved);
            note.push_str(&checked);
            let mut status = TaskStatus::Approved;
            // A worker that committed its own work leaves nothing to commit, yet its branch is not in main.
            let unmerged = w
                .branch
                .as_deref()
                .is_some_and(|b| !b.is_empty() && !is_merged_into_head(&c.root, b));
            if a.merge && (committed || unmerged) {
                let m = merge_branch(
                    &c.root,
                    branch,
                    &format!("Merge {branch}: task #{} {}", t.id, t.title),
                );
                if m.ok {
                    status = TaskStatus::Merged;
                    note.push_str(&format!(" Merged into {}.", c.main_branch));
                } else {
                    note.push_str(&format!(
                        "\n{}\nBranch {branch} keeps the commit; merge it or resolve \
                        the conflict in \
                        the main repo yourself.",
                        m.detail
                    ));
                }
            } else if a.merge {
                status = TaskStatus::Merged;
            }
            {
                let db = c.db();
                update_task(
                    &db,
                    t.id,
                    &TaskUpdate {
                        status: Some(status),
                        ..Default::default()
                    },
                )?;
                let _ = crate::core::reviews::append(
                    &c.dir,
                    &t,
                    "approved",
                    t.review_round,
                    a.rationale.as_deref().unwrap_or_default(),
                    Some((
                        if c.check_cmd.is_empty() {
                            "none"
                        } else if a.skip_check {
                            "skipped"
                        } else {
                            "passed"
                        },
                        status == TaskStatus::Merged,
                    )),
                );
                set_current_task(&db, &t.worker, None)?;
            }
            note.push_str(&t.partial_approval_note());
            note.push_str(&crate::core::workers::approval_cleanup_note(&t, a.merge && status == TaskStatus::Merged));
            Ok(text(format!(
                "Task #{} → {}. {}",
                t.id,
                status.as_str(),
                note
            )))
        })
        .await
    }

    #[tool(description = AMEND_TASK_DESCRIPTION)]
    async fn amend_task(&self, Parameters(a): Parameters<AmendTask>) -> CallToolResult {
        safe(async {
            let c = ctx()?;
            let t = require_task(a.task_id)?;
            crate::core::reviews::require_lead_implementation_task(&t)?;
            if t.status == TaskStatus::Done {
                return Ok(fail(format!(
                    "Task #{} is already done: put the change in request_changes instead.",
                    t.id
                )));
            }
            if !WORKING_TASK_STATUSES.contains(&t.status) && t.status != TaskStatus::Blocked {
                return Ok(fail(format!(
                    "Task #{} is {}; only a task in progress can be amended.",
                    t.id,
                    t.status.as_str()
                )));
            }
            {
                let db = c.db();
                resume_after_lead_message(&db, &t.worker, Some(t.id))?;
                post_message(
                    &db,
                    &NewMessage {
                        from: LEAD,
                        to: &t.worker,
                        kind: "task_amended",
                        task_id: Some(t.id),
                        body: &a.note,
                    },
                )?;
            }
            let sent = deliver(&t.worker).await?;
            Ok(text(format!(
                "Task #{} updated. {} {}.",
                t.id,
                t.worker,
                if sent {
                    "was told now"
                } else {
                    "is busy: it will be told when its turn ends, \
                    and cannot report done before reading the update"
                }
            )))
        })
        .await
    }

    #[tool(description = CANCEL_TASK_DESCRIPTION)]
    async fn cancel_task(&self, Parameters(a): Parameters<CancelTask>) -> CallToolResult {
        safe(async {
            let task = require_task(a.task_id)?;
            let result = cancel_task(&task, &a.reason).await?;
            Ok(text(result))
        })
        .await
    }

    #[tool(description = PEEK_WORKER_DESCRIPTION)]
    async fn peek_worker(&self, Parameters(a): Parameters<PeekWorker>) -> CallToolResult {
        safe(async {
            let c = ctx()?;
            let w = get_agent(&c.db(), &a.worker)?;
            let pane = w
                .as_ref()
                .and_then(|w| w.pane_id.as_deref())
                .filter(|p| !p.is_empty());
            if pane.is_none() || !c.tmux.pane_alive(pane) {
                return Ok(fail(format!("{}'s pane is gone.", a.worker)));
            }
            let captured = c.tmux.capture(pane.unwrap(), a.lines as u32)?;
            Ok(text(captured))
        })
        .await
    }

    #[tool(description = RESTART_WORKER_DESCRIPTION)]
    async fn restart_worker(&self, Parameters(a): Parameters<RestartWorker>) -> CallToolResult {
        safe(async { Ok(text(restart_worker(&a.worker, a.codex_args.as_deref())?)) }).await
    }

    #[tool(description = STOP_WORKER_DESCRIPTION)]
    async fn stop_worker(&self, Parameters(a): Parameters<StopWorker>) -> CallToolResult {
        safe(async { Ok(text(stop_worker(&a.worker, a.remove_worktree)?)) }).await
    }
}

fn short(commit: &str) -> &str {
    &commit[..commit
        .char_indices()
        .nth(10)
        .map_or(commit.len(), |(i, _)| i)]
}

/// `stopped` lists working tasks whose worker is gone: they are not in flight, so the wait
/// returns at once and "wait again" would be the wrong advice for them.
fn wait_report(tasks: &[Task], inbox: &[Message], timeout_sec: i64, stopped: &[i64]) -> String {
    let fresh = |t: &Task, kind: &str| {
        inbox
            .iter()
            .any(|m| m.task_id == Some(t.id) && m.kind == kind)
    };
    let mut lines = Vec::new();
    if tasks.is_empty() {
        lines.push("No tasks are running.".into());
    }
    for t in tasks {
        if t.status == TaskStatus::Done && fresh(t, "task_done") {
            lines.push(format!(
                "✔ Task #{} \"{}\" ({}) is done and needs review.\nWorker summary:\n{}",
                t.id,
                t.title,
                t.worker,
                inbox
                    .iter()
                    .rev()
                    .find(|m| m.task_id == Some(t.id) && m.kind == "task_done")
                    .map(|m| m.body.as_str())
                    .unwrap_or_else(|| t.summary.as_deref().unwrap_or("(none)"))
            ));
        } else if t.status == TaskStatus::Blocked && fresh(t, "task_blocked") {
            let question = inbox
                .iter()
                .rev()
                .find(|m| m.task_id == Some(t.id) && m.kind == "task_blocked")
                .map(|m| m.body.as_str())
                .unwrap_or("(see read_inbox)");
            lines.push(format!(
                "⚠ Task #{} \"{}\" ({}) is blocked. Question: {}",
                t.id, t.title, t.worker, question
            ));
        }
    }
    let chat = inbox
        .iter()
        .filter(|m| m.kind != "task_done" && m.kind != "task_blocked")
        .cloned()
        .collect::<Vec<_>>();
    if !chat.is_empty() {
        lines.push(format!("Messages:\n{}", fmt_messages(&chat)));
    }
    let pending = tasks
        .iter()
        .filter(|t| {
            (t.status == TaskStatus::Done && !fresh(t, "task_done"))
                || (t.status == TaskStatus::Blocked && !fresh(t, "task_blocked"))
                || (t.status == TaskStatus::Reviewed && !fresh(t, "review_done"))
        })
        .map(|t| format!("#{} ({})", t.id, t.status.as_str()))
        .collect::<Vec<_>>();
    if !pending.is_empty() {
        lines.push(format!(
            "Still waiting for you: {}. Review or answer them.",
            pending.join(", ")
        ));
    }
    let running = tasks
        .iter()
        .any(|t| WORKING_TASK_STATUSES.contains(&t.status) && !stopped.contains(&t.id));
    if inbox.is_empty() && running {
        lines.push(format!(
            "{timeout_sec}s passed with no new event. Call wait_for_tasks again (or \
            peek_worker to check progress)."
        ));
    }
    let gone = tasks
        .iter()
        .filter(|t| stopped.contains(&t.id))
        .map(|t| format!("#{} ({})", t.id, t.worker))
        .collect::<Vec<_>>();
    if !gone.is_empty() {
        let (whose, it) = if gone.len() == 1 {
            ("its worker has", "it")
        } else {
            ("their workers have", "them")
        };
        lines.push(format!(
            "Nothing will arrive for {}: {whose} stopped. Call restart_worker to relaunch {it} \
            on the same task, or cancel_task.{}",
            gone.join(", "),
            if running {
                ""
            } else {
                " Until then wait_for_tasks returns at once."
            }
        ));
    }
    let status = tasks.iter().map(fmt_task).collect::<Vec<_>>().join("\n");
    lines.push(format!(
        "\nStatus:\n{}",
        if status.is_empty() { "(none)" } else { &status }
    ));
    lines.join("\n\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generic_delegation_resolves_roles_explicit_and_named_workers() {
        let dir = tempfile::tempdir().unwrap();
        let db = open_db(dir.path()).unwrap();
        set_meta(&db, "generic_agents", r#"{"opencode":{"command":["fake","{prompt}"],"env":{},"mcp_config":null,"turn_end":"idle","idle_after_sec":30}}"#).unwrap();
        let kind = AgentKind::Generic("opencode".into());
        db.execute(
            "INSERT INTO agents(name,role,kind) VALUES('opencode-1','worker','opencode')",
            [],
        )
        .unwrap();
        set_meta(&db, "role_implementer", "opencode").unwrap();
        for role in [TaskRole::Implementer, TaskRole::Planner, TaskRole::Tester] {
            assert_eq!(delegated_kind(&db, role, None, None).unwrap(), kind);
            assert_eq!(
                delegated_kind(&db, role, None, Some("opencode-1")).unwrap(),
                kind
            );
            assert_eq!(
                delegated_kind(&db, role, Some(&kind), Some("missing")).unwrap(),
                kind
            );
        }
        set_meta(&db, "role_planner", "claude").unwrap();
        assert_eq!(
            delegated_kind(&db, TaskRole::Planner, None, None).unwrap(),
            AgentKind::Claude
        );
        set_meta(&db, "generic_agents", "{}").unwrap();
        assert!(AgentKind::resolve(&db, "opencode").is_err());
        // A named legacy worker keeps its kind until launch can explain its removed definition.
        assert_eq!(
            delegated_kind(&db, TaskRole::Implementer, None, Some("opencode-1")).unwrap(),
            kind
        );
    }

    #[test]
    fn delegated_roles_choose_agent_then_worker_then_role_then_implementer_then_codex() {
        let dir = tempfile::tempdir().unwrap();
        let db = open_db(dir.path()).unwrap();
        db.execute("INSERT INTO agents(name,role,kind) VALUES('gemini-1','worker','gemini'),('claude-1','worker','claude'),('legacy','worker',NULL)", []).unwrap();
        for role in [TaskRole::Implementer, TaskRole::Planner, TaskRole::Tester] {
            assert_eq!(
                delegated_kind(&db, role, None, None).unwrap(),
                AgentKind::Codex
            );
        }
        set_meta(&db, "role_implementer", "claude").unwrap();
        for role in [TaskRole::Planner, TaskRole::Tester] {
            assert_eq!(
                delegated_kind(&db, role, None, None).unwrap(),
                AgentKind::Claude
            );
            set_meta(&db, role.meta_key(), "gemini").unwrap();
            assert_eq!(
                delegated_kind(&db, role, None, None).unwrap(),
                AgentKind::Gemini
            );
            assert_eq!(
                delegated_kind(&db, role, None, Some("claude-1")).unwrap(),
                AgentKind::Claude
            );
            assert_eq!(
                delegated_kind(&db, role, None, Some("legacy")).unwrap(),
                AgentKind::Codex
            );
            assert_eq!(
                delegated_kind(&db, role, Some(&AgentKind::Codex), Some("gemini-1")).unwrap(),
                AgentKind::Codex
            );
            set_meta(&db, role.meta_key(), "").unwrap();
            assert_eq!(
                delegated_kind(&db, role, None, Some("")).unwrap(),
                AgentKind::Claude
            );
        }
        assert_eq!(
            delegated_kind(&db, TaskRole::Implementer, None, Some("gemini-1")).unwrap(),
            AgentKind::Gemini
        );
        assert!(delegated_kind(&db, TaskRole::Planner, None, Some("missing")).is_err());
    }

    #[test]
    fn delegated_briefs_prefix_roles_and_keep_implementation_text_unchanged() {
        let brief = "Investigate or test subtraction.";
        assert_eq!(delegated_brief(TaskRole::Implementer, brief, &[]), brief);
        for (role, rules) in [
            (TaskRole::Planner, crate::prompts::worker::PLANNER_RULES),
            (TaskRole::Tester, crate::prompts::worker::TESTER_RULES),
        ] {
            let result = delegated_brief(role, brief, &["No production changes".into()]);
            assert!(result.starts_with(rules));
            assert!(result.contains(brief));
            assert!(result.ends_with("1. No production changes"));
        }
        assert!(crate::prompts::worker::TESTER_RULES
            .contains("leave that test out or mark it ignored/skipped"));
        assert!(crate::prompts::worker::PLANNER_RULES
            .contains("dependencies and a suggested agent kind"));
    }

    #[test]
    fn default_worker_kind_uses_implementer_or_falls_back_to_codex() {
        let dir = tempfile::tempdir().unwrap();
        let db = open_db(dir.path()).unwrap();
        for value in [None, Some(""), Some("invalid"), Some("codex")] {
            assert_eq!(default_worker_kind(&db, value), AgentKind::Codex);
        }
        assert_eq!(default_worker_kind(&db, Some("claude")), AgentKind::Claude);
        assert_eq!(default_worker_kind(&db, Some("gemini")), AgentKind::Gemini);
    }

    #[test]
    fn acceptance_sections_are_numbered_and_optional() {
        let criteria = vec![
            "The command succeeds".into(),
            "Must not delete user files".into(),
        ];
        assert_eq!(
            acceptance_section("## Acceptance criteria", &criteria),
            "\n\n## Acceptance criteria\n1. The command succeeds\n2. Must not delete user files"
        );
        assert_eq!(acceptance_section("Acceptance criteria (check each before approve_task):", &criteria),
            "\n\nAcceptance criteria (check each before approve_task):\n1. The command succeeds\n2. Must not delete user files");
        assert_eq!(acceptance_section("## Acceptance criteria", &[]), "");
        let mixed = crate::core::acceptance::parse(Some(
            r#"["Manual", {"text":"Readable"}, {"text":"Checked", "cmd":"true"}]"#,
        ))
        .unwrap();
        for heading in [
            "## Acceptance criteria",
            "Acceptance criteria (check each before approve_task):",
        ] {
            assert_eq!(
                acceptance_section(heading, &mixed),
                format!("\n\n{heading}\n1. Manual\n2. Readable\n3. Checked (checked by: `true`)")
            );
        }
        let args: DelegateTask = serde_json::from_value(serde_json::json!({
            "title": "Task", "brief": "Original instructions"
        }))
        .unwrap();
        assert!(args.acceptance.is_none());
        assert_eq!(
            format!(
                "{}{}",
                args.brief,
                acceptance_section(
                    "## Acceptance criteria",
                    args.acceptance.as_deref().unwrap_or_default()
                )
            ),
            "Original instructions"
        );
    }

    #[test]
    fn overlaps_only_include_other_open_tasks_and_preserve_the_index() {
        use crate::infra::shell::{must, RunOptions};
        use std::fs;
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().join("repo");
        fs::create_dir(&repo).unwrap();
        let git = |args: &[&str]| {
            must(
                "git",
                args,
                &RunOptions {
                    cwd: Some(&repo),
                    ..Default::default()
                },
            )
            .unwrap()
        };
        git(&["init", "-q", "-b", "main"]);
        git(&["config", "user.email", "t@t"]);
        git(&["config", "user.name", "t"]);
        fs::write(repo.join("shared.txt"), "old").unwrap();
        fs::write(repo.join("deleted.txt"), "old").unwrap();
        git(&["add", "."]);
        git(&["commit", "-qm", "initial"]);
        let base = head(&repo).unwrap();
        fs::write(repo.join("shared.txt"), "staged").unwrap();
        git(&["add", "shared.txt"]);
        fs::write(repo.join("shared.txt"), "unstaged").unwrap();
        fs::remove_file(repo.join("deleted.txt")).unwrap();
        fs::write(repo.join("new.txt"), "untracked").unwrap();
        let index_before = fs::read(repo.join(".git/index")).unwrap();
        let status_before = git(&["status", "--porcelain"]);
        let db = open_db(&temp.path().join("bus")).unwrap();
        for (worker, worktree) in [
            ("codex-1", Some(repo.as_path())),
            ("codex-2", Some(repo.as_path())),
            ("no-worktree", None),
            ("missing", Some(temp.path().join("missing").as_path())),
            ("not-git", Some(temp.path())),
        ] {
            db.execute(
                "INSERT INTO agents(name, role, worktree) VALUES(?, 'worker', ?)",
                rusqlite::params![worker, worktree.map(|path| path.to_string_lossy())],
            )
            .unwrap();
        }
        let task = |worker, base: &str, status| {
            let id = create_task(
                &db,
                &NewTask {
                    title: "Task",
                    brief: "Brief",
                    worker,
                    base,
                    acceptance: None,
                },
            )
            .unwrap();
            update_task(
                &db,
                id,
                &TaskUpdate {
                    status: Some(status),
                    ..Default::default()
                },
            )
            .unwrap();
            get_task(&db, id).unwrap().unwrap()
        };
        let current = task("codex-1", &base, TaskStatus::Done);
        let mut open = Vec::new();
        for &status in OPEN_TASK_STATUSES {
            open.push(task("codex-2", &base, status));
        }
        for status in [
            TaskStatus::Cancelled,
            TaskStatus::Merged,
            TaskStatus::Approved,
        ] {
            task("codex-2", &base, status);
        }
        for worker in ["unknown", "no-worktree", "missing", "not-git"] {
            task(worker, &base, TaskStatus::InProgress);
        }
        task("codex-2", "invalid-base", TaskStatus::InProgress);
        let planner = task("codex-2", &base, TaskStatus::InProgress);
        update_task(
            &db,
            planner.id,
            &TaskUpdate {
                kind: Some("plan".into()),
                ..Default::default()
            },
        )
        .unwrap();
        let files = ["shared.txt", "deleted.txt", "new.txt", "current-only.txt"].map(str::to_owned);
        let others = overlap_tasks(&db, current.id).unwrap();
        drop(db); // Git checks only need owned metadata, even after the connection is closed.
        let actual = overlap_warnings(others, &files);
        let mut expected = String::new();
        for other in open {
            expected.push_str(&format!("\nOverlap with task #{} (codex-2): shared.txt, deleted.txt, new.txt. Merge one first, then request_changes with update_base on the other.", other.id));
        }
        assert_eq!(actual, expected);
        assert_eq!(overlap_warnings(Vec::new(), &[]), "");
        assert_eq!(fs::read(repo.join(".git/index")).unwrap(), index_before);
        assert_eq!(git(&["status", "--porcelain"]), status_before);
    }

    #[test]
    fn wait_formats_only_fresh_events_as_new() {
        let mut t = Task {
            kind: None,
            review_of: None,
            reviewed_tree: None,
            review_result: None,
            stop_reason: None,
            stop_detail: None,
            acceptance: None,
            id: 1,
            title: "Example".into(),
            brief: String::new(),
            worker: "codex-1".into(),
            status: TaskStatus::Done,
            base_commit: String::new(),
            summary: Some("Changed a file".into()),
            feedback: None,
            review_round: 0,
            stall_nudges: 0,
            review_tree: None,
            created_at: String::new(),
            updated_at: String::new(),
        };
        let m = Message {
            id: 1,
            from_agent: "codex-1".into(),
            to_agent: LEAD.into(),
            kind: "task_done".into(),
            task_id: Some(1),
            body: "Changed a file".into(),
            created_at: String::new(),
            delivered_at: None,
            read_at: None,
        };
        assert_eq!(
            wait_report(&[], &[], WAIT_TIMEOUT_SEC, &[]),
            "No tasks are running.\n\n\nStatus:\n(none)"
        );
        assert_eq!(
            wait_report(std::slice::from_ref(&t), std::slice::from_ref(&m), 5, &[]),
            "✔ Task #1 \"Example\" (codex-1) is done and needs review.\nWorker \
            summary:\nChanged a file\n\n\nStatus:\n#1 [done] Example → codex-1 (review \
            round 0)"
        );
        assert_eq!(
            wait_report(std::slice::from_ref(&t), &[], 5, &[]),
            "Still waiting for you: #1 (done). Review or answer them.\n\n\nStatus:\n#1 \
            [done] Example → codex-1 (review round 0)"
        );
        t.status = TaskStatus::InProgress;
        assert!(wait_report(std::slice::from_ref(&t), &[], 5, &[])
            .starts_with("5s passed with no new event."));
        // A worker that has stopped will never report: waiting again is not the next step.
        let stopped = wait_report(std::slice::from_ref(&t), &[], 5, &[1]);
        assert!(
            stopped.starts_with(
                "Nothing will arrive for #1 (codex-1): its worker has stopped. Call \
                restart_worker to relaunch it on the same task, or cancel_task. Until then \
                wait_for_tasks returns at once."
            ),
            "{stopped}"
        );
        assert!(!stopped.contains("passed with no new event"));
        // With another worker still running, the timeout line stays and the stopped one is named.
        let mut running = t.clone();
        running.id = 2;
        running.worker = "codex-2".into();
        let both = wait_report(&[t.clone(), running], &[], 5, &[1]);
        assert!(both.starts_with("5s passed with no new event."), "{both}");
        assert!(both.contains("Nothing will arrive for #1 (codex-1): its worker has stopped."));
        assert!(!both.contains("returns at once"));
        t.status = TaskStatus::Blocked;
        let question = Message {
            kind: "task_blocked".into(),
            body: "Which file?".into(),
            ..m
        };
        assert!(wait_report(&[t], &[question], 5, &[])
            .starts_with("⚠ Task #1 \"Example\" (codex-1) is blocked. Question: Which file?"));
    }
}
