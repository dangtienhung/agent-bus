pub use crate::core::acceptance::Criterion;
pub use crate::core::reviews::ReportReview;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Default, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[schemars(inline)]
pub enum DiffScope {
    #[default]
    Auto,
    Full,
    SinceReview,
}

#[derive(Deserialize, JsonSchema)]
pub struct AmendTask {
    #[schemars(range(min = -9007199254740991_i64, max = 9007199254740991_i64))]
    pub task_id: i64,
    #[schemars(
        description = "Self-contained: what to add or change, and what it replaces",
        length(min = 5)
    )]
    pub note: String,
}

pub const AMEND_TASK_DESCRIPTION: &str =
    "Add or change requirements of a task the worker is still working on (e.g. \
    the user added something). The note is kept with the task (get_task shows \
    it after the brief) and the worker is told. The worker cannot report_done \
    until it has read it. For a task that is already done, use request_changes \
    instead.";

#[derive(Deserialize, JsonSchema)]
pub struct ApproveTask {
    #[schemars(range(min = -9007199254740991_i64, max = 9007199254740991_i64))]
    pub task_id: i64,
    #[serde(default)]
    #[schemars(with = "String")]
    pub commit_message: Option<String>,
    #[serde(default)]
    #[schemars(
        description = "Why this is good to merge: which acceptance criteria you checked and how. Saved in .agent-bus/logs/reviews.jsonl.",
        with = "String"
    )]
    pub rationale: Option<String>,
    #[serde(default = "default_approve_task_merge")]
    pub merge: bool,
    #[serde(default = "default_approve_task_skip_check")]
    #[schemars(
        description = "Do not run the project check (only when its failure is not caused by this task)"
    )]
    pub skip_check: bool,
}

fn default_approve_task_merge() -> bool {
    true
}

fn default_approve_task_skip_check() -> bool {
    false
}

pub const APPROVE_TASK_DESCRIPTION: &str =
    "Approve a finished task: run the project check (if configured), commit the \
    worker's changes on its branch and (by default) merge into the main branch. \
    When the main branch moved, the changes are first moved onto it, so the \
    checks run on the result that is merged. Refuses when a check fails or the \
    merge would conflict. Planner approval accepts the plan without checks, commits or merging.";

#[derive(Deserialize, JsonSchema)]
pub struct CancelTask {
    #[schemars(range(min = -9007199254740991_i64, max = 9007199254740991_i64))]
    pub task_id: i64,
    #[serde(default = "default_cancel_task_reason")]
    pub reason: String,
}

fn default_cancel_task_reason() -> String {
    "".into()
}

pub const CANCEL_TASK_DESCRIPTION: &str =
    "Cancel an open task (e.g. its worker died, or the plan changed). Frees the \
    worker, DISCARDS its uncommitted changes in the worktree, and tells it to \
    stop. Delegate the work again afterwards if it is still needed.";

#[derive(Deserialize, JsonSchema)]
pub struct DelegateTask {
    #[serde(default)]
    #[schemars(
        description = "Task role: implementer (default), planner (read-only plan via report_done), or tester (tests only, normal implementation lifecycle).",
        with = "String"
    )]
    pub role: Option<String>,
    #[serde(default)]
    #[schemars(
        description = "Worker agent for this task: codex, claude, gemini or a generic agent name from agent-bus.toml. Defaults to the named worker kind, then roles.<role>, roles.implementer, or codex. Reuses an idle worker of that kind or starts a new one.",
        with = "String"
    )]
    pub agent: Option<String>,
    #[serde(default)]
    #[schemars(
        description = "Checkable acceptance criteria: strings or objects {text, cmd?}. Commands run in the worker's worktree at report_done and approve_task. Include at least one about what must NOT happen. Shown to the worker and again in get_task_diff.",
        with = "Vec<Criterion>"
    )]
    pub acceptance: Option<Vec<Criterion>>,
    #[schemars(description = "Short task title", length(min = 3))]
    pub title: String,
    #[schemars(
        description = "Full self-contained instructions for the worker",
        length(min = 20)
    )]
    pub brief: String,
    #[serde(default)]
    #[schemars(description = "Existing worker name, e.g. codex-1", with = "String")]
    pub worker: Option<String>,
}

pub const DELEGATE_TASK_DESCRIPTION: &str =
    "Assign a self-contained implementation, read-only planning, or tests-only task to a worker. Omit `worker` to reuse an \
    idle worker, revive a stopped clean worker or spawn a new one (new tmux pane + git worktree). The worker \
    cannot see your conversation: include goal, files, constraints, acceptance \
    criteria and how to test.";

