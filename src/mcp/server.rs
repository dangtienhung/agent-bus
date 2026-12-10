use super::result::fail;
use crate::core::{
    context::ctx,
    db::{get_agent, set_agent_status, AgentStatus},
    delivery::{BUS, LEAD},
};
use rmcp::{
    handler::server::{router::tool::ToolRouter, tool::ToolCallContext},
    model::{
        CallToolRequestParams, CallToolResponse, Implementation, ServerCapabilities, ServerConfig,
    },
    service::RequestContext,
    tool_handler, ErrorData, RoleServer, ServerHandler, ServiceExt,
};
use serde_json::{json, Value};
use std::sync::Arc;

#[derive(Clone)]
pub(super) struct BusServer {
    pub(super) me: String,
    tool_router: ToolRouter<Self>,
}

impl BusServer {
    fn new(me: String) -> Self {
        let mut tool_router = if me == LEAD {
            Self::lead_router()
        } else {
            Self::worker_router()
        } + Self::shared_router();
        // Keep the schemas generated from Rust inputs, expressed exactly as Zod's draft-07 schemas.
        for route in tool_router.map.values_mut() {
            let mut schema = Value::Object((*route.attr.input_schema).clone());
            normalize_schema(&mut schema);
            let schema = schema.as_object_mut().expect("tool input is an object");
            schema.insert(
                "$schema".into(),
                json!("http://json-schema.org/draft-07/schema#"),
            );
            schema.entry("properties").or_insert_with(|| json!({}));
            route.attr.input_schema = Arc::new(schema.clone());
        }
        Self { me, tool_router }
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for BusServer {
    fn get_info(&self) -> ServerConfig {
        let instructions = if self.me == LEAD {
            "agent-bus lead tools: delegate_task → wait_for_tasks → get_task_diff → \
                request_changes | approve_task."
                .into()
        } else {
            format!(
                "You are worker {}. Use get_task, then report_done (report_review for review tasks) or report_blocked. {BUS} \
                messages tell you when to call get_task/read_inbox.",
                self.me
            )
        };
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("agent-bus", env!("CARGO_PKG_VERSION")))
            .with_instructions(instructions)
    }

    async fn call_tool(
        &self,
        mut request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let Some(tool) = self.tool_router.get(&request.name) else {
            return Ok(fail(format!("MCP error -32602: Tool {} not found", request.name)).into());
        };
        let mut arguments = Value::Object(request.arguments.take().unwrap_or_default());
        if let Err(error) = validate_input(
            &Value::Object((*tool.input_schema).clone()),
            &arguments,
            &request.name,
        ) {
            return Ok(fail(format!(
                "MCP error -32602: Input validation error: Invalid arguments for tool {}: {error}",
                request.name
            ))
            .into());
        }
        normalize_numbers(&mut arguments);
        request.arguments = arguments.as_object().cloned();
        if self.me == LEAD {
            if let Err(error) =
                ctx().and_then(|c| set_agent_status(&c.db(), LEAD, AgentStatus::Busy))
            {
                return Ok(fail(error.to_string()).into());
            }
        }
        self.tool_router
            .call(ToolCallContext::new(self, request, context))
            .await
    }
}

pub async fn run_mcp() -> anyhow::Result<()> {
    let me = std::env::var("AGENT_NAME")
        .ok()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow::anyhow!("AGENT_NAME is not set."))?;
    let c = ctx()?;
    if me != LEAD && get_agent(&c.db(), &me)?.is_none_or(|a| a.role != "worker") {
        anyhow::bail!("Agent '{me}' is not registered.");
    }
    let service = BusServer::new(me).serve(rmcp::transport::stdio()).await?;
    service.waiting().await?;
    Ok(())
}

