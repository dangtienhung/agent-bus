use rusqlite::{params, params_from_iter, types::Value, Connection, OptionalExtension, Row};
use std::path::{Path, PathBuf};

pub type Db = Connection;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentStatus {
    Busy,
    Idle,
    Stopped,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskStatus {
    Assigned,
    InProgress,
    Done,
    Blocked,
    ChangesRequested,
    Approved,
    Merged,
    Cancelled,
    Reviewed,
}

impl AgentStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Busy => "busy",
            Self::Idle => "idle",
            Self::Stopped => "stopped",
        }
    }
    pub fn parse(s: &str) -> anyhow::Result<Self> {
        match s {
            "busy" => Ok(Self::Busy),
            "idle" => Ok(Self::Idle),
            "stopped" => Ok(Self::Stopped),
            _ => anyhow::bail!("Invalid AgentStatus '{s}'."),
        }
    }
}

impl TaskStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Assigned => "assigned",
            Self::InProgress => "in_progress",
            Self::Done => "done",
            Self::Blocked => "blocked",
            Self::ChangesRequested => "changes_requested",
            Self::Approved => "approved",
            Self::Merged => "merged",
            Self::Cancelled => "cancelled",
            Self::Reviewed => "reviewed",
        }
    }
    pub fn parse(s: &str) -> anyhow::Result<Self> {
        match s {
            "assigned" => Ok(Self::Assigned),
            "in_progress" => Ok(Self::InProgress),
            "done" => Ok(Self::Done),
            "blocked" => Ok(Self::Blocked),
            "changes_requested" => Ok(Self::ChangesRequested),
            "approved" => Ok(Self::Approved),
            "merged" => Ok(Self::Merged),
            "cancelled" => Ok(Self::Cancelled),
            "reviewed" => Ok(Self::Reviewed),
            _ => anyhow::bail!("Invalid TaskStatus '{s}'."),
        }
    }
}

pub const OPEN_TASK_STATUSES: &[TaskStatus] = &[
    TaskStatus::Assigned,
    TaskStatus::InProgress,
    TaskStatus::Done,
    TaskStatus::Blocked,
    TaskStatus::ChangesRequested,
]; // assigned, in_progress, done, blocked, changes_requested
pub const WORKING_TASK_STATUSES: &[TaskStatus] = &[
    TaskStatus::Assigned,
    TaskStatus::InProgress,
    TaskStatus::ChangesRequested,
]; // assigned, in_progress, changes_requested
pub const TASK_NOTICE_KINDS: &[&str] = &[
    "task_assigned",
    "changes_requested",
    "reminder",
    "task_amended",
];

#[derive(Debug, Clone)]
pub struct Agent {
    pub kind: Option<String>,
    pub name: String,
    pub role: String,
    pub pane_id: Option<String>,
    pub worktree: Option<String>,
    pub branch: Option<String>,
    pub status: AgentStatus,
    pub current_task: Option<i64>,
    pub last_output: Option<String>,
    pub launched_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}
#[derive(Debug, Clone)]
pub struct Task {
    pub kind: Option<String>,
    pub review_of: Option<i64>,
    pub reviewed_tree: Option<String>,
    pub review_result: Option<String>,
    pub stop_reason: Option<String>,
    pub stop_detail: Option<String>,
    pub acceptance: Option<String>,
    pub id: i64,
    pub title: String,
    pub brief: String,
    pub worker: String,
    pub status: TaskStatus,
    pub base_commit: String,
    pub summary: Option<String>,
    pub feedback: Option<String>,
    pub review_round: i64,
    pub stall_nudges: i64,
    pub review_tree: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}
#[derive(Debug, Clone)]
pub struct Message {
    pub id: i64,
    pub from_agent: String,
    pub to_agent: String,
    pub kind: String,
    pub task_id: Option<i64>,
    pub body: String,
    pub created_at: String,
    pub delivered_at: Option<String>,
    pub read_at: Option<String>,
}

impl Task {
    pub fn status_with_reason(&self) -> String {
        match self.stop_reason.as_deref() {
            Some(reason) if !matches!(reason, "completed" | "cancelled") => format!(
                "{} ({})",
                self.status.as_str(),
                reason.strip_prefix("blocked:").unwrap_or(reason)
            ),
            _ => self.status.as_str().into(),
        }
    }

    pub fn stop_description(&self) -> String {
        self.stop_reason
            .as_ref()
            .map(|reason| {
                let mut description = format!("\nStop reason: {reason}");
                if let Some(detail) = &self.stop_detail {
                    description.push_str(&format!("\nRemaining: {detail}"));
                }
                description
            })
            .unwrap_or_default()
    }

    pub fn partial_approval_note(&self) -> String {
        if self.stop_reason.as_deref() == Some("partial") {
            format!(
                "\nNote: the worker reported a partial outcome: {}",
                self.stop_detail.as_deref().unwrap_or_default()
            )
        } else {
            String::new()
        }
    }

    pub fn is_read_only(&self) -> bool {
        matches!(self.kind.as_deref(), Some("review" | "plan"))
    }
}