#[derive(Deserialize, JsonSchema)]
pub struct FinishRun {
    pub status: String,
    #[schemars(length(min = 10))]
    pub summary: String,
}

pub const FINISH_RUN_DESCRIPTION: &str =
    "End the unattended run: write .agent-bus/run/report.md and set the run status. succeeded is refused while tasks are open. In PR mode, succeeded pushes the run branch and opens one pull request.";

#[derive(Deserialize, JsonSchema)]
pub struct GetTask {}

pub const GET_TASK_DESCRIPTION: &str =
    "Get your current task (and the lead's review feedback, if any). Call this \
    first and whenever the bus tells you to.";

#[derive(Deserialize, JsonSchema)]
pub struct GetTaskDiff {
    #[schemars(range(min = -9007199254740991_i64, max = 9007199254740991_i64))]
    pub task_id: i64,
    #[serde(default)]
    #[schemars(
        description = "Only return the patch for these paths (as listed, relative to the repo root)",
        with = "Vec<String>"
    )]
    pub files: Option<Vec<String>>,
    #[serde(default = "default_get_task_diff_max_chars")]
    #[schemars(
        description = "Cut the patch after this many characters",
        range(min = 1000, max = 400000)
    )]
    pub max_chars: i64,
    #[serde(default = "default_get_task_diff_scope")]
    #[schemars(
        description = "auto = since_review when the task has been reviewed before, else full"
    )]
    pub scope: DiffScope,
}

fn default_get_task_diff_max_chars() -> i64 {
    60000
}

fn default_get_task_diff_scope() -> DiffScope {
    DiffScope::Auto
}

pub const GET_TASK_DIFF_DESCRIPTION: &str =
    "Show a task's changes (new files included). Lists the changed files with \
    line counts; small diffs come inline, larger ones only as the list: then \
    call again with `files` for the patches you need. After request_changes, \
    the default scope shows only what changed since your last review; use scope \
    'full' for everything since the task began. Planner tasks show their plan summary with no diff or merge check.";

#[derive(Deserialize, JsonSchema)]
pub struct ListStatus {}

pub const LIST_STATUS_DESCRIPTION: &str = "List agents and recent tasks with their status.";

#[derive(Deserialize, JsonSchema)]
pub struct PeekWorker {
    pub worker: String,
    #[serde(default = "default_peek_worker_lines")]
    #[schemars(range(min = 10, max = 400))]
    pub lines: i64,
}

fn default_peek_worker_lines() -> i64 {
    60
}

pub const PEEK_WORKER_DESCRIPTION: &str =
    "Read the last lines of a worker's terminal (tmux pane) to check progress.";

#[derive(Deserialize, JsonSchema)]
pub struct ReadInbox {}

pub const READ_INBOX_DESCRIPTION: &str = "Read (and mark as read) your unread messages.";

#[derive(Default, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[schemars(inline)]
pub enum BlockedReason {
    #[default]
    Question,
    Environment,
    Scope,
}

impl BlockedReason {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Question => "question",
            Self::Environment => "environment",
            Self::Scope => "scope",
        }
    }
}

#[derive(Default, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[schemars(inline)]
pub enum ReportOutcome {
    #[default]
    Completed,
    Partial,
    NoChange,
}

impl ReportOutcome {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Partial => "partial",
            Self::NoChange => "no_change",
        }
    }
}

#[derive(Deserialize, JsonSchema)]
pub struct ReportBlocked {
    #[schemars(range(min = -9007199254740991_i64, max = 9007199254740991_i64))]
    pub task_id: i64,
    #[schemars(length(min = 5))]
    pub question: String,
    #[serde(default)]
    #[schemars(
        description = "question (default): needs an answer; environment: tool, dependency, permission or network failure you cannot fix; scope: changes outside the brief or a contradiction with the code."
    )]
    pub reason: BlockedReason,
}

pub const REPORT_BLOCKED_DESCRIPTION: &str =
    "Ask the lead a question / report a blocker for your task, then stop and wait for the answer.";

#[derive(Deserialize, JsonSchema)]
pub struct ReportDone {
    #[schemars(range(min = -9007199254740991_i64, max = 9007199254740991_i64))]
    pub task_id: i64,
    #[schemars(length(min = 10))]
    pub summary: String,
    #[schemars(length(min = 1))]
    pub verification: String,
    #[serde(default)]
    #[schemars(
        description = "completed (default): finished the task; partial: work remains, described in remaining (at least 10 characters); no_change: already satisfied or not reproducible, with no file changes from the task base. Planner tasks cannot use no_change."
    )]
    pub outcome: ReportOutcome,
    #[serde(default)]
    #[schemars(
        description = "What is left undone and why; required with at least 10 characters after trimming whitespace for a partial outcome.",
        with = "String"
    )]
    pub remaining: Option<String>,
}