fn normalize_schema(schema: &mut Value) {
    match schema {
        Value::Object(object) => {
            object.remove("title");
            object.remove("$schema");
            object.remove("$defs");
            object.remove("format");
            if object.get("default") == Some(&Value::Null) {
                object.remove("default");
            }
            if object
                .get("required")
                .is_some_and(|v| v.as_array().is_some_and(Vec::is_empty))
            {
                object.remove("required");
            }
            if object.get("type").and_then(Value::as_str) == Some("integer") {
                object
                    .entry("minimum")
                    .or_insert(json!(-9007199254740991_i64));
                object
                    .entry("maximum")
                    .or_insert(json!(9007199254740991_i64));
                for bound in ["minimum", "maximum"] {
                    if let Some(n) = object.get(bound).and_then(Value::as_f64) {
                        object.insert(bound.into(), json!(n as i64));
                    }
                }
            }
            if let Some(Value::Object(properties)) = object.get_mut("properties") {
                for property in properties.values_mut() {
                    normalize_schema(property);
                }
            }
            if let Some(items) = object.get_mut("items") {
                normalize_schema(items);
            }
        }
        Value::Array(array) => {
            for value in array {
                normalize_schema(value);
            }
        }
        _ => {}
    }
}

/// Zod reports all field errors in declaration order and strips unknown fields.
fn validate_input(schema: &Value, value: &Value, tool: &str) -> anyhow::Result<()> {
    let fields: &[&str] = match tool {
        "delegate_task" => &["title", "brief", "worker"],
        "wait_for_tasks" => &["task_ids", "timeout_sec"],
        "get_task_diff" => &["task_id", "files", "scope", "max_chars"],
        "request_changes" => &["task_id", "feedback", "update_base"],
        "approve_task" => &["task_id", "merge", "commit_message", "skip_check"],
        "amend_task" => &["task_id", "note"],
        "cancel_task" => &["task_id", "reason"],
        "peek_worker" => &["worker", "lines"],
        "restart_worker" => &["worker", "codex_args"],
        "stop_worker" => &["worker", "remove_worktree"],
        "report_done" => &["task_id", "summary", "verification", "outcome", "remaining"],
        "request_review" => &["task_id", "focus", "agent", "worker"],
        "report_review" => &["verdict", "summary", "findings", "verification"],
        "report_blocked" => &["task_id", "question", "reason"],
        "send_message" => &["to", "text", "task_id"],
        _ => &[],
    };
    let mut errors = Vec::new();
    for &field in fields {
        let property = &schema["properties"][field];
        let input = value.get(field);
        let required = schema["required"]
            .as_array()
            .is_some_and(|required| required.iter().any(|v| v == field));
        if input.is_none() && !required {
            continue;
        }
        validate_value(property, input, field, &mut errors);
    }
    anyhow::ensure!(errors.is_empty(), "{}", errors.join("\n"));
    Ok(())
}

fn validate_value(schema: &Value, input: Option<&Value>, path: &str, errors: &mut Vec<String>) {
    let mut push = |message: String| errors.push(format!("{message} at {path}"));
    if let Some(allowed) = schema["enum"].as_array() {
        if input.is_none_or(|v| !allowed.contains(v)) {
            push(format!(
                "Invalid option: expected one of {}",
                allowed
                    .iter()
                    .map(Value::to_string)
                    .collect::<Vec<_>>()
                    .join("|")
            ));
        }
        return;
    }
    let kind = schema["type"].as_str().unwrap_or("");
    let received = match input {
        None => "undefined",
        Some(Value::Null) => "null",
        Some(Value::String(_)) => "string",
        Some(Value::Number(_)) => "number",
        Some(Value::Bool(_)) => "boolean",
        Some(Value::Array(_)) => "array",
        Some(Value::Object(_)) => "object",
    };
    let expected = if kind == "integer" { "number" } else { kind };
    if received != expected {
        push(format!(
            "Invalid input: expected {expected}, received {received}"
        ));
        return;
    }
    let value = input.unwrap();
    if kind == "integer" {
        let n = value.as_f64().unwrap();
        if n.fract() != 0.0 {
            push("Invalid input: expected int, received number".into());
            return;
        }
        if n < -9007199254740991.0 {
            push("Too small: expected int to be >=-9007199254740991".into());
        }
        if n > 9007199254740991.0 {
            push("Too big: expected int to be <=9007199254740991".into());
        }
        if let Some(min) = schema["minimum"]
            .as_f64()
            .filter(|&min| min != -9007199254740991.0)
        {
            if n < min {
                push(format!("Too small: expected number to be >={min}"));
            }
        }
        if let Some(max) = schema["maximum"]
            .as_f64()
            .filter(|&max| max != 9007199254740991.0)
        {
            if n > max {
                push(format!("Too big: expected number to be <={max}"));
            }
        }
    }
    if let Some(min) = schema["minLength"].as_u64() {
        if value.as_str().unwrap().encode_utf16().count() < min as usize {
            push(format!(
                "Too small: expected string to have >={min} characters"
            ));
        }
    }
    if let (Some(object), Some(properties)) = (value.as_object(), schema["properties"].as_object())
    {
        for (name, property) in properties {
            let input = object.get(name);
            let required = schema["required"]
                .as_array()
                .is_some_and(|items| items.iter().any(|v| v == name));
            if input.is_some() || required {
                validate_value(property, input, &format!("{path}.{name}"), errors);
            }
        }
    }
    if let Some(array) = value.as_array() {
        for (i, value) in array.iter().enumerate() {
            validate_value(
                &schema["items"],
                Some(value),
                &format!("{path}[{i}]"),
                errors,
            );
        }
    }
}

