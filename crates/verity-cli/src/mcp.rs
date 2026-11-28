use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use verity_core::json::{escape_json_string, parse_json, JsonValue};
use verity_core::TaskId;
use verity_runtime::orchestrator::{approve_and_merge, handoff_to_json, load_handoff, MergeResult};

fn jsonrpc_result(id_str: &str, result_json: &str) -> String {
    format!(
        "{{\"jsonrpc\":\"2.0\",\"id\":{},\"result\":{}}}\n",
        id_str, result_json
    )
}

fn jsonrpc_error(id_str: &str, code: i32, message: &str) -> String {
    format!(
        "{{\"jsonrpc\":\"2.0\",\"id\":{},\"error\":{{\"code\":{},\"message\":{}}}}}\n",
        id_str,
        code,
        escape_json_string(message)
    )
}

fn tool_text_response(id_str: &str, text: &str, is_error: bool) -> String {
    let result = format!(
        "{{\"content\":[{{\"type\":\"text\",\"text\":{}}}],\"isError\":{}}}",
        escape_json_string(text),
        is_error
    );
    jsonrpc_result(id_str, &result)
}

fn arg_str<'a>(args: &'a JsonValue, key: &str) -> Result<&'a str, String> {
    args.get(key)
        .and_then(|v| v.as_str())
        .ok_or_else(|| format!("missing required string argument '{}'", key))
}

fn wire_value(value: &JsonValue) -> serde_json::Value {
    match value {
        JsonValue::Null => serde_json::Value::Null,
        JsonValue::Bool(value) => (*value).into(),
        JsonValue::String(value) => value.clone().into(),
        JsonValue::Number(value)
            if value.fract() == 0.0 && value.abs() <= 9_007_199_254_740_991.0 =>
        {
            serde_json::json!(*value as i64)
        }
        JsonValue::Number(value) => serde_json::json!(value),
        JsonValue::Array(values) => values.iter().map(wire_value).collect(),
        JsonValue::Object(values) => serde_json::Value::Object(
            values
                .iter()
                .map(|(key, value)| (key.clone(), wire_value(value)))
                .collect(),
        ),
    }
}

fn exec_delegate(args: &JsonValue, cancelled: Option<Arc<AtomicBool>>) -> Result<String, String> {
    let request =
        verity_core::delegation::DelegationRequest::from_json(&wire_value(args).to_string())?;
    let mut options = verity_runtime::delegation::DelegateOptions::from_environment();
    if let Some(token) = cancelled {
        options.cancelled = token;
    }
    verity_runtime::delegation::delegate_with_options(request, options)
        .map(|result| result.to_json())
}

fn exec_results(args: &JsonValue) -> Result<String, String> {
    let results = verity_runtime::delegation::list_results(std::path::Path::new(arg_str(
        args,
        "repo_path",
    )?))?;
    Ok(format!(
        "[{}]",
        results
            .iter()
            .map(|result| result.to_json())
            .collect::<Vec<_>>()
            .join(",")
    ))
}

fn exec_review(args: &JsonValue) -> Result<String, String> {
    let repo = std::path::Path::new(arg_str(args, "repo_path")?);
    let task = arg_str(args, "task_id")?;
    if let Ok(result) = verity_runtime::delegation::load_result(repo, task) {
        return Ok(result.to_json());
    }
    let id = TaskId::parse(task).map_err(|e| e.to_string())?;
    load_handoff(repo, &id)
        .map(|record| handoff_to_json(&record))
        .map_err(|e| e.to_string())
}

fn exec_cleanup(args: &JsonValue) -> Result<String, String> {
    verity_runtime::delegation::cleanup(
        std::path::Path::new(arg_str(args, "repo_path")?),
        arg_str(args, "task_id")?,
        arg_str(args, "expected_candidate")?,
    )
    .map(|result| result.to_json())
}

fn exec_cancel(args: &JsonValue) -> Result<String, String> {
    let task = arg_str(args, "task_id")?;
    verity_runtime::delegation::cancel(std::path::Path::new(arg_str(args, "repo_path")?), task)?;
    Ok(serde_json::json!({"status":"cancellation_requested","task_id":task}).to_string())
}