#[derive(Default)]
pub struct TaskQuery<'a> {
    pub statuses: &'a [TaskStatus],
    pub newest_first: bool,
    pub limit: Option<u32>,
}
pub struct NewTask<'a> {
    pub acceptance: Option<&'a [super::acceptance::Criterion]>,
    pub title: &'a str,
    pub brief: &'a str,
    pub worker: &'a str,
    pub base: &'a str,
}
/// Only the fields that are Some are written (plus updated_at). Option<Option<_>> writes NULL with Some(None).
#[derive(Default)]
pub struct TaskUpdate {
    pub kind: Option<String>,
    pub review_of: Option<i64>,
    pub reviewed_tree: Option<String>,
    pub review_result: Option<String>,
    pub stop_reason: Option<Option<String>>,
    pub stop_detail: Option<Option<String>>,
    pub status: Option<TaskStatus>,
    pub base_commit: Option<String>,
    pub summary: Option<Option<String>>,
    pub feedback: Option<Option<String>>,
    pub review_round: Option<i64>,
    pub stall_nudges: Option<i64>,
    pub review_tree: Option<Option<String>>,
}
pub struct NewMessage<'a> {
    pub from: &'a str,
    pub to: &'a str,
    pub kind: &'a str,
    pub task_id: Option<i64>,
    pub body: &'a str,
}
#[derive(Default)]
pub struct UnreadFilter<'a> {
    pub exclude_kinds: &'a [&'a str],
    pub kind: Option<&'a str>,
    pub task_id: Option<i64>,
}

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS agents (
  name TEXT PRIMARY KEY,
  role TEXT NOT NULL,
  kind TEXT,
  pane_id TEXT,
  worktree TEXT,
  branch TEXT,
  status TEXT NOT NULL DEFAULT 'busy',
  current_task INTEGER,
  last_output TEXT,
  launched_at TEXT,
  created_at TEXT NOT NULL DEFAULT (datetime('now')),
  updated_at TEXT NOT NULL DEFAULT (datetime('now'))
);
CREATE TABLE IF NOT EXISTS tasks (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  title TEXT NOT NULL,
  brief TEXT NOT NULL,
  worker TEXT NOT NULL,
  status TEXT NOT NULL,
  base_commit TEXT NOT NULL,
  summary TEXT,
  feedback TEXT,
  review_round INTEGER NOT NULL DEFAULT 0,
  stall_nudges INTEGER NOT NULL DEFAULT 0,
  review_tree TEXT,
  kind TEXT,
  review_of INTEGER,
  reviewed_tree TEXT,
  review_result TEXT,
  stop_reason TEXT,
  stop_detail TEXT,
  acceptance TEXT,
  created_at TEXT NOT NULL DEFAULT (datetime('now')),
  updated_at TEXT NOT NULL DEFAULT (datetime('now'))
);
CREATE TABLE IF NOT EXISTS messages (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  from_agent TEXT NOT NULL,
  to_agent TEXT NOT NULL,
  kind TEXT NOT NULL,
  task_id INTEGER,
  body TEXT NOT NULL,
  created_at TEXT NOT NULL DEFAULT (datetime('now')),
  delivered_at TEXT,
  read_at TEXT
);
CREATE INDEX IF NOT EXISTS idx_msg_to ON messages(to_agent, delivered_at, read_at);
"#;
const COLUMNS_ADDED: &[(&str, &str, &str)] = &[
    ("tasks", "review_tree", "TEXT"),
    ("agents", "launched_at", "TEXT"),
    ("tasks", "acceptance", "TEXT"),
    ("agents", "kind", "TEXT"),
    ("tasks", "kind", "TEXT"),
    ("tasks", "review_of", "INTEGER"),
    ("tasks", "reviewed_tree", "TEXT"),
    ("tasks", "review_result", "TEXT"),
    ("tasks", "stop_reason", "TEXT"),
    ("tasks", "stop_detail", "TEXT"),
];

