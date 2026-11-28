use std::fmt;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};
use verity_core::json::{escape_json_string, parse_json, JsonValue};
use verity_core::pi_wire::{WireRole, WireStopReason};

const MAX_RPC_BYTES: usize = 16 * 1024 * 1024;
const MAX_RPC_DEPTH: usize = 128;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[cfg(windows)]
fn apply_no_window(cmd: &mut Command) {
    use std::os::windows::process::CommandExt;
    cmd.creation_flags(CREATE_NO_WINDOW);
}

/// Resolves the Pi CLI executable name across platforms.
/// On Windows, npm global shims are `.cmd` files, so `"pi"` resolves to
/// `pi.exe` / `pi.cmd` on `PATH` or `%APPDATA%\npm\pi.cmd` before falling back to `"pi.cmd"`.
pub fn resolve_pi_program(program: &str) -> String {
    #[cfg(windows)]
    {
        if program == "pi" {
            if let Some(paths) = std::env::var_os("PATH") {
                for dir in std::env::split_paths(&paths) {
                    let exe = dir.join("pi.exe");
                    if exe.is_file() {
                        return exe.to_string_lossy().to_string();
                    }
                    let cmd = dir.join("pi.cmd");
                    if cmd.is_file() {
                        return cmd.to_string_lossy().to_string();
                    }
                }
            }
            if let Some(appdata) = std::env::var_os("APPDATA") {
                let npm_cmd = PathBuf::from(appdata).join("npm").join("pi.cmd");
                if npm_cmd.is_file() {
                    return npm_cmd.to_string_lossy().to_string();
                }
            }
            return "pi.cmd".to_string();
        }
    }
    program.to_string()
}

#[derive(Debug, Clone)]
pub struct PiRpcConfig {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub timeout: Duration,
    pub max_tool_calls: usize,
}

impl PiRpcConfig {
    pub fn default_pi(cwd: PathBuf, read_only: bool) -> Self {
        let mut args = vec![
            "--mode".to_string(),
            "rpc".to_string(),
            "--no-session".to_string(),
        ];
        if read_only {
            args.push("--no-extensions".to_string());
            args.push("--no-prompt-templates".to_string());
            args.push("--tools".to_string());
            args.push("read,grep,find,ls".to_string());
        }
        Self {
            program: resolve_pi_program("pi"),
            args,
            cwd,
            timeout: Duration::from_secs(300),
            max_tool_calls: 64,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PiRpcError {
    SpawnFailed(String),
    Io(String),
    Timeout,
    ToolCallBudgetExceeded { used: usize, limit: usize },
    Protocol(String),
}

impl fmt::Display for PiRpcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PiRpcError::SpawnFailed(m) => write!(f, "failed to spawn pi rpc: {}", m),
            PiRpcError::Io(m) => write!(f, "pi rpc io error: {}", m),
            PiRpcError::Timeout => write!(f, "pi rpc worker exceeded wall-clock timeout"),
            PiRpcError::ToolCallBudgetExceeded { used, limit } => {
                write!(f, "tool call budget exceeded ({}/{})", used, limit)
            }
            PiRpcError::Protocol(m) => write!(f, "pi rpc protocol error: {}", m),
        }
    }
}

impl std::error::Error for PiRpcError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PiPromptResult {
    pub final_text: String,
    pub tool_calls: usize,
    pub settled: bool,
}