fn tool_catalog() -> String {
    use serde_json::json;
    let text = json!({"type":"string"});
    let repo = json!({"type":"object","additionalProperties":false,"required":["repo_path"],"properties":{"repo_path":text}});
    let review = json!({"type":"object","additionalProperties":false,"required":["repo_path","task_id"],"properties":{"repo_path":text,"task_id":text}});
    let cleanup = json!({"type":"object","additionalProperties":false,"required":["repo_path","task_id","expected_candidate"],"properties":{"repo_path":text,"task_id":text,"expected_candidate":text}});
    json!({"tools":[
        {"name":"verity_delegate","description":"Delegate audit, tested, formal, or explicitly unchecked native Pi work. Every writable worker receives a retained worktree. No automatic merge.","inputSchema":verity_core::delegation::request_schema()},
        {"name":"verity_results","description":"Read four-mode results with exact candidate identities and evidence.","inputSchema":repo},
        {"name":"verity_review","description":"Read a delegation result or legacy formal handoff without upgrading its claims.","inputSchema":review},
        {"name":"verity_cleanup","description":"Explicitly remove the matching clean inactive worker and candidate ref, retaining a tombstone.","inputSchema":cleanup},
        {"name":"verity_cancel","description":"Request cooperative controller cancellation; the running controller stops its worker/checker process tree and persists the outcome.","inputSchema":review},
        {"name":"verity_capabilities","description":"Describe supported adapters and their limits.","inputSchema":{"type":"object","additionalProperties":false}},
        {"name":"verity_merge_approved","description":"Strict legacy formal approval with digest and compare-and-swap merge gate. Four-mode results do not authorize this operation.","inputSchema":{"type":"object","required":["repo","task_id","target_ref","approved_digest"],"properties":{"repo":text,"task_id":text,"target_ref":text,"approved_digest":text}}}
    ]}).to_string()
}

fn exec_merge_approved(args: &JsonValue) -> Result<(String, bool), String> {
    let repo = PathBuf::from(arg_str(args, "repo")?);
    let approved_digest = arg_str(args, "approved_digest")?;

    let task_id = TaskId::parse(arg_str(args, "task_id")?).map_err(|e| e.to_string())?;
    let target_ref = args
        .get("target_ref")
        .or_else(|| args.get("ref_name"))
        .and_then(JsonValue::as_str)
        .ok_or_else(|| "missing required string argument 'target_ref'".to_string())?;
    match approve_and_merge(&repo, &task_id, target_ref, approved_digest) {
        Ok(MergeResult::Merged {
            commit,
            already_merged,
        }) => Ok((
            format!(
                "{{\"status\":\"merged\",\"commit\":{},\"already_merged\":{already_merged}}}",
                escape_json_string(commit.as_str()),
            ),
            false,
        )),
        Ok(MergeResult::Conflict { conflicted_paths }) => {
            let paths: Vec<String> = conflicted_paths
                .iter()
                .map(|p| escape_json_string(p.as_str()))
                .collect();
            Ok((
                format!(
                    "{{\"status\":\"conflict\",\"paths\":[{}]}}",
                    paths.join(",")
                ),
                true,
            ))
        }
        Err(e) => Err(e.to_string()),
    }
}

/// Handles a single parsed MCP JSON-RPC 2.0 request. Returns `None` for
/// notifications that require no response.
pub fn handle_mcp_request(req: &JsonValue, cancelled: Option<Arc<AtomicBool>>) -> Option<String> {
    let Some(method) = req.get("method").and_then(JsonValue::as_str) else {
        return Some(jsonrpc_error("null", -32600, "invalid request"));
    };
    if req.get("jsonrpc").and_then(JsonValue::as_str) != Some("2.0") {
        return Some(jsonrpc_error("null", -32600, "invalid JSON-RPC version"));
    }
    let id_str = match req.get("id") {
        Some(JsonValue::Number(n)) if n.fract() == 0.0 && n.abs() < (1_u64 << 53) as f64 => {
            (*n as i64).to_string()
        }
        Some(JsonValue::String(s)) => escape_json_string(s),
        None => return None,
        _ => return Some(jsonrpc_error("null", -32600, "invalid request id")),
    };

    match method {
        "initialize" => Some(jsonrpc_result(
            &id_str,
            "{\"protocolVersion\":\"2025-03-26\",\"capabilities\":{\"tools\":{}},\"serverInfo\":{\"name\":\"verity-mcp\",\"version\":\"0.2.0\"}}",
        )),
        "ping" => Some(jsonrpc_result(&id_str, "{}")),
        "tools/list" => Some(jsonrpc_result(&id_str, &tool_catalog())),
        "tools/call" => {
            let Some(params) = req.get("params") else {
                return Some(jsonrpc_error(&id_str, -32602, "missing params"));
            };
            let Some(tool_name) = params.get("name").and_then(|v| v.as_str()) else {
                return Some(jsonrpc_error(&id_str, -32602, "missing tool name"));
            };
            let empty_args = JsonValue::Object(Default::default());
            let tool_args = params.get("arguments").unwrap_or(&empty_args);
            if !matches!(tool_args, JsonValue::Object(_)) {
                return Some(jsonrpc_error(&id_str, -32602, "arguments must be an object"));
            }

            match tool_name {
                "verity_delegate" | "verity_results" | "verity_review" | "verity_cleanup" | "verity_cancel" | "verity_capabilities" => {
                    let result = match tool_name {
                        "verity_delegate" => exec_delegate(tool_args,cancelled),
                        "verity_results" => exec_results(tool_args),
                        "verity_review" => exec_review(tool_args),
                        "verity_cleanup" => exec_cleanup(tool_args),
                        "verity_cancel" => exec_cancel(tool_args),
                        _ => Ok(verity_core::delegation::capabilities().to_string()),
                    };
                    match result {
                        Ok(payload) => Some(tool_text_response(&id_str, &payload, false)),
                        Err(error) => Some(tool_text_response(&id_str, &error, true)),
                    }
                },
                "verity_run_readonly" | "verity_spawn_write" => Some(tool_text_response(&id_str, "legacy execution tool retired; use verity_delegate with explicit execution and mode", true)),
                "verity_merge_approved" => match exec_merge_approved(tool_args) {
                    Ok((payload, is_err)) => Some(tool_text_response(&id_str, &payload, is_err)),
                    Err(e) => Some(tool_text_response(&id_str, &e, true)),
                },
                _ => Some(jsonrpc_error(
                    &id_str,
                    -32602,
                    &format!("unknown tool '{}'", tool_name),
                )),
            }
        }
        "notifications/initialized" => None,
        _ => Some(jsonrpc_error(&id_str, -32601, "method not found")),
    }
}

