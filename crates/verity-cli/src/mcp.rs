use std::collections::{btree_map::Entry, BTreeMap};
use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use verity_core::json::{escape_json_string, parse_json, to_json_string, JsonValue};
use verity_core::mcp::{parse_mcp_envelope, validate_jsonrpc_id, McpEnvelope};
use verity_core::TaskId;
use verity_runtime::orchestrator::{approve_and_merge, handoff_to_json, load_handoff, MergeResult};
use verity_runtime::process::join_until;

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

fn exec_delegate(args: &JsonValue, cancelled: Option<Arc<AtomicBool>>) -> Result<String, String> {
    let request = verity_core::delegation::DelegationRequest::from_json(&to_json_string(args))?;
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
    if let Some(result) = verity_runtime::delegation::try_load_result(repo, task)? {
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

fn handle_mcp_envelope(
    req: &JsonValue,
    envelope: McpEnvelope<'_>,
    cancelled: Option<Arc<AtomicBool>>,
) -> Option<String> {
    let id_str = envelope.id?;

    match envelope.method {
        "initialize" => {
            let info = format!(
                "{{\"protocolVersion\":\"2025-03-26\",\"capabilities\":{{\"tools\":{{}}}},\"serverInfo\":{{\"name\":\"verity-mcp\",\"version\":{}}}}}",
                escape_json_string(env!("CARGO_PKG_VERSION"))
            );
            Some(jsonrpc_result(&id_str, &info))
        }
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
                return Some(jsonrpc_error(
                    &id_str,
                    -32602,
                    "arguments must be an object",
                ));
            }

            match tool_name {
                "verity_delegate"
                | "verity_results"
                | "verity_review"
                | "verity_cleanup"
                | "verity_cancel"
                | "verity_capabilities" => {
                    let result = match tool_name {
                        "verity_delegate" => exec_delegate(tool_args, cancelled),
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
                }
                "verity_run_readonly" | "verity_spawn_write" => Some(tool_text_response(
                    &id_str,
                    "legacy execution tool retired; use verity_delegate with explicit execution and mode",
                    true,
                )),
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

fn prune_finished_delegates(delegates: &mut Vec<JoinHandle<()>>) {
    let mut i = 0;
    while i < delegates.len() {
        if delegates[i].is_finished() {
            let handle = delegates.swap_remove(i);
            let _ = handle.join();
        } else {
            i += 1;
        }
    }
}

type ActiveTasks = Arc<Mutex<BTreeMap<String, Arc<AtomicBool>>>>;

fn cancel_active(tasks: &ActiveTasks) {
    let tasks = tasks.lock().unwrap_or_else(|error| error.into_inner());
    for token in tasks.values() {
        token.store(true, Ordering::Relaxed);
    }
}

enum StdioEvent {
    Input(io::Result<String>),
    Eof,
    OutputError(io::Error),
}

/// Minimal local STDIO MCP server (JSON-RPC 2.0) exposing Verity's
/// verified-subagent workflow to any MCP-compatible host coding agent.
pub fn run_mcp_stdio() -> io::Result<()> {
    let stdout = Arc::new(Mutex::new(io::stdout()));
    let active = ActiveTasks::default();
    let signal_tasks = active.clone();
    ctrlc::set_handler(move || cancel_active(&signal_tasks)).map_err(io::Error::other)?;
    let write = move |response: &str| -> io::Result<()> {
        let mut output = stdout
            .lock()
            .map_err(|_| io::Error::other("MCP output lock poisoned"))?;
        output.write_all(response.as_bytes())?;
        output.flush()
    };
    let (events, incoming) = mpsc::sync_channel(1);
    let input = events.clone();
    std::thread::Builder::new().spawn(move || {
        for line in io::stdin().lock().lines() {
            let failed = line.is_err();
            if input.send(StdioEvent::Input(line)).is_err() || failed {
                return;
            }
        }
        let _ = input.send(StdioEvent::Eof);
    })?;
    serve_mcp(incoming, events, &active, write, handle_mcp_envelope)
}

fn serve_mcp(
    incoming: mpsc::Receiver<StdioEvent>,
    events: mpsc::SyncSender<StdioEvent>,
    active: &ActiveTasks,
    write: impl Fn(&str) -> io::Result<()> + Clone + Send + 'static,
    handle: impl Fn(&JsonValue, McpEnvelope<'_>, Option<Arc<AtomicBool>>) -> Option<String>
        + Clone
        + Send
        + 'static,
) -> io::Result<()> {
    let mut delegates: Vec<JoinHandle<()>> = vec![];
    let result = monitor_mcp(&incoming, &events, active, &write, &handle, &mut delegates);
    drop(incoming);
    cancel_active(active);
    let until = Instant::now() + Duration::from_secs(5);
    let mut cleanup = Ok(());
    for delegate in delegates {
        cleanup = cleanup.and(join_until(delegate, until));
    }
    result.and(cleanup)
}

fn monitor_mcp(
    incoming: &mpsc::Receiver<StdioEvent>,
    events: &mpsc::SyncSender<StdioEvent>,
    active: &ActiveTasks,
    write: &(impl Fn(&str) -> io::Result<()> + Clone + Send + 'static),
    handle: &(impl Fn(&JsonValue, McpEnvelope<'_>, Option<Arc<AtomicBool>>) -> Option<String>
          + Clone
          + Send
          + 'static),
    delegates: &mut Vec<JoinHandle<()>>,
) -> io::Result<()> {
    while let Ok(event) = incoming.recv() {
        let line = match event {
            StdioEvent::Input(line) => line?,
            StdioEvent::Eof => break,
            StdioEvent::OutputError(error) => return Err(error),
        };
        prune_finished_delegates(delegates);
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

        let envelope = match parse_mcp_envelope(&req) {
            Ok(env) => env,
            Err(err) => {
                write(&jsonrpc_error("null", err.code, err.message))?;
                continue;
            }
        };

        if envelope.method == "notifications/cancelled" {
            if let Some(id) = req
                .get("params")
                .and_then(|params| params.get("requestId"))
                .and_then(|raw_id| validate_jsonrpc_id(raw_id).ok())
            {
                if let Some(token) = active
                    .lock()
                    .map_err(|_| io::Error::other("MCP task lock poisoned"))?
                    .get(&id)
                {
                    token.store(true, Ordering::Relaxed);
                }
            }
            continue;
        }

        if envelope.method == "tools/call"
            && req
                .get("params")
                .and_then(|params| params.get("name"))
                .and_then(JsonValue::as_str)
                == Some("verity_delegate")
        {
            if let Some(id) = envelope.id {
                let token = Arc::new(AtomicBool::new(false));
                let inserted = {
                    let mut tasks = active
                        .lock()
                        .map_err(|_| io::Error::other("MCP task lock poisoned"))?;
                    match tasks.entry(id.clone()) {
                        Entry::Occupied(_) => false,
                        Entry::Vacant(entry) => {
                            entry.insert(token.clone());
                            true
                        }
                    }
                };
                if !inserted {
                    write(&jsonrpc_error(&id, -32600, "request id is already active"))?;
                    continue;
                }
                let write = write.clone();
                let handle = handle.clone();
                let events = events.clone();
                let tasks = active.clone();
                delegates.push(std::thread::spawn(move || {
                    let delegate_envelope = McpEnvelope {
                        method: "tools/call",
                        id: Some(id.clone()),
                    };
                    let result = handle(&req, delegate_envelope, Some(token))
                        .map_or(Ok(()), |response| write(&response));
                    if let Ok(mut tasks) = tasks.lock() {
                        tasks.remove(&id);
                    }
                    if let Err(error) = result {
                        cancel_active(&tasks);
                        let _ = events.send(StdioEvent::OutputError(error));
                    }
                }));
                continue;
            }
        }

        if let Some(response) = handle(&req, envelope, None) {
            write(&response)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn delegate_request(id: u32) -> StdioEvent {
        StdioEvent::Input(Ok(format!(
            r#"{{"jsonrpc":"2.0","id":{id},"method":"tools/call","params":{{"name":"verity_delegate"}}}}"#
        )))
    }

    fn stdio_failure_cancels_delegate(error_from_input: bool) {
        let (events, incoming) = mpsc::sync_channel(1);
        let worker_events = events.clone();
        let (started, started_rx) = mpsc::channel();
        let (finished, finished_rx) = mpsc::channel();
        let (done, done_rx) = mpsc::channel();
        std::thread::spawn(move || {
            let result = serve_mcp(
                incoming,
                worker_events,
                &ActiveTasks::default(),
                |_| Err(io::Error::new(io::ErrorKind::BrokenPipe, "stdout failed")),
                move |_, envelope, token| {
                    if envelope.id.as_deref() != Some("1") {
                        return Some("response".into());
                    }
                    started.send(()).unwrap();
                    let until = Instant::now() + Duration::from_secs(8);
                    let token = token.unwrap();
                    while !token.load(Ordering::Relaxed) {
                        if Instant::now() >= until {
                            return None;
                        }
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    finished.send(()).unwrap();
                    None
                },
            );
            let _ = done.send(result);
        });
        events.send(delegate_request(1)).unwrap();
        started_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        let expected = if error_from_input {
            events
                .send(StdioEvent::Input(Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "stdin failed",
                ))))
                .unwrap();
            io::ErrorKind::InvalidData
        } else {
            events.send(delegate_request(2)).unwrap();
            io::ErrorKind::BrokenPipe
        };
        let error = done_rx
            .recv_timeout(Duration::from_secs(4))
            .unwrap()
            .unwrap_err();
        assert_eq!(error.kind(), expected);
        finished_rx
            .try_recv()
            .expect("server returned before the active delegate stopped");
    }

    #[test]
    fn stdin_failure_cancels_active_delegate() {
        stdio_failure_cancels_delegate(true);
    }

    #[test]
    fn worker_stdout_failure_cancels_active_delegate_with_stdin_open() {
        stdio_failure_cancels_delegate(false);
    }
}
