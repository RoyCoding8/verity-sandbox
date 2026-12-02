use crate::{cmd_cancel, cmd_cleanup, cmd_merge_approved, cmd_results, cmd_review};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::{self, BufRead, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use verity_core::json::{parse_json, to_json_string, JsonValue};
use verity_core::mcp::{parse_mcp_envelope, validate_jsonrpc_id, McpEnvelope};
use verity_core::TaskId;
use verity_runtime::process::join_until;

fn parse_id(id_str: &str) -> Value {
    serde_json::from_str(id_str).unwrap_or(Value::Null)
}

fn jsonrpc_result(id_str: &str, result: Value) -> String {
    format!(
        "{}\n",
        json!({"jsonrpc": "2.0", "id": parse_id(id_str), "result": result})
    )
}

fn jsonrpc_error(id_str: &str, code: i32, message: &str) -> String {
    format!(
        "{}\n",
        json!({
            "jsonrpc": "2.0",
            "id": parse_id(id_str),
            "error": {"code": code, "message": message}
        })
    )
}

fn tool_text_response(id_str: &str, text: &str, is_error: bool) -> String {
    jsonrpc_result(
        id_str,
        json!({"content": [{"type": "text", "text": text}], "isError": is_error}),
    )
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

fn tool_catalog() -> Value {
    let text = json!({"type": "string"});
    let repo = json!({"type": "object", "additionalProperties": false, "required": ["repo_path"], "properties": {"repo_path": text}});
    let review = json!({"type": "object", "additionalProperties": false, "required": ["repo_path", "task_id"], "properties": {"repo_path": text, "task_id": text}});
    let cleanup = json!({"type": "object", "additionalProperties": false, "required": ["repo_path", "task_id", "expected_candidate"], "properties": {"repo_path": text, "task_id": text, "expected_candidate": text}});
    json!({"tools": [
        {"name": "verity_delegate", "description": "Delegate audit, tested, formal, or explicitly unchecked native Pi work. Every writable worker receives a retained worktree. No automatic merge.", "inputSchema": verity_core::delegation::request_schema()},
        {"name": "verity_results", "description": "Read four-mode results with exact candidate identities and evidence.", "inputSchema": repo},
        {"name": "verity_review", "description": "Read a delegation result or legacy formal handoff without upgrading its claims.", "inputSchema": review},
        {"name": "verity_cleanup", "description": "Explicitly remove the matching clean inactive worker and candidate ref, retaining a tombstone.", "inputSchema": cleanup},
        {"name": "verity_cancel", "description": "Request cooperative controller cancellation; the running controller stops its worker/checker process tree and persists the outcome.", "inputSchema": review},
        {"name": "verity_capabilities", "description": "Describe supported adapters and their limits.", "inputSchema": {"type": "object", "additionalProperties": false}},
        {"name": "verity_merge_approved", "description": "Strict legacy formal approval with digest and compare-and-swap merge gate. Four-mode results do not authorize this operation.", "inputSchema": {"type": "object", "additionalProperties": false, "required": ["repo", "task_id", "target_ref", "approved_digest"], "properties": {"repo": {"type": "string", "description": "Repository root path."}, "task_id": {"type": "string", "description": "Legacy formal handoff task identifier."}, "target_ref": {"type": "string", "description": "Target branch or ref to merge into."}, "ref_name": {"type": "string", "description": "Legacy alias for target_ref."}, "approved_digest": {"type": "string", "description": "Approved 64-hex-character spec digest."}}}}
    ]})
}

fn exec_merge_approved(args: &JsonValue) -> Result<(String, bool), String> {
    let repo = Path::new(arg_str(args, "repo")?);
    let approved_digest = arg_str(args, "approved_digest")?;
    let task_id = TaskId::parse(arg_str(args, "task_id")?).map_err(|e| e.to_string())?;
    let target_ref = args
        .get("target_ref")
        .or_else(|| args.get("ref_name"))
        .and_then(JsonValue::as_str)
        .ok_or_else(|| "missing required string argument 'target_ref'".to_string())?;
    cmd_merge_approved(repo, &task_id, target_ref, approved_digest)
}

fn handle_mcp_envelope(
    req: &JsonValue,
    envelope: McpEnvelope<'_>,
    cancelled: Option<Arc<AtomicBool>>,
) -> Option<String> {
    let id_str = envelope.id?;

    match envelope.method {
        "initialize" => Some(jsonrpc_result(
            &id_str,
            json!({
                "protocolVersion": "2025-03-26",
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "verity-mcp", "version": env!("CARGO_PKG_VERSION")}
            }),
        )),
        "ping" => Some(jsonrpc_result(&id_str, json!({}))),
        "tools/list" => Some(jsonrpc_result(&id_str, tool_catalog())),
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

            let outcome = match tool_name {
                "verity_delegate" => exec_delegate(tool_args, cancelled).map(|p| (p, false)),
                "verity_results" => arg_str(tool_args, "repo_path")
                    .and_then(|repo| cmd_results(Path::new(repo)))
                    .map(|p| (p, false)),
                "verity_review" => arg_str(tool_args, "repo_path")
                    .and_then(|repo| Ok((repo, arg_str(tool_args, "task_id")?)))
                    .and_then(|(repo, task)| cmd_review(Path::new(repo), task))
                    .map(|p| (p, false)),
                "verity_cleanup" => arg_str(tool_args, "repo_path")
                    .and_then(|repo| {
                        Ok((
                            repo,
                            arg_str(tool_args, "task_id")?,
                            arg_str(tool_args, "expected_candidate")?,
                        ))
                    })
                    .and_then(|(repo, task, expected)| cmd_cleanup(Path::new(repo), task, expected))
                    .map(|p| (p, false)),
                "verity_cancel" => arg_str(tool_args, "repo_path")
                    .and_then(|repo| Ok((repo, arg_str(tool_args, "task_id")?)))
                    .and_then(|(repo, task)| cmd_cancel(Path::new(repo), task))
                    .map(|p| (p, false)),
                "verity_capabilities" => {
                    Ok((verity_core::delegation::capabilities().to_string(), false))
                }
                "verity_run_readonly" | "verity_spawn_write" => Err(
                    "legacy execution tool retired; use verity_delegate with explicit execution and mode"
                        .to_string(),
                ),
                "verity_merge_approved" => exec_merge_approved(tool_args),
                _ => {
                    return Some(jsonrpc_error(
                        &id_str,
                        -32602,
                        &format!("unknown tool '{}'", tool_name),
                    ));
                }
            };
            match outcome {
                Ok((payload, is_err)) => Some(tool_text_response(&id_str, &payload, is_err)),
                Err(error) => Some(tool_text_response(&id_str, &error, true)),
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

const MAX_CONCURRENT_DELEGATES: usize = 8;

type ActiveTasks = Arc<Mutex<BTreeMap<String, Arc<AtomicBool>>>>;

struct ActiveTaskGuard {
    tasks: ActiveTasks,
    id: String,
}

impl Drop for ActiveTaskGuard {
    fn drop(&mut self) {
        let mut tasks = self.tasks.lock().unwrap_or_else(|error| error.into_inner());
        tasks.remove(&self.id);
    }
}

fn cancel_active(tasks: &ActiveTasks) {
    let tasks = tasks.lock().unwrap_or_else(|error| error.into_inner());
    for token in tasks.values() {
        token.store(true, Ordering::Relaxed);
    }
}

enum StdioEvent {
    Input(io::Result<String>),
    Eof,
    Shutdown,
    OutputError(io::Error),
}

/// Minimal local STDIO MCP server (JSON-RPC 2.0) exposing Verity's
/// verified-subagent workflow to any MCP-compatible host coding agent.
pub fn run_mcp_stdio() -> io::Result<()> {
    let stdout = Arc::new(Mutex::new(io::stdout()));
    let active = ActiveTasks::default();
    let shutdown = Arc::new(AtomicBool::new(false));
    let (events, incoming) = mpsc::sync_channel(4);
    let signal_tasks = active.clone();
    let signal_events = events.clone();
    let signal_shutdown = shutdown.clone();
    ctrlc::set_handler(move || {
        signal_shutdown.store(true, Ordering::Relaxed);
        cancel_active(&signal_tasks);
        let _ = signal_events.try_send(StdioEvent::Shutdown);
    })
    .map_err(io::Error::other)?;
    let write = move |response: &str| -> io::Result<()> {
        let mut output = stdout
            .lock()
            .map_err(|_| io::Error::other("MCP output lock poisoned"))?;
        output.write_all(response.as_bytes())?;
        output.flush()
    };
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
    serve_mcp(
        incoming,
        events,
        &active,
        &shutdown,
        write,
        handle_mcp_envelope,
    )
}

fn take_output_error(output_error: &Mutex<Option<io::Error>>) -> Option<io::Error> {
    output_error
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .take()
}

fn serve_mcp(
    incoming: mpsc::Receiver<StdioEvent>,
    events: mpsc::SyncSender<StdioEvent>,
    active: &ActiveTasks,
    shutdown: &AtomicBool,
    write: impl Fn(&str) -> io::Result<()> + Clone + Send + 'static,
    handle: impl Fn(&JsonValue, McpEnvelope<'_>, Option<Arc<AtomicBool>>) -> Option<String>
        + Clone
        + Send
        + 'static,
) -> io::Result<()> {
    let mut delegates: Vec<JoinHandle<()>> = vec![];
    let output_failed = Arc::new(AtomicBool::new(false));
    let output_error: Arc<Mutex<Option<io::Error>>> = Arc::new(Mutex::new(None));
    let result = monitor_mcp(
        &incoming,
        &events,
        active,
        shutdown,
        &output_failed,
        &output_error,
        &write,
        &handle,
        &mut delegates,
    );
    drop(incoming);
    cancel_active(active);
    let until = Instant::now() + Duration::from_secs(20);
    let mut cleanup = Ok(());
    for delegate in delegates {
        cleanup = cleanup.and(join_until(delegate, until));
    }
    let result = result.and_then(|()| {
        if let Some(error) = take_output_error(&output_error) {
            Err(error)
        } else {
            Ok(())
        }
    });
    result.and(cleanup)
}

#[allow(clippy::too_many_arguments)]
fn monitor_mcp(
    incoming: &mpsc::Receiver<StdioEvent>,
    events: &mpsc::SyncSender<StdioEvent>,
    active: &ActiveTasks,
    shutdown: &AtomicBool,
    output_failed: &Arc<AtomicBool>,
    output_error: &Arc<Mutex<Option<io::Error>>>,
    write: &(impl Fn(&str) -> io::Result<()> + Clone + Send + 'static),
    handle: &(impl Fn(&JsonValue, McpEnvelope<'_>, Option<Arc<AtomicBool>>) -> Option<String>
          + Clone
          + Send
          + 'static),
    delegates: &mut Vec<JoinHandle<()>>,
) -> io::Result<()> {
    while let Ok(event) = incoming.recv() {
        let line = match event {
            StdioEvent::OutputError(error) => return Err(error),
            StdioEvent::Input(line) => {
                if output_failed.load(Ordering::Relaxed) {
                    if let Some(error) = take_output_error(output_error) {
                        return Err(error);
                    }
                    return Err(io::Error::other("MCP output failed"));
                }
                if shutdown.load(Ordering::Relaxed) {
                    break;
                }
                line?
            }
            StdioEvent::Eof | StdioEvent::Shutdown => break,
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
                enum SlotError {
                    Duplicate,
                    CapacityExceeded,
                }
                let slot = {
                    let mut tasks = active
                        .lock()
                        .map_err(|_| io::Error::other("MCP task lock poisoned"))?;
                    if tasks.contains_key(&id) {
                        Err(SlotError::Duplicate)
                    } else if tasks.len() >= MAX_CONCURRENT_DELEGATES {
                        Err(SlotError::CapacityExceeded)
                    } else {
                        tasks.insert(id.clone(), token.clone());
                        Ok(())
                    }
                };
                match slot {
                    Ok(()) => {}
                    Err(SlotError::Duplicate) => {
                        write(&jsonrpc_error(&id, -32600, "request id is already active"))?;
                        continue;
                    }
                    Err(SlotError::CapacityExceeded) => {
                        write(&jsonrpc_error(
                            &id,
                            -32000,
                            "too many concurrent verity_delegate requests (limit 8)",
                        ))?;
                        continue;
                    }
                }
                let write = write.clone();
                let handle = handle.clone();
                let events = events.clone();
                let tasks = active.clone();
                let output_failed = output_failed.clone();
                let output_error = output_error.clone();
                delegates.push(std::thread::spawn(move || {
                    let _guard = ActiveTaskGuard {
                        tasks: tasks.clone(),
                        id: id.clone(),
                    };
                    let delegate_envelope = McpEnvelope {
                        method: "tools/call",
                        id: Some(id),
                    };
                    let result = handle(&req, delegate_envelope, Some(token))
                        .map_or(Ok(()), |response| write(&response));
                    drop(_guard);
                    if let Err(error) = result {
                        cancel_active(&tasks);
                        output_failed.store(true, Ordering::Relaxed);
                        if let Err(mpsc::TrySendError::Full(StdioEvent::OutputError(error))) =
                            events.try_send(StdioEvent::OutputError(error))
                        {
                            let mut slot = output_error
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            if slot.is_none() {
                                *slot = Some(error);
                            }
                        }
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
        let (events, incoming) = mpsc::sync_channel(4);
        let worker_events = events.clone();
        let (started, started_rx) = mpsc::channel();
        let (finished, finished_rx) = mpsc::channel();
        let (done, done_rx) = mpsc::channel();
        std::thread::spawn(move || {
            let result = serve_mcp(
                incoming,
                worker_events,
                &ActiveTasks::default(),
                &AtomicBool::new(false),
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

    #[test]
    fn shutdown_event_cancels_active_delegate_and_exits_cleanly() {
        let (events, incoming) = mpsc::sync_channel(4);
        let worker_events = events.clone();
        let (started, started_rx) = mpsc::channel();
        let (finished, finished_rx) = mpsc::channel();
        let (done, done_rx) = mpsc::channel();
        let shutdown = Arc::new(AtomicBool::new(false));
        let server_shutdown = shutdown.clone();
        std::thread::spawn(move || {
            let result = serve_mcp(
                incoming,
                worker_events,
                &ActiveTasks::default(),
                &server_shutdown,
                |_| Ok(()),
                move |_, _, token| {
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
        shutdown.store(true, Ordering::Relaxed);
        events.send(StdioEvent::Shutdown).unwrap();
        done_rx
            .recv_timeout(Duration::from_secs(4))
            .unwrap()
            .expect("shutdown should exit cleanly");
        finished_rx
            .try_recv()
            .expect("active delegate should have stopped before exit");
    }

    #[test]
    fn panicking_delegate_releases_active_request_id() {
        let active = ActiveTasks::default();
        let (events, incoming) = mpsc::sync_channel(4);
        let worker_events = events.clone();
        let server_active = active.clone();
        let (done, done_rx) = mpsc::channel();
        std::thread::spawn(move || {
            let result = serve_mcp(
                incoming,
                worker_events,
                &server_active,
                &AtomicBool::new(false),
                |_| Ok(()),
                |_, _, _| panic!("simulated worker panic"),
            );
            let _ = done.send(result);
        });
        events.send(delegate_request(7)).unwrap();
        events.send(StdioEvent::Eof).unwrap();
        let _ = done_rx.recv_timeout(Duration::from_secs(4)).unwrap();
        assert!(active.lock().unwrap().is_empty());
    }

    #[test]
    fn concurrent_delegate_cap_rejects_excess_and_output_error_never_blocks_on_full_channel() {
        // 1. Cap at MAX_CONCURRENT_DELEGATES (8): 9th concurrent delegate gets JSON-RPC error -32000.
        let (events, incoming) = mpsc::sync_channel(16);
        let worker_events = events.clone();
        let (started_tx, started_rx) = mpsc::channel();
        let (written_tx, written_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();
        let shutdown = Arc::new(AtomicBool::new(false));
        let server_shutdown = shutdown.clone();
        std::thread::spawn(move || {
            let result = serve_mcp(
                incoming,
                worker_events,
                &ActiveTasks::default(),
                &server_shutdown,
                move |resp| {
                    let _ = written_tx.send(resp.to_string());
                    Ok(())
                },
                move |_, _, token| {
                    let _ = started_tx.send(());
                    let token = token.unwrap();
                    let until = Instant::now() + Duration::from_secs(5);
                    while !token.load(Ordering::Relaxed) && Instant::now() < until {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    None
                },
            );
            let _ = done_tx.send(result);
        });
        for id in 1..=(MAX_CONCURRENT_DELEGATES as u32) {
            events.send(delegate_request(id)).unwrap();
        }
        for _ in 0..MAX_CONCURRENT_DELEGATES {
            started_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        }
        events
            .send(delegate_request((MAX_CONCURRENT_DELEGATES + 1) as u32))
            .unwrap();
        let rejected = written_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(rejected.contains("-32000"), "{rejected}");
        assert!(rejected.contains("too many concurrent"), "{rejected}");
        shutdown.store(true, Ordering::Relaxed);
        events.send(StdioEvent::Shutdown).unwrap();
        done_rx
            .recv_timeout(Duration::from_secs(4))
            .unwrap()
            .unwrap();

        // 2. OutputError must not block even when the bounded events channel is completely full.
        let (events, incoming) = mpsc::sync_channel(1);
        let worker_events = events.clone();
        let (done_tx, done_rx) = mpsc::channel();
        let (failing_tx, failing_rx) = mpsc::channel();
        std::thread::spawn(move || {
            let result = serve_mcp(
                incoming,
                worker_events,
                &ActiveTasks::default(),
                &AtomicBool::new(false),
                |_| Err(io::Error::new(io::ErrorKind::BrokenPipe, "stdout full")),
                move |_, _, _| {
                    let _ = failing_tx.send(());
                    std::thread::sleep(Duration::from_millis(50));
                    Some("payload".into())
                },
            );
            let _ = done_tx.send(result);
        });
        events.send(delegate_request(1)).unwrap();
        failing_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        // Saturate the 1-slot channel with an input event so try_send hits Full.
        let _ = events.try_send(StdioEvent::Input(Ok(" ".into())));
        let _ = events.try_send(StdioEvent::Eof);
        let err = done_rx
            .recv_timeout(Duration::from_secs(4))
            .unwrap()
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::BrokenPipe);
    }
}