// JSON 1.0 is a valid Zod integer; serde's i64 deserializer needs an integer JSON number.
fn normalize_numbers(value: &mut Value) {
    match value {
        Value::Number(n) if n.is_f64() => {
            *value = json!(n.as_f64().unwrap() as i64);
        }
        Value::Object(object) => {
            for value in object.values_mut() {
                normalize_numbers(value);
            }
        }
        Value::Array(array) => {
            for value in array {
                normalize_numbers(value);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool_list(me: &str) -> Value {
        let mut tools = BusServer::new(me.into()).tool_router.list_all();
        tools.sort_by(|a, b| a.name.cmp(&b.name));
        Value::Array(tools.into_iter().map(|t| json!({ "name": t.name, "description": t.description, "inputSchema": t.input_schema })).collect())
    }

    #[test]
    fn tool_lists_match_node_reference() {
        let reference: Value = serde_json::from_str(include_str!("tools_reference.json")).unwrap();
        for role in ["lead", "worker"] {
            let actual = tool_list(if role == "lead" { "lead" } else { "codex-1" });
            if let Ok(file) = std::env::var("AGENT_BUS_TEST_TOOLS_OUTPUT") {
                std::fs::write(
                    format!("{file}-{role}.json"),
                    serde_json::to_string_pretty(&actual).unwrap(),
                )
                .unwrap();
            }
            for (actual, expected) in actual
                .as_array()
                .unwrap()
                .iter()
                .zip(reference[role].as_array().unwrap())
            {
                assert_eq!(actual, expected, "{} schema differs", actual["name"]);
            }
            assert_eq!(actual, reference[role]);
        }
    }

    #[test]
    fn input_validation_guards_constraints_and_defaults() {
        let server = BusServer::new("lead".into());
        let schema = Value::Object(
            (*server
                .tool_router
                .get("delegate_task")
                .unwrap()
                .input_schema)
                .clone(),
        );
        for invalid in [
            json!({}),
            json!({"title":"a", "brief":"long enough instructions"}),
            json!({"title":"Task", "brief":"long enough instructions", "worker":null}),
        ] {
            assert!(validate_input(&schema, &invalid, "delegate_task").is_err());
        }
        assert!(validate_input(&schema, &json!({"title":"Task", "brief":"long enough instructions", "extra":"Zod strips unknown keys"}), "delegate_task").is_ok());
        let wait_schema = Value::Object(
            (*server
                .tool_router
                .get("wait_for_tasks")
                .unwrap()
                .input_schema)
                .clone(),
        );
        assert!(validate_input(&wait_schema, &json!({}), "wait_for_tasks").is_ok());
        assert!(validate_input(&wait_schema, &json!({"timeout_sec":4}), "wait_for_tasks").is_err());
        assert!(validate_input(
            &wait_schema,
            &json!({"task_ids":[9007199254740992_i64]}),
            "wait_for_tasks"
        )
        .is_err());
    }

    #[test]
    fn identity_and_instructions_match_node() {
        let lead = BusServer::new("lead".into()).get_info();
        assert_eq!(lead.server_info.name, "agent-bus");
        assert_eq!(lead.server_info.version, env!("CARGO_PKG_VERSION"));
        assert_eq!(
            lead.instructions.as_deref(),
            Some(
                "agent-bus lead tools: delegate_task → wait_for_tasks → get_task_diff → \
            request_changes | approve_task."
            )
        );
        assert_eq!(
            BusServer::new("codex-1".into())
                .get_info()
                .instructions
                .as_deref(),
            Some(
                "You are worker codex-1. Use get_task, then report_done (report_review for review tasks) or report_blocked. \
            agent-bus messages tell you when to call get_task/read_inbox."
            )
        );
    }

    #[tokio::test]
    async fn request_cancellation_preserves_events_and_stops_checks() {
        use crate::core::db::*;
        use std::time::{Duration, Instant};
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        use tokio_util::sync::CancellationToken;

        let dir = tempfile::tempdir().unwrap();
        let db = open_db(dir.path()).unwrap();
        set_meta(&db, "root", dir.path().to_str().unwrap()).unwrap();
        set_meta(&db, "main_branch", "main").unwrap();
        set_meta(&db, "check_cmd", "sleep 30").unwrap();
        db.execute("INSERT INTO agents (name, role, status, worktree) VALUES ('codex-1', 'worker', 'busy', ?1)", [dir.path().to_str().unwrap()]).unwrap();
        let id = create_task(
            &db,
            &NewTask {
                acceptance: None,
                title: "Example",
                brief: "Self-contained instructions",
                worker: "codex-1",
                base: "abc",
            },
        )
        .unwrap();
        set_current_task(&db, "codex-1", Some(id)).unwrap();
        db.execute(
            "INSERT INTO agents(name,role,status) VALUES('lead','lead','idle')",
            [],
        )
        .unwrap();
        std::env::set_var("AGENT_BUS_DIR", dir.path());

        // Exercise the actual rmcp handshake, then use its peer for per-request contexts.
        let (client, transport) = tokio::io::duplex(8192);
        let server = tokio::spawn(BusServer::new("lead".into()).serve(transport));
        let (reader, mut writer) = tokio::io::split(client);
        let mut reader = BufReader::new(reader);
        writer.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":0,\"method\":\"initialize\",\"params\":{\"protocolVersion\":\"2025-11-25\",\"capabilities\":{},\"clientInfo\":{\"name\":\"test\",\"version\":\"0\"}}}\n").await.unwrap();
        let mut response = String::new();
        reader.read_line(&mut response).await.unwrap();
        let response: Value = serde_json::from_str(&response).unwrap();
        assert_eq!(response["result"]["serverInfo"]["name"], "agent-bus");
        writer
            .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n")
            .await
            .unwrap();
        let running = server.await.unwrap().unwrap();
        let peer = running.peer().clone();
        let lead = running.service();
        let request = |name: &'static str, arguments: Value| {
            CallToolRequestParams::new(name).with_arguments(arguments.as_object().unwrap().clone())
        };
        let context = |token: CancellationToken| {
            let mut call =
                RequestContext::new(rmcp::model::NumberOrString::Number(1), peer.clone());
            call.ct = token;
            call
        };
        let body = |result: CallToolResponse| {
            let CallToolResponse::Complete(result) = result else {
                panic!("expected a tool result")
            };
            (
                result.content[0].as_text().unwrap().text.clone(),
                result.is_error == Some(true),
            )
        };

        // A pre-cancelled wait leaves an already unread message untouched.
        post_message(
            &db,
            &NewMessage {
                from: "codex-1",
                to: LEAD,
                kind: "message",
                task_id: Some(id),
                body: "Keep this event",
            },
        )
        .unwrap();
        let token = CancellationToken::new();
        token.cancel();
        let result = lead
            .call_tool(request("wait_for_tasks", json!({})), context(token))
            .await
            .unwrap();
        assert_eq!(body(result), ("wait_for_tasks was cancelled.".into(), true));
        assert_eq!(
            get_agent(&db, LEAD).unwrap().unwrap().status,
            AgentStatus::Busy
        );
        assert_eq!(
            count_unread(&db, LEAD, &UnreadFilter::default()).unwrap(),
            1
        );
        let result = lead
            .call_tool(
                request("wait_for_tasks", json!({})),
                context(CancellationToken::new()),
            )
            .await
            .unwrap();
        assert!(body(result).0.contains("Keep this event"));
        assert_eq!(
            count_unread(&db, LEAD, &UnreadFilter::default()).unwrap(),
            0
        );

        // Cancellation wakes the poll immediately, without reading a newly posted event.
        let token = CancellationToken::new();
        let cancel = token.clone();
        let start = Instant::now();
        let (result, ()) = tokio::join!(
            lead.call_tool(request("wait_for_tasks", json!({})), context(token)),
            async {
                tokio::time::sleep(Duration::from_millis(25)).await;
                post_message(
                    &db,
                    &NewMessage {
                        from: "codex-1",
                        to: LEAD,
                        kind: "message",
                        task_id: Some(id),
                        body: "Still unread",
                    },
                )
                .unwrap();
                cancel.cancel();
            }
        );
        assert_eq!(
            body(result.unwrap()),
            ("wait_for_tasks was cancelled.".into(), true)
        );
        assert!(start.elapsed() < Duration::from_secs(1));
        assert_eq!(
            count_unread(&db, LEAD, &UnreadFilter::default()).unwrap(),
            1
        );
        read_inbox(&db, LEAD).unwrap();

        // A done task whose event was read must not make another wait return at once.
        let done = create_task(
            &db,
            &NewTask {
                acceptance: None,
                title: "Done",
                brief: "Finished work",
                worker: "codex-1",
                base: "abc",
            },
        )
        .unwrap();
        update_task(
            &db,
            done,
            &TaskUpdate {
                status: Some(TaskStatus::Done),
                ..Default::default()
            },
        )
        .unwrap();
        let token = CancellationToken::new();
        let cancel = token.clone();
        let (result, ()) = tokio::join!(
            lead.call_tool(request("wait_for_tasks", json!({})), context(token)),
            async {
                tokio::time::sleep(Duration::from_millis(25)).await;
                cancel.cancel();
            }
        );
        assert_eq!(
            body(result.unwrap()),
            ("wait_for_tasks was cancelled.".into(), true)
        );

        // The worker reads task notices; reporting cannot skip an unread amendment.
        let worker = BusServer::new("codex-1".into());
        post_message(
            &db,
            &NewMessage {
                from: LEAD,
                to: "codex-1",
                kind: "task_amended",
                task_id: Some(id),
                body: "Add validation too",
            },
        )
        .unwrap();
        let result = worker
            .call_tool(
                request(
                    "report_done",
                    json!({"task_id":id,"summary":"Changed the implementation","verification":"cargo test: passed"}),
                ),
                context(CancellationToken::new()),
            )
            .await
            .unwrap();
        assert!(body(result)
            .0
            .contains("Not reported: the lead added 1 update(s)"));
        let result = worker
            .call_tool(
                request("get_task", json!({})),
                context(CancellationToken::new()),
            )
            .await
            .unwrap();
        let (task_text, is_error) = body(result);
        assert!(!is_error && task_text.contains("1. Add validation too"));
        assert_eq!(
            get_task(&db, id).unwrap().unwrap().status,
            TaskStatus::InProgress
        );
        assert_eq!(
            count_unread(&db, "codex-1", &UnreadFilter::default()).unwrap(),
            0
        );

        // Invalid partial outcomes are refused before the deliberately slow project check.
        for remaining in [None, Some(""), Some("too short"), Some("          ")] {
            let mut arguments = json!({"task_id":id,"summary":"Part of the implementation is done","verification":"Inspected the code","outcome":"partial"});
            if let Some(remaining) = remaining {
                arguments["remaining"] = json!(remaining);
            }
            let start = Instant::now();
            let result = worker
                .call_tool(
                    request("report_done", arguments),
                    context(CancellationToken::new()),
                )
                .await
                .unwrap();
            let (message, error) = body(result);
            assert!(
                error && message.contains("partial requires remaining"),
                "{message}"
            );
            assert!(start.elapsed() < Duration::from_secs(1));
            assert_eq!(
                get_task(&db, id).unwrap().unwrap().status,
                TaskStatus::InProgress
            );
        }

        // A configured project check yields to other requests and cancellation commits nothing.
        let token = CancellationToken::new();
        let cancel = token.clone();
        let start = Instant::now();
        let (result, ()) = tokio::join!(
            lead.call_tool(
                request("approve_task", json!({"task_id":done,"merge":false})),
                context(token)
            ),
            async {
                tokio::time::sleep(Duration::from_millis(25)).await;
                let status = lead
                    .call_tool(
                        request("list_status", json!({})),
                        context(CancellationToken::new()),
                    )
                    .await
                    .unwrap();
                assert!(body(status).0.contains("Agents:"));
                cancel.cancel();
            }
        );
        assert_eq!(
            body(result.unwrap()),
            (
                "approve_task was cancelled while the check was running. Nothing was committed."
                    .into(),
                true
            )
        );
        assert!(start.elapsed() < Duration::from_secs(2));
        assert_eq!(
            get_task(&db, done).unwrap().unwrap().status,
            TaskStatus::Done
        );
        // Blocker categories persist, and both lead resumption paths clear the previous stop.
        for reason in ["question", "environment", "scope"] {
            let result = worker.call_tool(request("report_blocked", json!({"task_id":id,"question":"Need the lead to resolve this blocker","reason":reason})), context(CancellationToken::new())).await.unwrap();
            assert!(!body(result).1);
            let task = get_task(&db, id).unwrap().unwrap();
            assert_eq!(
                task.stop_reason.as_deref(),
                Some(format!("blocked:{reason}").as_str())
            );
            assert_eq!(task.status, TaskStatus::Blocked);
            let messages = read_inbox(&db, LEAD).unwrap();
            assert!(messages.iter().any(|message| message.kind == "task_blocked"
                && message.body.starts_with(&format!("Reason: {reason}\n"))));
            let result = lead.call_tool(request("send_message", json!({"to":"codex-1","task_id":id,"text":"The blocker is resolved; continue."})), context(CancellationToken::new())).await.unwrap();
            assert!(!body(result).1);
            let task = get_task(&db, id).unwrap().unwrap();
            assert_eq!(task.status, TaskStatus::InProgress);
            assert!(task.stop_reason.is_none() && task.stop_detail.is_none());
        }
        // A lead answer without task_id leaves the task blocked until get_task resumes it.
        update_task(
            &db,
            id,
            &TaskUpdate {
                status: Some(TaskStatus::Blocked),
                stop_reason: Some(Some("blocked:question".into())),
                stop_detail: Some(Some("Previous stop detail".into())),
                ..Default::default()
            },
        )
        .unwrap();
        let result = lead
            .call_tool(
                request(
                    "send_message",
                    json!({"to":"codex-1","text":"The blocker is resolved; continue."}),
                ),
                context(CancellationToken::new()),
            )
            .await
            .unwrap();
        assert!(!body(result).1);
        assert_eq!(
            get_task(&db, id).unwrap().unwrap().status,
            TaskStatus::Blocked
        );
        let result = worker
            .call_tool(
                request("get_task", json!({})),
                context(CancellationToken::new()),
            )
            .await
            .unwrap();
        assert!(!body(result).1);
        let task = get_task(&db, id).unwrap().unwrap();
        assert_eq!(task.status, TaskStatus::InProgress);
        assert!(task.stop_reason.is_none() && task.stop_detail.is_none());
        update_task(
            &db,
            id,
            &TaskUpdate {
                kind: Some("plan".into()),
                status: Some(TaskStatus::Done),
                stop_reason: Some(Some("partial".into())),
                stop_detail: Some(Some("A second investigation is needed.".into())),
                ..Default::default()
            },
        )
        .unwrap();
        let result = lead
            .call_tool(
                request(
                    "request_changes",
                    json!({"task_id":id,"feedback":"Complete the second investigation."}),
                ),
                context(CancellationToken::new()),
            )
            .await
            .unwrap();
        assert!(!body(result).1);
        let task = get_task(&db, id).unwrap().unwrap();
        assert_eq!(task.status, TaskStatus::ChangesRequested);
        assert!(task.stop_reason.is_none() && task.stop_detail.is_none());
        running.cancel().await.unwrap();
    }
}