fn kill_child(child: &mut Child) {
    #[cfg(unix)]
    {
        unsafe extern "C" {
            fn kill(pid: std::ffi::c_int, sig: std::ffi::c_int) -> std::ffi::c_int;
        }
        let _ = unsafe { kill(-(child.id() as std::ffi::c_int), 9) };
    }
    #[cfg(windows)]
    {
        let mut cmd = Command::new("taskkill");
        cmd.args(["/PID", &child.id().to_string(), "/T", "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        apply_no_window(&mut cmd);
        let _ = cmd.status();
    }
    let _ = child.kill();
    let _ = child.wait();
}

pub fn run_selected_pi_prompt(
    cfg: &PiRpcConfig,
    execution: &verity_core::delegation::Execution,
    environment: &[(String, String)],
    prompt_text: &str,
    cancelled: &std::sync::atomic::AtomicBool,
    evidence: &std::path::Path,
) -> Result<PiPromptResult, PiRpcError> {
    use std::sync::atomic::Ordering;
    let started = Instant::now();
    if cancelled.load(Ordering::Relaxed) {
        return Err(PiRpcError::Protocol("cancelled".into()));
    }
    if cfg.timeout.is_zero() {
        return Err(PiRpcError::Timeout);
    }
    let mut cmd = Command::new(resolve_pi_program(&cfg.program));
    cmd.args(&cfg.args).current_dir(&cfg.cwd);
    crate::process::clean_environment(&mut cmd);
    cmd.envs(environment.iter().map(|(k, v)| (k, v)));
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(
        std::fs::File::create(evidence.with_extension("stderr"))
            .map_err(|e| PiRpcError::Io(e.to_string()))?,
    );
    crate::process::prepare(&mut cmd);
    let mut child = cmd
        .spawn()
        .map_err(|e| PiRpcError::SpawnFailed(e.to_string()))?;
    let mut writer = None;
    let mut reader_thread = None;
    let result = (|| {
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| PiRpcError::Io("missing stdin".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| PiRpcError::Io("missing stdout".into()))?;
        let (sender, receiver) = mpsc::sync_channel(8);
        reader_thread = Some(
            std::thread::Builder::new()
                .spawn(move || {
                    let mut reader = BufReader::new(stdout);
                    loop {
                        let mut line = String::new();
                        let value = match reader
                            .by_ref()
                            .take((MAX_RPC_BYTES + 1) as u64)
                            .read_line(&mut line)
                        {
                            Ok(0) => return,
                            Ok(n) if n > MAX_RPC_BYTES || !line.ends_with('\n') => {
                                Err("oversized or unterminated RPC event".to_string())
                            }
                            Ok(_) => Ok(line),
                            Err(e) => Err(e.to_string()),
                        };
                        let stop = value.is_err();
                        if sender.send(value).is_err() || stop {
                            return;
                        }
                    }
                })
                .map_err(|e| PiRpcError::Io(e.to_string()))?,
        );
        let (requests, writes) = mpsc::sync_channel::<String>(1);
        let (written, completions) = mpsc::channel();
        writer = Some(
            std::thread::Builder::new()
                .spawn(move || {
                    while let Ok(payload) = writes.recv() {
                        let result = stdin
                            .write_all(payload.as_bytes())
                            .and_then(|_| stdin.write_all(b"\n"))
                            .and_then(|_| stdin.flush())
                            .map_err(|e| e.to_string());
                        let _ = written.send(result.clone());
                        result?;
                    }
                    Ok::<(), String>(())
                })
                .map_err(|e| PiRpcError::Io(e.to_string()))?,
        );
        let mut transcript = std::fs::File::create(evidence.with_extension("jsonl"))
            .map_err(|e| PiRpcError::Io(e.to_string()))?;
        let mut bytes = 0usize;
        let mut receive = || -> Result<JsonValue, PiRpcError> {
            loop {
                if cancelled.load(Ordering::Relaxed) {
                    return Err(PiRpcError::Protocol("cancelled".into()));
                }
                let remaining = cfg
                    .timeout
                    .checked_sub(started.elapsed())
                    .ok_or(PiRpcError::Timeout)?;
                let line = match receiver.recv_timeout(remaining.min(Duration::from_millis(100))) {
                    Ok(value) => value.map_err(PiRpcError::Io)?,
                    Err(RecvTimeoutError::Timeout) => continue,
                    Err(RecvTimeoutError::Disconnected) => {
                        return Err(PiRpcError::Protocol(
                            "worker closed stdout before settling".into(),
                        ))
                    }
                };
                if line.trim().is_empty() {
                    continue;
                }
                bytes = bytes.saturating_add(line.len());
                if bytes > 64 * 1024 * 1024 {
                    return Err(PiRpcError::Protocol("RPC transcript limit exceeded".into()));
                }
                transcript
                    .write_all(line.as_bytes())
                    .map_err(|e| PiRpcError::Io(e.to_string()))?;
                check_record_depth(&line)?;
                return parse_json(&line).map_err(|e| PiRpcError::Protocol(e.to_string()));
            }
        };
        let send = |value: serde_json::Value| -> Result<(), PiRpcError> {
            let payload =
                serde_json::to_string(&value).map_err(|e| PiRpcError::Protocol(e.to_string()))?;
            if payload.len() > MAX_RPC_BYTES {
                return Err(PiRpcError::Protocol("RPC request limit exceeded".into()));
            }
            requests
                .send(payload)
                .map_err(|e| PiRpcError::Io(e.to_string()))?;
            loop {
                if cancelled.load(Ordering::Relaxed) {
                    return Err(PiRpcError::Protocol("cancelled".into()));
                }
                let remaining = cfg
                    .timeout
                    .checked_sub(started.elapsed())
                    .ok_or(PiRpcError::Timeout)?;
                match completions.recv_timeout(remaining.min(Duration::from_millis(100))) {
                    Ok(result) => return result.map_err(PiRpcError::Io),
                    Err(RecvTimeoutError::Timeout) => continue,
                    Err(RecvTimeoutError::Disconnected) => {
                        return Err(PiRpcError::Io("RPC stdin writer stopped".into()))
                    }
                }
            }
        };
        let mut request = |value: serde_json::Value| -> Result<JsonValue, PiRpcError> {
            let id = value["id"].as_str().unwrap_or_default().to_string();
            send(value)?;
            loop {
                let event = receive()?;
                if event.get("type").and_then(JsonValue::as_str) == Some("error") {
                    return Err(protocol_error(&event, "error", "selection failed"));
                }
                if event.get("type").and_then(JsonValue::as_str) == Some("response")
                    && event.get("id").and_then(JsonValue::as_str) == Some(&id)
                {
                    if event.get("success").and_then(JsonValue::as_bool) != Some(true) {
                        return Err(protocol_error(&event, "error", "selection rejected"));
                    }
                    return Ok(event);
                }
            }
        };
        request(
            serde_json::json!({"id":"verity-model", "type":"set_model", "provider":execution.provider, "modelId":execution.model}),
        )?;
        if let Some(thinking) = &execution.thinking {
            request(
                serde_json::json!({"id":"verity-thinking", "type":"set_thinking_level", "level":thinking}),
            )?;
        }
        let state = request(serde_json::json!({"id":"verity-state", "type":"get_state"}))?;
        let data = state
            .get("data")
            .ok_or_else(|| PiRpcError::Protocol("missing state data".into()))?;
        let model = data
            .get("model")
            .ok_or_else(|| PiRpcError::Protocol("missing selected model".into()))?;
        if model.get("provider").and_then(JsonValue::as_str) != Some(execution.provider.as_str())
            || model
                .get("id")
                .or_else(|| model.get("modelId"))
                .and_then(JsonValue::as_str)
                != Some(execution.model.as_str())
        {
            return Err(PiRpcError::Protocol(
                "selected model/provider mismatch; no fallback allowed".into(),
            ));
        }
        if execution.thinking.as_deref().is_some_and(|level| {
            data.get("thinkingLevel").and_then(JsonValue::as_str) != Some(level)
        }) {
            return Err(PiRpcError::Protocol(
                "selected thinking level mismatch".into(),
            ));
        }
        drop(request);
        send(serde_json::json!({"id":"verity-task", "type":"prompt", "message":prompt_text}))?;
        let mut turn = PromptTurn::default();
        loop {
            let event = receive()?;
            if turn.accept(&event, "verity-task", cfg.max_tool_calls)? {
                return turn.finish();
            }
        }
    })();
    crate::process::terminate(&mut child);
    let write_result = writer
        .map(|thread| {
            thread
                .join()
                .unwrap_or_else(|_| Err("RPC stdin writer panicked".into()))
        })
        .unwrap_or(Ok(()));
    if let Err(error) = &write_result {
        let _ = std::fs::write(evidence.with_extension("stdin-error"), error);
    }
    let read_result = reader_thread
        .map(|thread| thread.join())
        .transpose()
        .map(|_| ())
        .map_err(|_| PiRpcError::Io("RPC stdout reader panicked".into()));
    if cancelled.load(Ordering::Relaxed) {
        Err(PiRpcError::Protocol("cancelled".into()))
    } else if started.elapsed() >= cfg.timeout {
        Err(PiRpcError::Timeout)
    } else {
        write_result.map_err(PiRpcError::Io)?;
        read_result?;
        result
    }
}

/// Extracts text delta from either nested Pi `assistantMessageEvent` (`text_delta`)
/// or top-level `delta` fields on a `message_update` event.
fn extract_text_delta(val: &JsonValue) -> Option<&str> {
    if let Some(ame) = val.get("assistantMessageEvent") {
        return match ame.get("type").and_then(JsonValue::as_str) {
            Some("text_delta") => ame
                .get("delta")
                .or_else(|| ame.get("text"))
                .and_then(JsonValue::as_str),
            _ => None,
        };
    }
    val.get("delta").and_then(JsonValue::as_str)
}

/// Runs one RPC prompt against a trusted local worker command.
pub fn run_pi_prompt(
    cfg: &PiRpcConfig,
    prompt_id: &str,
    prompt_text: &str,
) -> Result<PiPromptResult, PiRpcError> {
    let mut cmd = Command::new(resolve_pi_program(&cfg.program));
    cmd.args(&cfg.args).current_dir(&cfg.cwd);
    run_turn(cmd, cfg, prompt_id, prompt_text)
}

fn run_turn(
    mut cmd: Command,
    cfg: &PiRpcConfig,
    prompt_id: &str,
    prompt_text: &str,
) -> Result<PiPromptResult, PiRpcError> {
    let started = Instant::now();
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    #[cfg(windows)]
    apply_no_window(&mut cmd);

    let mut child = cmd
        .spawn()
        .map_err(|error| PiRpcError::SpawnFailed(error.to_string()))?;
    let outcome = drive_turn(&mut child, cfg, prompt_id, prompt_text, started);
    kill_child(&mut child);
    outcome
}

fn drive_turn(
    child: &mut Child,
    cfg: &PiRpcConfig,
    prompt_id: &str,
    prompt_text: &str,
    started: Instant,
) -> Result<PiPromptResult, PiRpcError> {
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| PiRpcError::Io("missing child stdin".to_string()))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| PiRpcError::Io("missing child stdout".to_string()))?;

    if prompt_id.len().saturating_add(prompt_text.len()) > MAX_RPC_BYTES {
        return Err(PiRpcError::Protocol("RPC prompt exceeds size limit".into()));
    }
    let payload = format!(
        "{{\"id\":{},\"type\":\"prompt\",\"message\":{}}}\n",
        escape_json_string(prompt_id),
        escape_json_string(prompt_text)
    );
    if payload.len() > MAX_RPC_BYTES {
        return Err(PiRpcError::Protocol("RPC prompt exceeds size limit".into()));
    }
    let (events, lines) = mpsc::sync_channel(1);
    let write_errors = events.clone();
    let (_keep_stdin_open, finished) = mpsc::channel::<()>();
    std::thread::Builder::new()
        .spawn(move || {
            if let Err(error) = stdin
                .write_all(payload.as_bytes())
                .and_then(|_| stdin.flush())
            {
                if error.kind() != std::io::ErrorKind::BrokenPipe {
                    let _ = write_errors.send(Err(PiRpcError::Io(error.to_string())));
                }
            } else {
                let _ = finished.recv();
            }
        })
        .map_err(|e| PiRpcError::Io(e.to_string()))?;
    std::thread::Builder::new()
        .spawn(move || {
            let mut reader = BufReader::new(stdout);
            loop {
                let mut line = String::new();
                let event = match reader
                    .by_ref()
                    .take((MAX_RPC_BYTES + 1) as u64)
                    .read_line(&mut line)
                {
                    Ok(0) => Ok(None),
                    Ok(size) if size > MAX_RPC_BYTES => {
                        Err(PiRpcError::Protocol("RPC record exceeds size limit".into()))
                    }
                    Ok(_) if !line.ends_with('\n') => {
                        Err(PiRpcError::Protocol("unterminated RPC record".into()))
                    }
                    Ok(_) => Ok(Some(line)),
                    Err(e) => Err(PiRpcError::Io(e.to_string())),
                };
                let terminal = !matches!(event, Ok(Some(_)));
                if events.send(event).is_err() || terminal {
                    return;
                }
            }
        })
        .map_err(|e| PiRpcError::Io(e.to_string()))?;

    let mut turn = PromptTurn::default();
    loop {
        let remaining = cfg
            .timeout
            .checked_sub(started.elapsed())
            .ok_or(PiRpcError::Timeout)?;
        let line = lines.recv_timeout(remaining).map_err(|e| match e {
            RecvTimeoutError::Timeout => PiRpcError::Timeout,
            RecvTimeoutError::Disconnected => PiRpcError::Io("RPC pipe readers stopped".into()),
        })??;
        let line = line
            .ok_or_else(|| PiRpcError::Protocol("worker closed stdout before settling".into()))?;
        if line.trim().is_empty() {
            continue;
        }
        check_record_depth(&line)?;
        let event = parse_json(&line).map_err(|e| PiRpcError::Protocol(e.to_string()))?;
        let settled = turn.accept(&event, prompt_id, cfg.max_tool_calls)?;
        if started.elapsed() >= cfg.timeout {
            return Err(PiRpcError::Timeout);
        }
        if settled {
            return turn.finish();
        }
    }
}