/// $AGENT_BUS_DIR or the error "AGENT_BUS_DIR is not set. Start agents through `agent-bus up`."
pub fn bus_dir() -> anyhow::Result<PathBuf> {
    std::env::var_os("AGENT_BUS_DIR")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| {
            anyhow::anyhow!("AGENT_BUS_DIR is not set. Start agents through `agent-bus up`.")
        })
}
/// mkdir -p, open bus.db, WAL, busy_timeout 10000, SCHEMA, migrate (tolerate "duplicate column").
pub fn open_db(dir: &Path) -> anyhow::Result<Db> {
    std::fs::create_dir_all(dir)?;
    let db = Connection::open(dir.join("bus.db"))?;
    db.pragma_update(None, "journal_mode", "WAL")?;
    db.pragma_update(None, "busy_timeout", 10000)?;
    db.execute_batch(SCHEMA)?;
    for (table, column, sql_type) in COLUMNS_ADDED {
        let mut statement = db.prepare(&format!("PRAGMA table_info({table})"))?;
        let columns = statement
            .query_map([], |row| row.get::<_, String>(1))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if columns.iter().any(|name| name == column) {
            continue;
        }
        if let Err(error) = db.execute_batch(&format!(
            "ALTER TABLE {table} ADD COLUMN {column} {sql_type}"
        )) {
            if !error
                .to_string()
                .to_lowercase()
                .contains("duplicate column")
            {
                return Err(error.into());
            }
        }
    }
    Ok(db)
}
pub fn get_meta(db: &Db, key: &str) -> anyhow::Result<Option<String>> {
    Ok(db
        .query_row("SELECT value FROM meta WHERE key = ?", [key], |row| {
            row.get(0)
        })
        .optional()?)
}
pub fn require_meta(db: &Db, key: &str) -> anyhow::Result<String> {
    get_meta(db, key)?
        .ok_or_else(|| anyhow::anyhow!("Missing meta '{key}'. Run `agent-bus up` again."))
}
pub fn set_meta(db: &Db, key: &str, value: &str) -> anyhow::Result<()> {
    db.execute("INSERT INTO meta(key, value) VALUES(?, ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value", params![key, value])?;
    Ok(())
}
pub fn get_agent(db: &Db, name: &str) -> anyhow::Result<Option<Agent>> {
    Ok(db
        .query_row("SELECT * FROM agents WHERE name = ?", [name], agent_row)
        .optional()?)
}
pub fn list_agents(db: &Db) -> anyhow::Result<Vec<Agent>> {
    let mut statement = db.prepare("SELECT * FROM agents ORDER BY role, created_at")?;
    let rows = statement
        .query_map([], agent_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}
pub fn set_agent_status(db: &Db, name: &str, status: AgentStatus) -> anyhow::Result<()> {
    db.execute(
        "UPDATE agents SET status = ?, updated_at = datetime('now') WHERE name = ?",
        params![status.as_str(), name],
    )?;
    Ok(())
}
pub fn set_current_task(db: &Db, name: &str, task_id: Option<i64>) -> anyhow::Result<()> {
    db.execute(
        "UPDATE agents SET current_task = ?, updated_at = datetime('now') WHERE name = ?",
        params![task_id, name],
    )?;
    Ok(())
}
pub fn get_task(db: &Db, id: i64) -> anyhow::Result<Option<Task>> {
    Ok(db
        .query_row("SELECT * FROM tasks WHERE id = ?", [id], task_row)
        .optional()?)
}
pub fn list_tasks(db: &Db, q: &TaskQuery) -> anyhow::Result<Vec<Task>> {
    let where_clause = if q.statuses.is_empty() {
        String::new()
    } else {
        format!(
            "WHERE status IN ({})",
            vec!["?"; q.statuses.len()].join(",")
        )
    };
    let order = if q.newest_first { "DESC" } else { "ASC" };
    let limit = q
        .limit
        .filter(|n| *n != 0)
        .map(|n| format!("LIMIT {n}"))
        .unwrap_or_default();
    let mut statement = db.prepare(&format!(
        "SELECT * FROM tasks {where_clause} ORDER BY id {order} {limit}"
    ))?;
    let rows = statement
        .query_map(
            params_from_iter(q.statuses.iter().map(|s| s.as_str())),
            task_row,
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}
pub fn task_reviews(db: &Db, task_id: i64) -> anyhow::Result<Vec<Task>> {
    Ok(db
        .prepare("SELECT * FROM tasks WHERE kind = 'review' AND review_of = ? ORDER BY id DESC")?
        .query_map([task_id], task_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?)
}

pub fn create_task(db: &Db, t: &NewTask) -> anyhow::Result<i64> {
    let acceptance = t
        .acceptance
        .filter(|items| !items.is_empty())
        .map(serde_json::to_string)
        .transpose()?;
    db.execute("INSERT INTO tasks(title, brief, worker, status, base_commit, acceptance) VALUES(?, ?, ?, 'assigned', ?, ?)", params![t.title, t.brief, t.worker, t.base, acceptance])?;
    Ok(db.last_insert_rowid())
}
pub fn update_task(db: &Db, id: i64, u: &TaskUpdate) -> anyhow::Result<()> {
    let mut fields: Vec<(&str, Value)> = Vec::new();
    for (name, value) in [
        ("kind", &u.kind),
        ("reviewed_tree", &u.reviewed_tree),
        ("review_result", &u.review_result),
    ] {
        if let Some(value) = value {
            fields.push((name, value.clone().into()));
        }
    }
    for (name, value) in [
        ("stop_reason", &u.stop_reason),
        ("stop_detail", &u.stop_detail),
    ] {
        if let Some(value) = value {
            fields.push((name, value.clone().map(Value::Text).unwrap_or(Value::Null)));
        }
    }
    if let Some(value) = u.review_of {
        fields.push(("review_of", value.into()));
    }
    if let Some(v) = u.status {
        fields.push(("status", v.as_str().to_owned().into()));
    }
    if let Some(v) = &u.base_commit {
        fields.push(("base_commit", v.clone().into()));
    }
    if let Some(v) = &u.summary {
        fields.push(("summary", v.clone().map(Value::Text).unwrap_or(Value::Null)));
    }
    if let Some(v) = &u.feedback {
        fields.push((
            "feedback",
            v.clone().map(Value::Text).unwrap_or(Value::Null),
        ));
    }
    if let Some(v) = u.review_round {
        fields.push(("review_round", v.into()));
    }
    if let Some(v) = u.stall_nudges {
        fields.push(("stall_nudges", v.into()));
    }
    if let Some(v) = &u.review_tree {
        fields.push((
            "review_tree",
            v.clone().map(Value::Text).unwrap_or(Value::Null),
        ));
    }
    if fields.is_empty() {
        return Ok(());
    }
    let sets = fields
        .iter()
        .map(|(key, _)| format!("{key} = ?"))
        .collect::<Vec<_>>()
        .join(", ");
    let values = fields
        .into_iter()
        .map(|(_, v)| v)
        .chain(std::iter::once(Value::Integer(id)));
    db.execute(
        &format!("UPDATE tasks SET {sets}, updated_at = datetime('now') WHERE id = ?"),
        params_from_iter(values),
    )?;
    Ok(())
}
/// A lead message is fresh direction for the worker: a blocked task named by `task_id` goes
/// back to in progress, and the reminder count of the task the message is about (or, with no
/// `task_id`, the recipient's current task) starts again. Without that, a worker that already
/// stalled once would end later turns without reporting and nobody would be told.
pub fn resume_after_lead_message(db: &Db, to: &str, task_id: Option<i64>) -> anyhow::Result<()> {
    let named = task_id.filter(|id| *id != 0);
    let id = match named {
        Some(id) => Some(id),
        None => get_agent(db, to)?.and_then(|a| a.current_task.filter(|id| *id != 0)),
    };
    let Some(t) = id.map(|id| get_task(db, id)).transpose()?.flatten() else {
        return Ok(());
    };
    let unblock = named.is_some() && t.status == TaskStatus::Blocked;
    if unblock || WORKING_TASK_STATUSES.contains(&t.status) {
        update_task(
            db,
            t.id,
            &TaskUpdate {
                status: unblock.then_some(TaskStatus::InProgress),
                stop_reason: unblock.then_some(None),
                stop_detail: unblock.then_some(None),
                stall_nudges: Some(0),
                ..Default::default()
            },
        )?;
    }
    Ok(())
}
pub fn post_message(db: &Db, m: &NewMessage) -> anyhow::Result<i64> {
    db.execute(
        "INSERT INTO messages(from_agent, to_agent, kind, task_id, body, created_at) VALUES(?, ?, ?, ?, ?, strftime('%Y-%m-%d %H:%M:%f', 'now'))",
        params![m.from, m.to, m.kind, m.task_id, m.body],
    )?;
    Ok(db.last_insert_rowid())
}
pub fn undelivered(db: &Db, to: &str) -> anyhow::Result<Vec<Message>> {
    let mut statement = db.prepare(
        "SELECT * FROM messages WHERE to_agent = ? AND delivered_at IS NULL ORDER BY id",
    )?;
    let rows = statement
        .query_map([to], message_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}
pub fn mark_delivered(db: &Db, ids: &[i64]) -> anyhow::Result<()> {
    message_transaction(db, || {
        let mut statement = db.prepare("UPDATE messages SET delivered_at = datetime('now') WHERE id = ? AND delivered_at IS NULL")?;
        for id in ids {
            statement.execute([id])?;
        }
        Ok(())
    })
}
/// Undo `mark_delivered` for notices that never reached the pane; read messages stay as they are.
pub fn unmark_delivered(db: &Db, ids: &[i64]) -> anyhow::Result<()> {
    message_transaction(db, || {
        let mut statement =
            db.prepare("UPDATE messages SET delivered_at = NULL WHERE id = ? AND read_at IS NULL")?;
        for id in ids {
            statement.execute([id])?;
        }
        Ok(())
    })
}
pub fn mark_task_notices_read(db: &Db, to: &str, task_id: i64) -> anyhow::Result<()> {
    let sql = format!("UPDATE messages SET read_at = datetime('now'), delivered_at = COALESCE(delivered_at, datetime('now'))
     WHERE to_agent = ? AND task_id = ? AND kind IN ({}) AND read_at IS NULL", vec!["?"; TASK_NOTICE_KINDS.len()].join(","));
    let values = [Value::Text(to.into()), Value::Integer(task_id)]
        .into_iter()
        .chain(TASK_NOTICE_KINDS.iter().map(|s| Value::Text((*s).into())));
    db.execute(&sql, params_from_iter(values))?;
    Ok(())
}
pub fn task_messages(db: &Db, to: &str, kind: &str, task_id: i64) -> anyhow::Result<Vec<Message>> {
    let mut statement = db.prepare(
        "SELECT * FROM messages WHERE to_agent = ? AND kind = ? AND task_id = ? ORDER BY id",
    )?;
    let rows = statement
        .query_map(params![to, kind, task_id], message_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}
pub fn has_message(db: &Db, to: &str, kind: &str, task_id: i64) -> anyhow::Result<bool> {
    Ok(db
        .query_row(
            "SELECT 1 FROM messages WHERE to_agent = ? AND kind = ? AND task_id = ? LIMIT 1",
            params![to, kind, task_id],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}
/// Missing launch times on old databases retain the once-per-task guard.
pub fn has_message_since(
    db: &Db,
    to: &str,
    kind: &str,
    task_id: i64,
    since: Option<&str>,
) -> anyhow::Result<bool> {
    let Some(since) = since else {
        return has_message(db, to, kind, task_id);
    };
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM messages WHERE to_agent = ? AND kind = ? AND task_id = ? AND julianday(created_at) >= julianday(?))",
        params![to, kind, task_id, since], |row| row.get(0),
    )?)
}

pub const DEFAULT_STARTUP_STALL_SEC: i64 = 90;
pub const DEFAULT_WORKER_SILENT_SEC: i64 = 600;

/// Only assigned tasks can stall at startup; a restart resets the age.
pub fn startup_stall_age(db: &Db, task_id: i64) -> anyhow::Result<Option<i64>> {
    let threshold = get_meta(db, "startup_stall_sec")?
        .map(|s| s.parse::<i64>())
        .transpose()?
        .unwrap_or(DEFAULT_STARTUP_STALL_SEC);
    if threshold == 0 {
        return Ok(None);
    }
    Ok(db.query_row(
        "SELECT strftime('%s','now') - strftime('%s', MAX(t.created_at, COALESCE(a.launched_at, t.created_at))) AS age
         FROM tasks t JOIN agents a ON a.name = t.worker
         WHERE t.id = ? AND t.status = 'assigned' AND a.status != 'stopped' AND age > ?",
        params![task_id, threshold], |row| row.get(0),
    ).optional()?)
}

pub fn count_unread(db: &Db, to: &str, f: &UnreadFilter) -> anyhow::Result<i64> {
    let mut conditions = vec!["to_agent = ?".to_owned(), "read_at IS NULL".to_owned()];
    let mut values = vec![Value::Text(to.into())];
    if !f.exclude_kinds.is_empty() {
        conditions.push(format!(
            "kind NOT IN ({})",
            vec!["?"; f.exclude_kinds.len()].join(",")
        ));
        values.extend(f.exclude_kinds.iter().map(|s| Value::Text((*s).into())));
    }
    if let Some(kind) = f.kind {
        conditions.push("kind = ?".into());
        values.push(Value::Text(kind.into()));
    }
    if let Some(id) = f.task_id {
        conditions.push("task_id = ?".into());
        values.push(Value::Integer(id));
    }
    Ok(db.query_row(
        &format!(
            "SELECT COUNT(*) AS n FROM messages WHERE {}",
            conditions.join(" AND ")
        ),
        params_from_iter(values),
        |row| row.get(0),
    )?)
}
pub fn read_inbox(db: &Db, to: &str) -> anyhow::Result<Vec<Message>> {
    let mut statement =
        db.prepare("SELECT * FROM messages WHERE to_agent = ? AND read_at IS NULL ORDER BY id")?;
    let rows = statement
        .query_map([to], message_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    message_transaction(db, || {
        let mut statement = db.prepare("UPDATE messages SET read_at = datetime('now'), delivered_at = COALESCE(delivered_at, datetime('now')) WHERE id = ?")?;
        for message in &rows {
            statement.execute([message.id])?;
        }
        Ok(())
    })?;
    Ok(rows)
}

// SAVEPOINT also composes with deliver's BEGIN IMMEDIATE transaction.
fn message_transaction(db: &Db, action: impl FnOnce() -> anyhow::Result<()>) -> anyhow::Result<()> {
    db.execute_batch("SAVEPOINT agent_bus_messages")?;
    let result = action().and_then(|()| {
        db.execute_batch("RELEASE agent_bus_messages")?;
        Ok(())
    });
    if result.is_err() {
        let _ = db.execute_batch("ROLLBACK TO agent_bus_messages; RELEASE agent_bus_messages");
    }
    result
}

fn agent_row(row: &Row<'_>) -> rusqlite::Result<Agent> {
    Ok(Agent {
        kind: row.get("kind")?,
        name: row.get("name")?,
        role: row.get("role")?,
        pane_id: row.get("pane_id")?,
        worktree: row.get("worktree")?,
        branch: row.get("branch")?,
        status: AgentStatus::parse(&row.get::<_, String>("status")?).map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(
                row.as_ref().column_index("status").unwrap_or(0),
                rusqlite::types::Type::Text,
                e.into(),
            )
        })?,
        current_task: row.get("current_task")?,
        last_output: row.get("last_output")?,
        launched_at: row.get("launched_at")?,
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
    })
}

fn task_row(row: &Row<'_>) -> rusqlite::Result<Task> {
    Ok(Task {
        kind: row.get("kind")?,
        review_of: row.get("review_of")?,
        reviewed_tree: row.get("reviewed_tree")?,
        review_result: row.get("review_result")?,
        stop_reason: row.get("stop_reason")?,
        stop_detail: row.get("stop_detail")?,
        acceptance: row.get("acceptance")?,
        id: row.get("id")?,
        title: row.get("title")?,
        brief: row.get("brief")?,
        worker: row.get("worker")?,
        status: TaskStatus::parse(&row.get::<_, String>("status")?).map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(
                row.as_ref().column_index("status").unwrap_or(0),
                rusqlite::types::Type::Text,
                e.into(),
            )
        })?,
        base_commit: row.get("base_commit")?,
        summary: row.get("summary")?,
        feedback: row.get("feedback")?,
        review_round: row.get("review_round")?,
        stall_nudges: row.get("stall_nudges")?,
        review_tree: row.get("review_tree")?,
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
    })
}

fn message_row(row: &Row<'_>) -> rusqlite::Result<Message> {
    Ok(Message {
        id: row.get("id")?,
        from_agent: row.get("from_agent")?,
        to_agent: row.get("to_agent")?,
        kind: row.get("kind")?,
        task_id: row.get("task_id")?,
        body: row.get("body")?,
        created_at: row.get("created_at")?,
        delivered_at: row.get("delivered_at")?,
        read_at: row.get("read_at")?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn lead_messages_restart_reminders_and_unblock_only_the_named_task() {
        let dir = tempfile::tempdir().unwrap();
        let db = open_db(dir.path()).unwrap();
        db.execute(
            "INSERT INTO agents(name, role, status) VALUES('codex-1', 'worker', 'idle')",
            [],
        )
        .unwrap();
        let id = create_task(
            &db,
            &NewTask {
                acceptance: None,
                title: "Stalled",
                brief: "Work",
                worker: "codex-1",
                base: "abc",
            },
        )
        .unwrap();
        set_current_task(&db, "codex-1", Some(id)).unwrap();
        let set = |status: TaskStatus| {
            update_task(
                &db,
                id,
                &TaskUpdate {
                    status: Some(status),
                    stall_nudges: Some(3),
                    ..Default::default()
                },
            )
            .unwrap();
        };
        let state = || {
            let t = get_task(&db, id).unwrap().unwrap();
            (t.status, t.stall_nudges)
        };
        // A stalled worker that the lead nudges must be reminded and reported again.
        for task_id in [Some(id), None, Some(0)] {
            for status in WORKING_TASK_STATUSES {
                set(*status);
                resume_after_lead_message(&db, "codex-1", task_id).unwrap();
                assert_eq!(state(), (*status, 0));
            }
        }
        set(TaskStatus::Blocked);
        resume_after_lead_message(&db, "codex-1", None).unwrap();
        assert_eq!(state(), (TaskStatus::Blocked, 3));
        resume_after_lead_message(&db, "codex-1", Some(id)).unwrap();
        assert_eq!(state(), (TaskStatus::InProgress, 0));
        // Closed tasks and unknown recipients or tasks are left alone.
        for status in [TaskStatus::Done, TaskStatus::Merged, TaskStatus::Cancelled] {
            set(status);
            resume_after_lead_message(&db, "codex-1", Some(id)).unwrap();
            assert_eq!(state(), (status, 3));
        }
        resume_after_lead_message(&db, "missing", None).unwrap();
        resume_after_lead_message(&db, "codex-1", Some(999)).unwrap();
        assert_eq!(state(), (TaskStatus::Cancelled, 3));
    }

    #[test]
    fn migrate_adds_worker_kind_and_preserves_legacy_codex() {
        use crate::core::adapters::AgentKind;
        let dir = tempfile::tempdir().unwrap();
        let old = Connection::open(dir.path().join("bus.db")).unwrap();
        old.execute_batch(&SCHEMA.replace("  kind TEXT,\n", ""))
            .unwrap();
        old.execute(
            "INSERT INTO agents(name, role) VALUES('codex-1', 'worker')",
            [],
        )
        .unwrap();
        drop(old);
        let db = open_db(dir.path()).unwrap();
        let legacy = get_agent(&db, "codex-1").unwrap().unwrap();
        assert!(legacy.kind.is_none());
        assert!(AgentKind::Codex.matches(&legacy));
        assert!(!AgentKind::Claude.matches(&legacy));
        db.execute(
            "INSERT INTO agents(name, role, kind) VALUES('claude-1', 'worker', 'claude')",
            [],
        )
        .unwrap();
        drop(db);
        let db = open_db(dir.path()).unwrap();
        let claude = get_agent(&db, "claude-1").unwrap().unwrap();
        assert_eq!(claude.kind.as_deref(), Some("claude"));
        assert!(AgentKind::Claude.matches(&claude));
        assert!(get_agent(&db, "codex-1").unwrap().unwrap().kind.is_none());
    }

    #[test]
    fn acceptance_migrates_and_stores_json_or_null() {
        let dir = tempfile::tempdir().unwrap();
        let old = Connection::open(dir.path().join("bus.db")).unwrap();
        old.execute_batch(&SCHEMA.replace("  acceptance TEXT,\n", ""))
            .unwrap();
        old.execute("INSERT INTO tasks(title, brief, worker, status, base_commit) VALUES('old', 'unchanged', 'codex-1', 'done', 'abc')", []).unwrap();
        drop(old);
        let db = open_db(dir.path()).unwrap();
        assert!(get_task(&db, 1).unwrap().unwrap().acceptance.is_none());
        let criteria = vec![
            "Returns a result".into(),
            "Must not overwrite café\nfiles".into(),
        ];
        for acceptance in [None, Some(&[][..]), Some(criteria.as_slice())] {
            let id = create_task(
                &db,
                &NewTask {
                    title: "Task",
                    brief: "unchanged",
                    worker: "codex-1",
                    base: "abc",
                    acceptance,
                },
            )
            .unwrap();
            let task = get_task(&db, id).unwrap().unwrap();
            assert_eq!(task.brief, "unchanged");
            if acceptance.is_some_and(|items| !items.is_empty()) {
                let raw = task.acceptance.unwrap();
                assert_eq!(
                    serde_json::from_str::<Vec<super::super::acceptance::Criterion>>(&raw).unwrap(),
                    criteria
                );
                let sql: String = db
                    .query_row("SELECT acceptance FROM tasks WHERE id = ?", [id], |row| {
                        row.get(0)
                    })
                    .unwrap();
                assert_eq!(sql, raw);
            } else {
                assert!(task.acceptance.is_none());
            }
        }
        drop(db);
        assert_eq!(
            list_tasks(&open_db(dir.path()).unwrap(), &TaskQuery::default())
                .unwrap()
                .len(),
            4
        );
    }

    #[test]
    fn migrate_adds_launched_at_to_old_agents() {
        let dir = tempfile::tempdir().unwrap();
        let old = Connection::open(dir.path().join("bus.db")).unwrap();
        old.execute_batch(&SCHEMA.replace("  launched_at TEXT,\n", ""))
            .unwrap();
        old.execute(
            "INSERT INTO agents(name, role) VALUES('codex-1', 'worker')",
            [],
        )
        .unwrap();
        drop(old);
        let db = open_db(dir.path()).unwrap();
        assert!(get_agent(&db, "codex-1")
            .unwrap()
            .unwrap()
            .launched_at
            .is_none());
        db.execute("UPDATE agents SET launched_at = datetime('now')", [])
            .unwrap();
        drop(db);
        assert!(get_agent(&open_db(dir.path()).unwrap(), "codex-1")
            .unwrap()
            .unwrap()
            .launched_at
            .is_some());
    }

    #[test]
    fn messages_since_are_scoped_to_task_kind_recipient_and_launch() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(SCHEMA).unwrap();
        let id = post_message(
            &db,
            &NewMessage {
                from: "codex-1",
                to: "lead",
                kind: "worker_stopped",
                task_id: Some(4),
                body: "stopped",
            },
        )
        .unwrap();
        db.execute(
            "UPDATE messages SET created_at = '2026-12-09 00:00:00.250' WHERE id = ?",
            [id],
        )
        .unwrap();
        for since in [
            None,
            Some("2026-12-09 00:00:00"),
            Some("2026-12-09 00:00:00.250"),
        ] {
            assert!(has_message_since(&db, "lead", "worker_stopped", 4, since).unwrap());
        }
        assert!(!has_message_since(
            &db,
            "lead",
            "worker_stopped",
            4,
            Some("2026-12-09 00:00:00.251")
        )
        .unwrap());
        assert!(!has_message_since(&db, "other", "worker_stopped", 4, None).unwrap());
        assert!(!has_message_since(&db, "lead", "worker_not_started", 4, None).unwrap());
        assert!(!has_message_since(&db, "lead", "worker_stopped", 5, None).unwrap());
    }

    #[test]
    fn startup_age_uses_later_creation_or_launch_and_respects_status_and_config() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(SCHEMA).unwrap();
        db.execute("INSERT INTO agents(name, role, launched_at) VALUES('codex-1', 'worker', datetime('now','-100 seconds'))", []).unwrap();
        let id = create_task(
            &db,
            &NewTask {
                acceptance: None,
                title: "task",
                brief: "brief",
                worker: "codex-1",
                base: "abc",
            },
        )
        .unwrap();
        assert_eq!(startup_stall_age(&db, id).unwrap(), None);
        db.execute(
            "UPDATE tasks SET created_at = datetime('now','-95 seconds')",
            [],
        )
        .unwrap();
        assert_eq!(startup_stall_age(&db, id).unwrap(), Some(95));
        db.execute(
            "UPDATE agents SET launched_at = datetime('now','-92 seconds')",
            [],
        )
        .unwrap();
        assert_eq!(startup_stall_age(&db, id).unwrap(), Some(92));
        db.execute("UPDATE agents SET launched_at = datetime('now')", [])
            .unwrap();
        assert_eq!(startup_stall_age(&db, id).unwrap(), None);
        db.execute("UPDATE agents SET launched_at = NULL", [])
            .unwrap();
        assert_eq!(startup_stall_age(&db, id).unwrap(), Some(95));
        set_meta(&db, "startup_stall_sec", "95").unwrap();
        assert_eq!(startup_stall_age(&db, id).unwrap(), None);
        set_meta(&db, "startup_stall_sec", "0").unwrap();
        assert_eq!(startup_stall_age(&db, id).unwrap(), None);
        set_meta(&db, "startup_stall_sec", "1").unwrap();
        for status in [
            TaskStatus::InProgress,
            TaskStatus::Done,
            TaskStatus::ChangesRequested,
            TaskStatus::Blocked,
            TaskStatus::Merged,
            TaskStatus::Cancelled,
        ] {
            update_task(
                &db,
                id,
                &TaskUpdate {
                    status: Some(status),
                    ..Default::default()
                },
            )
            .unwrap();
            assert_eq!(startup_stall_age(&db, id).unwrap(), None);
        }
        update_task(
            &db,
            id,
            &TaskUpdate {
                status: Some(TaskStatus::Assigned),
                ..Default::default()
            },
        )
        .unwrap();
        set_agent_status(&db, "codex-1", AgentStatus::Stopped).unwrap();
        assert_eq!(startup_stall_age(&db, id).unwrap(), None);
    }

    #[test]
    fn migrate_adds_review_and_stop_fields_to_an_old_database() {
        let dir = tempfile::tempdir().unwrap();
        let old = Connection::open(dir.path().join("bus.db")).unwrap();
        old.execute_batch("CREATE TABLE tasks (id INTEGER PRIMARY KEY AUTOINCREMENT, title TEXT NOT NULL, brief TEXT NOT NULL,
            worker TEXT NOT NULL, status TEXT NOT NULL, base_commit TEXT NOT NULL, summary TEXT, feedback TEXT,
            review_round INTEGER NOT NULL DEFAULT 0, stall_nudges INTEGER NOT NULL DEFAULT 0,
            created_at TEXT NOT NULL DEFAULT (datetime('now')), updated_at TEXT NOT NULL DEFAULT (datetime('now')));
            INSERT INTO tasks(title, brief, worker, status, base_commit) VALUES('old', 'b', 'codex-1', 'done', 'abc');").unwrap();
        drop(old);
        let db = open_db(dir.path()).unwrap();
        assert!(get_task(&db, 1).unwrap().unwrap().review_tree.is_none());
        let old_task = get_task(&db, 1).unwrap().unwrap();
        assert!(
            old_task.kind.is_none()
                && old_task.review_of.is_none()
                && old_task.reviewed_tree.is_none()
                && old_task.review_result.is_none()
                && old_task.stop_reason.is_none()
                && old_task.stop_detail.is_none()
        );
        update_task(
            &db,
            1,
            &TaskUpdate {
                kind: Some("review".into()),
                review_of: Some(42),
                reviewed_tree: Some("snapshot".into()),
                review_result: Some("{}".into()),
                stop_reason: Some(Some("partial".into())),
                stop_detail: Some(Some("More coverage is needed.".into())),
                status: Some(TaskStatus::Reviewed),
                ..Default::default()
            },
        )
        .unwrap();
        drop(db);
        let db = open_db(dir.path()).unwrap();
        let migrated = get_task(&db, 1).unwrap().unwrap();
        assert_eq!(migrated.kind.as_deref(), Some("review"));
        assert_eq!(migrated.review_of, Some(42));
        assert_eq!(migrated.reviewed_tree.as_deref(), Some("snapshot"));
        assert_eq!(migrated.review_result.as_deref(), Some("{}"));
        assert_eq!(migrated.stop_reason.as_deref(), Some("partial"));
        assert_eq!(
            migrated.stop_detail.as_deref(),
            Some("More coverage is needed.")
        );
        update_task(
            &db,
            1,
            &TaskUpdate {
                stop_reason: Some(None),
                stop_detail: Some(None),
                ..Default::default()
            },
        )
        .unwrap();
        let cleared = get_task(&db, 1).unwrap().unwrap();
        assert!(cleared.stop_reason.is_none() && cleared.stop_detail.is_none());
        assert_eq!(migrated.status, TaskStatus::Reviewed);
        assert!(!OPEN_TASK_STATUSES.contains(&migrated.status));
        assert!(!WORKING_TASK_STATUSES.contains(&migrated.status));
        let id = create_task(
            &db,
            &NewTask {
                acceptance: None,
                title: "t",
                brief: "b",
                worker: "codex-1",
                base: "abc",
            },
        )
        .unwrap();
        update_task(
            &db,
            id,
            &TaskUpdate {
                review_tree: Some(Some("tree1".into())),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            get_task(&db, id).unwrap().unwrap().review_tree.as_deref(),
            Some("tree1")
        );
    }
    #[test]
    fn read_inbox_marks_read_and_delivered_once() {
        let dir = tempfile::tempdir().unwrap();
        let db = open_db(dir.path()).unwrap();
        post_message(
            &db,
            &NewMessage {
                from: "lead",
                to: "codex-1",
                kind: "message",
                task_id: None,
                body: "hi",
            },
        )
        .unwrap();
        assert_eq!(read_inbox(&db, "codex-1").unwrap().len(), 1);
        assert_eq!(read_inbox(&db, "codex-1").unwrap().len(), 0);
        assert!(undelivered(&db, "codex-1").unwrap().is_empty());
    }
    #[test]
    fn metadata_tasks_filters_and_null_updates() {
        let dir = tempfile::tempdir().unwrap();
        let db = open_db(dir.path()).unwrap();
        assert_eq!(
            db.pragma_query_value(None, "journal_mode", |r| r.get::<_, String>(0))
                .unwrap(),
            "wal"
        );
        assert_eq!(
            db.pragma_query_value(None, "busy_timeout", |r| r.get::<_, i64>(0))
                .unwrap(),
            10000
        );
        assert_eq!(
            require_meta(&db, "root").unwrap_err().to_string(),
            "Missing meta 'root'. Run `agent-bus up` again."
        );
        set_meta(&db, "root", "/old").unwrap();
        set_meta(&db, "root", "/new").unwrap();
        assert_eq!(get_meta(&db, "root").unwrap().as_deref(), Some("/new"));
        let id = create_task(
            &db,
            &NewTask {
                acceptance: None,
                title: "t",
                brief: "b",
                worker: "codex-1",
                base: "abc",
            },
        )
        .unwrap();
        update_task(
            &db,
            id,
            &TaskUpdate {
                status: Some(TaskStatus::Done),
                summary: Some(Some("summary".into())),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            get_task(&db, id).unwrap().unwrap().summary.as_deref(),
            Some("summary")
        );
        update_task(
            &db,
            id,
            &TaskUpdate {
                summary: Some(None),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(get_task(&db, id).unwrap().unwrap().summary.is_none());
        assert!(list_tasks(
            &db,
            &TaskQuery {
                statuses: WORKING_TASK_STATUSES,
                ..Default::default()
            }
        )
        .unwrap()
        .is_empty());
        assert_eq!(
            list_tasks(
                &db,
                &TaskQuery {
                    statuses: OPEN_TASK_STATUSES,
                    newest_first: true,
                    limit: Some(1)
                }
            )
            .unwrap()[0]
                .id,
            id
        );
        for kind in ["task_amended", "message", "reminder"] {
            post_message(
                &db,
                &NewMessage {
                    from: "lead",
                    to: "codex-1",
                    kind,
                    task_id: Some(id),
                    body: "hi",
                },
            )
            .unwrap();
        }
        assert_eq!(
            count_unread(&db, "codex-1", &UnreadFilter::default()).unwrap(),
            3
        );
        assert_eq!(
            count_unread(
                &db,
                "codex-1",
                &UnreadFilter {
                    exclude_kinds: TASK_NOTICE_KINDS,
                    ..Default::default()
                }
            )
            .unwrap(),
            1
        );
        assert_eq!(
            count_unread(
                &db,
                "codex-1",
                &UnreadFilter {
                    kind: Some("task_amended"),
                    task_id: Some(id),
                    ..Default::default()
                }
            )
            .unwrap(),
            1
        );
        assert!(has_message(&db, "codex-1", "task_amended", id).unwrap());
        mark_task_notices_read(&db, "codex-1", id).unwrap();
        assert_eq!(
            task_messages(&db, "codex-1", "task_amended", id)
                .unwrap()
                .len(),
            1
        );
        assert_eq!(undelivered(&db, "codex-1").unwrap().len(), 1);
        let message_id = undelivered(&db, "codex-1").unwrap()[0].id;
        mark_delivered(&db, &[message_id]).unwrap();
        assert_eq!(
            count_unread(&db, "codex-1", &UnreadFilter::default()).unwrap(),
            1
        );
    }
    #[test]
    fn message_transactions_nest_and_roll_back_on_error() {
        let dir = tempfile::tempdir().unwrap();
        let db = open_db(dir.path()).unwrap();
        let id = post_message(
            &db,
            &NewMessage {
                from: "lead",
                to: "codex-1",
                kind: "message",
                task_id: None,
                body: "hi",
            },
        )
        .unwrap();
        db.execute_batch("BEGIN IMMEDIATE").unwrap();
        mark_delivered(&db, &[id]).unwrap();
        assert!(undelivered(&db, "codex-1").unwrap().is_empty());
        db.execute_batch("ROLLBACK").unwrap();
        assert_eq!(undelivered(&db, "codex-1").unwrap().len(), 1);
        db.execute_batch("CREATE TRIGGER fail_delivery BEFORE UPDATE ON messages WHEN NEW.delivered_at IS NOT NULL BEGIN SELECT RAISE(ABORT, 'delivery failed'); END").unwrap();
        assert!(mark_delivered(&db, &[id]).is_err());
        assert!(db.is_autocommit());
        assert_eq!(undelivered(&db, "codex-1").unwrap().len(), 1);
        assert!(read_inbox(&db, "codex-1").is_err());
        assert_eq!(
            count_unread(&db, "codex-1", &UnreadFilter::default()).unwrap(),
            1
        );
    }
}