pub const REPORT_DONE_DESCRIPTION: &str =
    "Tell the lead you finished the task. Include files changed, key decisions, \
    open issues, and verification with the exact commands run and their last output lines. \
    Runs the project check before reporting; fix failures and call report_done again. Planner tasks skip checks and report a read-only plan in summary.";

#[derive(Deserialize, JsonSchema)]
pub struct RequestChanges {
    #[schemars(range(min = -9007199254740991_i64, max = 9007199254740991_i64))]
    pub task_id: i64,
    #[schemars(length(min = 10))]
    pub feedback: String,
    #[serde(default = "default_request_changes_update_base")]
    #[schemars(description = "Move the worker's changes onto the latest main branch first")]
    pub update_base: bool,
}

fn default_request_changes_update_base() -> bool {
    false
}

pub const REQUEST_CHANGES_DESCRIPTION: &str =
    "Send review feedback to the worker and ask it to fix the task. Be concrete \
    and numbered. With update_base, the bus first moves the worker's changes \
    onto the latest main branch (when get_task_diff reports a conflict); \
    conflicting files get conflict markers and the worker is told to resolve \
    them. A call with update_base does not use a review round. Planner tasks allow feedback but refuse update_base.";

#[derive(Deserialize, JsonSchema)]
pub struct SendMessage {
    pub to: String,
    #[schemars(length(min = 1))]
    pub text: String,
    #[serde(default)]
    #[schemars(range(min = -9007199254740991_i64, max = 9007199254740991_i64), with = "i64")]
    pub task_id: Option<i64>,
}

pub const SEND_MESSAGE_DESCRIPTION: &str =
    "Send a chat message to another agent ('lead' or a worker name such as codex-1).";

#[derive(Deserialize, JsonSchema)]
pub struct RestartWorker {
    pub worker: String,
    #[serde(default)]
    #[schemars(with = "String")]
    pub codex_args: Option<String>,
}

pub const RESTART_WORKER_DESCRIPTION: &str =
    "Relaunch a worker in the same pane when available, keeping its worktree, branch, changes and open task. Optional codex_args updates the session config for every later worker launch; an empty string clears extra arguments.";

#[derive(Deserialize, JsonSchema)]
pub struct StopWorker {
    pub worker: String,
    #[serde(default = "default_stop_worker_remove_worktree")]
    pub remove_worktree: bool,
}

fn default_stop_worker_remove_worktree() -> bool {
    false
}

pub const STOP_WORKER_DESCRIPTION: &str =
    "Close a worker's pane. Optionally remove its worktree (and branch if fully merged).";

#[derive(Deserialize, JsonSchema)]
pub struct WaitForTasks {
    #[serde(default)]
    #[schemars(
        description = "Only watch these tasks (default: all active tasks)",
        with = "Vec<i64>"
    )]
    pub task_ids: Option<Vec<i64>>,
    #[serde(default = "default_wait_for_tasks_timeout_sec")]
    #[schemars(range(min = 5, max = 1500))]
    pub timeout_sec: i64,
}

fn default_wait_for_tasks_timeout_sec() -> i64 {
    super::lead_tools::WAIT_TIMEOUT_SEC
}

pub const WAIT_FOR_TASKS_DESCRIPTION: &str =
    "Block until at least one task needs you (status done or blocked), a worker \
    sends a message or stops, or the timeout passes. Returns immediately if \
    something is already waiting. Call again after a timeout. The short default \
    timeout lets you see messages the user typed while you were waiting: handle \
    them before waiting again.";

#[derive(Deserialize, JsonSchema)]
pub struct RequestReview {
    #[schemars(range(min = -9007199254740991_i64, max = 9007199254740991_i64))]
    pub task_id: i64,
    #[serde(default)]
    #[schemars(with = "String")]
    pub focus: Option<String>,
    #[serde(default)]
    #[schemars(with = "String")]
    pub agent: Option<String>,
    #[serde(default)]
    #[schemars(with = "String")]
    pub worker: Option<String>,
}

pub const REQUEST_REVIEW_DESCRIPTION: &str =
    "Ask another worker to review a done implementation task's exact snapshot without editing it. Agent accepts codex, claude, gemini or a generic agent name from agent-bus.toml. Defaults to roles.reviewer, then Claude for Codex/Gemini/generic implementations or Codex for Claude implementations. The lead still decides whether to approve or request changes.";

pub const REPORT_REVIEW_DESCRIPTION: &str =
    "Report your current read-only review task with a verdict, verified findings, and test evidence. Refuses and discards any edits to the reviewed snapshot. Use report_done for implementation tasks.";