/// Minimal local STDIO MCP server (JSON-RPC 2.0) exposing Verity's
/// verified-subagent workflow to any MCP-compatible host coding agent.
pub fn run_mcp_stdio() -> io::Result<()> {
    let stdin = io::stdin();
    let stdout = Arc::new(Mutex::new(io::stdout()));
    let active = Arc::new(Mutex::new(std::collections::BTreeMap::<
        String,
        Arc<AtomicBool>,
    >::new()));
    let signal_tasks = active.clone();
    ctrlc::set_handler(move || {
        if let Ok(tasks) = signal_tasks.lock() {
            for token in tasks.values() {
                token.store(true, Ordering::Relaxed);
            }
        }
    })
    .map_err(io::Error::other)?;
    let write = |response: &str| -> io::Result<()> {
        let mut output = stdout
            .lock()
            .map_err(|_| io::Error::other("MCP output lock poisoned"))?;
        output.write_all(response.as_bytes())?;
        output.flush()
    };
    let mut delegates = vec![];

    for line_res in stdin.lock().lines() {
        let line = line_res?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let req = match parse_json(trimmed) {
            Ok(v) => v,
            Err(e) => {
                let err_resp = jsonrpc_error("null", -32700, &e.to_string());
                write(&err_resp)?;
                continue;
            }
        };

        if req.get("method").and_then(JsonValue::as_str) == Some("notifications/cancelled") {
            if let Some(id) = req.get("params").and_then(|params| params.get("requestId")) {
                if let Some(token) = active
                    .lock()
                    .map_err(|_| io::Error::other("MCP task lock poisoned"))?
                    .get(&wire_value(id).to_string())
                {
                    token.store(true, Ordering::Relaxed);
                }
            }
            continue;
        }
        if req.get("method").and_then(JsonValue::as_str) == Some("tools/call")
            && req
                .get("params")
                .and_then(|params| params.get("name"))
                .and_then(JsonValue::as_str)
                == Some("verity_delegate")
            && req.get("id").is_some()
        {
            let id = wire_value(req.get("id").expect("checked id")).to_string();
            let token = Arc::new(AtomicBool::new(false));
            {
                let mut tasks = active
                    .lock()
                    .map_err(|_| io::Error::other("MCP task lock poisoned"))?;
                if tasks.contains_key(&id) {
                    write(&jsonrpc_error(&id, -32600, "request id is already active"))?;
                    continue;
                }
                tasks.insert(id.clone(), token.clone());
            }
            let output = stdout.clone();
            let tasks = active.clone();
            delegates.push(std::thread::spawn(move || {
                if let Some(response) = handle_mcp_request(&req, Some(token)) {
                    if let Ok(mut stdout) = output.lock() {
                        let _ = stdout
                            .write_all(response.as_bytes())
                            .and_then(|_| stdout.flush());
                    }
                }
                if let Ok(mut tasks) = tasks.lock() {
                    tasks.remove(&id);
                }
            }));
        } else if let Some(response) = handle_mcp_request(&req, None) {
            write(&response)?;
        }
    }
    if let Ok(tasks) = active.lock() {
        for token in tasks.values() {
            token.store(true, Ordering::Relaxed);
        }
    }
    for delegate in delegates {
        let _ = delegate.join();
    }
    Ok(())
}