fn check_record_depth(line: &str) -> Result<(), PiRpcError> {
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    for byte in line.bytes() {
        if escaped {
            escaped = false;
            continue;
        }
        match byte {
            b'\\' if in_string => escaped = true,
            b'"' => in_string = !in_string,
            b'[' | b'{' if !in_string => {
                depth += 1;
                if depth > MAX_RPC_DEPTH {
                    return Err(PiRpcError::Protocol(
                        "RPC record exceeds nesting limit".into(),
                    ));
                }
            }
            b']' | b'}' if !in_string => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    Ok(())
}

#[derive(Default)]
struct PromptTurn {
    text: String,
    tool_calls: usize,
    assistant_failure: Option<String>,
}

impl PromptTurn {
    fn accept(
        &mut self,
        event: &JsonValue,
        prompt_id: &str,
        tool_limit: usize,
    ) -> Result<bool, PiRpcError> {
        let event_type = event
            .get("type")
            .and_then(JsonValue::as_str)
            .ok_or_else(|| PiRpcError::Protocol("missing RPC event type".into()))?;
        match event_type {
            "response" if event.get("id").and_then(JsonValue::as_str) == Some(prompt_id) => {
                if event.get("command").and_then(JsonValue::as_str) != Some("prompt") {
                    return Err(PiRpcError::Protocol(
                        "unexpected command in prompt response".into(),
                    ));
                }
                match event.get("success").and_then(JsonValue::as_bool) {
                    Some(true) => {
                        if event
                            .get("data")
                            .and_then(|data| data.get("disposition"))
                            .and_then(JsonValue::as_str)
                            == Some("handled")
                        {
                            return Err(PiRpcError::Protocol(
                                "worker handled the prompt without starting a run".into(),
                            ));
                        }
                    }
                    Some(false) => return Err(protocol_error(event, "error", "prompt rejected")),
                    None => {
                        return Err(PiRpcError::Protocol(
                            "missing prompt response status".into(),
                        ))
                    }
                }
            }
            "error" => return Err(protocol_error(event, "error", "worker error")),
            "agent_settled" if event.get("aborted").and_then(JsonValue::as_bool) == Some(true) => {
                return Err(PiRpcError::Protocol("prompt aborted".into()));
            }
            "agent_start" => {
                self.assistant_failure = None;
                self.text.clear();
            }
            "message_start" if event.get("message").is_some_and(is_assistant) => self.text.clear(),
            "message_update" => {
                if let Some(delta) = extract_text_delta(event) {
                    if self.text.len().saturating_add(delta.len()) > MAX_RPC_BYTES {
                        return Err(PiRpcError::Protocol("RPC answer exceeds size limit".into()));
                    }
                    self.text.push_str(delta);
                }
            }
            "message_end" => {
                if let Some(message) = event.get("message").filter(|message| is_assistant(message))
                {
                    self.record_message(message);
                }
            }
            "tool_call" | "tool_execution_start" => {
                self.tool_calls += 1;
                if self.tool_calls > tool_limit {
                    return Err(PiRpcError::ToolCallBudgetExceeded {
                        used: self.tool_calls,
                        limit: tool_limit,
                    });
                }
            }
            "auto_retry_end"
                if event.get("success").and_then(JsonValue::as_bool) == Some(false) =>
            {
                return Err(protocol_error(
                    event,
                    "finalError",
                    "automatic retry failed",
                ));
            }
            "agent_end" => {
                if let Some(message) = event
                    .get("messages")
                    .and_then(JsonValue::as_array)
                    .and_then(|messages| {
                        messages.iter().rev().find(|message| is_assistant(message))
                    })
                {
                    self.record_message(message);
                }
                match event.get("willRetry").and_then(JsonValue::as_bool) {
                    Some(true) => self.text.clear(),
                    Some(false) => {}
                    None => return Ok(self.settle(event)),
                }
            }
            "agent_settled" => return Ok(self.settle(event)),
            _ => {}
        }
        Ok(false)
    }

    fn record_message(&mut self, message: &JsonValue) {
        let reason = message
            .get("stopReason")
            .or_else(|| message.get("stop_reason"))
            .and_then(JsonValue::as_str)
            .map(WireStopReason::parse_str);
        let error = message
            .get("errorMessage")
            .and_then(JsonValue::as_str)
            .filter(|s| !s.is_empty());
        self.assistant_failure = match reason {
            Some(WireStopReason::Error) => Some(error.unwrap_or("assistant failed").into()),
            Some(WireStopReason::Aborted) => Some(error.unwrap_or("prompt aborted").into()),
            Some(WireStopReason::Length) => {
                Some(error.unwrap_or("assistant reached the token limit").into())
            }
            _ => error.map(str::to_string),
        };
        if let Some(parts) = message.get("content").and_then(JsonValue::as_array) {
            self.text = parts
                .iter()
                .filter(|part| part.get("type").and_then(JsonValue::as_str) == Some("text"))
                .filter_map(|part| part.get("text").and_then(JsonValue::as_str))
                .collect();
        }
    }

    fn settle(&mut self, event: &JsonValue) -> bool {
        if self.text.is_empty() {
            if let Some(summary) = event.get("summary").and_then(JsonValue::as_str) {
                self.text.push_str(summary);
            }
        }
        true
    }

    fn finish(self) -> Result<PiPromptResult, PiRpcError> {
        if let Some(error) = self.assistant_failure {
            return Err(PiRpcError::Protocol(error));
        }
        Ok(PiPromptResult {
            final_text: self.text,
            tool_calls: self.tool_calls,
            settled: true,
        })
    }
}

fn is_assistant(message: &JsonValue) -> bool {
    message
        .get("role")
        .and_then(JsonValue::as_str)
        .map(WireRole::parse_str)
        == Some(WireRole::Assistant)
}

fn protocol_error(event: &JsonValue, key: &str, fallback: &str) -> PiRpcError {
    PiRpcError::Protocol(
        event
            .get(key)
            .and_then(JsonValue::as_str)
            .unwrap_or(fallback)
            .into(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    fn shell_config(cwd: PathBuf, script: &str) -> PiRpcConfig {
        PiRpcConfig {
            program: "/bin/sh".into(),
            args: vec!["-c".into(), script.into()],
            cwd,
            timeout: Duration::from_secs(2),
            max_tool_calls: 2,
        }
    }

    #[cfg(unix)]
    fn shell_prompt(script: &str) -> Result<PiPromptResult, PiRpcError> {
        run_pi_prompt(
            &shell_config(std::env::current_dir().unwrap(), script),
            "test-prompt",
            "test message",
        )
    }

    #[cfg(unix)]
    #[test]
    fn waits_for_settlement_after_retry() {
        let result = shell_prompt(
            r#"read -r prompt
printf '%s\n' '{"type":"message_update","delta":"discarded"}'
printf '%s\n' '{"type":"agent_end","willRetry":true}'
printf '%s\n' '{"type":"message_update","delta":"answer"}'
printf '%s\n' '{"type":"agent_end","willRetry":false}'
printf '%s\n' '{"type":"agent_settled","aborted":false}'"#,
        )
        .unwrap();
        assert_eq!(result.final_text, "answer");
    }

    #[cfg(unix)]
    #[test]
    fn propagates_matching_prompt_rejection() {
        let result = shell_prompt(
            r#"read -r prompt
printf '%s\n' '{"type":"response","id":"different","command":"prompt","success":false,"error":"ignored"}'
printf '%s\n' '{"type":"response","id":"test-prompt","command":"prompt","success":false,"error":"no model"}'
printf '%s\n' '{"type":"agent_end"}'"#,
        );
        assert_eq!(result, Err(PiRpcError::Protocol("no model".into())));
    }

    #[cfg(unix)]
    #[test]
    fn keeps_stdin_open_until_settled() {
        let result = shell_prompt(
            r#"read -r prompt
(sleep 0.15; printf '%s\n' '{"type":"agent_settled","summary":"done"}') &
read -r unexpected || printf '%s\n' '{"type":"error","error":"stdin closed early"}'"#,
        )
        .unwrap();
        assert_eq!(result.final_text, "done");
    }

    #[cfg(unix)]
    #[test]
    fn times_out_when_worker_does_not_read_prompt() {
        let mut cfg = shell_config(std::env::current_dir().unwrap(), "sleep 5");
        cfg.timeout = Duration::from_millis(150);
        let started = Instant::now();
        let result = run_pi_prompt(&cfg, "test-prompt", &"a".repeat(256 * 1024));
        assert_eq!(result, Err(PiRpcError::Timeout));
        assert!(started.elapsed() < Duration::from_secs(3));
    }

    #[cfg(unix)]
    #[test]
    fn rejects_malformed_output_and_close_before_settlement() {
        for script in [
            r#"read -r prompt; printf '%s\n' 'invalid JSON' '{"type":"agent_end"}'"#,
            "read -r prompt",
        ] {
            assert!(matches!(shell_prompt(script), Err(PiRpcError::Protocol(_))));
        }
    }

    #[cfg(unix)]
    #[test]
    fn rejects_assistant_failure_at_settlement() {
        let result = shell_prompt(
            r#"read -r prompt
printf '%s\n' '{"type":"message_end","message":{"role":"assistant","stopReason":"error","errorMessage":"provider failed"}}'
printf '%s\n' '{"type":"agent_end","willRetry":false}'
printf '%s\n' '{"type":"agent_settled"}'"#,
        );
        assert_eq!(result, Err(PiRpcError::Protocol("provider failed".into())));
    }

    #[cfg(unix)]
    #[test]
    fn uses_final_assistant_message_when_no_text_was_streamed() {
        let result = shell_prompt(
            r#"read -r prompt
printf '%s\n' '{"type":"agent_end","messages":[{"role":"assistant","content":[{"type":"text","text":"before tool"}]},{"role":"assistant","stopReason":"stop","content":[{"type":"thinking","thinking":"private"},{"type":"text","text":"final "},{"type":"text","text":"answer"}]}]}'"#,
        )
        .unwrap();
        assert_eq!(result.final_text, "final answer");
    }

    #[test]
    fn limits_rpc_record_nesting() {
        assert!(check_record_depth(r#"{"summary":"[\"{]"}"#).is_ok());
        let deep = format!(
            "{}{}",
            "[".repeat(MAX_RPC_DEPTH + 1),
            "]".repeat(MAX_RPC_DEPTH + 1)
        );
        assert!(matches!(
            check_record_depth(&deep),
            Err(PiRpcError::Protocol(_))
        ));
    }

    #[test]
    fn extracts_nested_assistant_message_event_text_deltas_only() {
        let nested = parse_json(
            r#"{"type":"message_update","assistantMessageEvent":{"type":"text_delta","delta":"hello"}}"#,
        )
        .unwrap();
        assert_eq!(extract_text_delta(&nested), Some("hello"));

        let thinking = parse_json(
            r#"{"type":"message_update","assistantMessageEvent":{"type":"thinking_delta","delta":"secret"}}"#,
        )
        .unwrap();
        assert_eq!(extract_text_delta(&thinking), None);

        let flat = parse_json(r#"{"type":"message_update","delta":"world"}"#).unwrap();
        assert_eq!(extract_text_delta(&flat), Some("world"));

        let malformed =
            parse_json(r#"{"type":"message_update","delta":"bad","assistantMessageEvent":{}}"#)
                .unwrap();
        assert_eq!(extract_text_delta(&malformed), None);
    }
}
