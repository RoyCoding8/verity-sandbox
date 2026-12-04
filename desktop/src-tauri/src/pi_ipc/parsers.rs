use crate::attachments::PendingAttachment;
use crate::fs_util::opt_str;
use crate::pi_session::{extract_tool_output_text, truncate_tool_output, PiRpcResponse};
use crate::projects::{PiProject, PiSessionSummary};
use crate::providers::PublicProviderProfile;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use verity_core::json::{parse_json, JsonValue};

// ============================================================
// IPC Domain Types (matching desktop/ui/src/api/tauri.ts)
// ============================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThinkingLevel {
    Off,
    Minimal,
    Low,
    Medium,
    High,
    Xhigh,
}

impl ThinkingLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Minimal => "minimal",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Xhigh => "xhigh",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "off" => Some(Self::Off),
            "minimal" => Some(Self::Minimal),
            "low" => Some(Self::Low),
            "medium" => Some(Self::Medium),
            "high" => Some(Self::High),
            "xhigh" => Some(Self::Xhigh),
            _ => None,
        }
    }

    pub fn all() -> Vec<Self> {
        vec![
            Self::Off,
            Self::Minimal,
            Self::Low,
            Self::Medium,
            Self::High,
            Self::Xhigh,
        ]
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelOption {
    pub provider: String,
    pub model_id: String,
    pub label: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SlashOrSkillCommand {
    pub trigger: String,
    pub name: String,
    pub description: String,
    pub insert_text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PiToolCallState {
    pub id: String,
    pub name: String,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub partial_output: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "argsSummary"
    )]
    pub args_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "exitCode")]
    pub exit_code: Option<i32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PiTurnStep {
    Thinking { id: String, text: String },
    Text { id: String, text: String },
    ToolCall { tool: PiToolCallState },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PiChatMessage {
    pub id: String,
    pub role: String,
    pub content: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thinking: Option<String>,
    pub timestamp: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub streaming: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attachments: Option<Vec<PendingAttachment>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<PiToolCallState>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub steps: Option<Vec<PiTurnStep>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "customType"
    )]
    pub custom_type: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryTreeNode {
    pub id: String,
    pub parent_id: Option<String>,
    pub role: String,
    pub preview: String,
    pub timestamp: String,
    pub depth: usize,
    pub is_active_branch: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ForkCandidate {
    pub entry_id: String,
    pub role: String,
    pub preview: String,
    pub timestamp: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionWithMessages {
    pub session: PiSessionSummary,
    pub messages: Vec<PiChatMessage>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportHtmlResult {
    pub path: String,
    pub html: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RevertTurnResult {
    pub session: PiSessionSummary,
    pub messages: Vec<PiChatMessage>,
    pub restored_prompt: Option<String>,
    pub code_reverted: bool,
    pub reverted_files: Vec<String>,
    pub can_redo: bool,
    pub code_revert_note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RedoRevertResult {
    pub restored_files: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PiBootstrapData {
    pub projects: Vec<PiProject>,
    pub sessions: Vec<PiSessionSummary>,
    pub active_project_id: String,
    pub active_project_path: String,
    pub active_session_id: String,
    pub messages: Vec<PiChatMessage>,
    pub models: Vec<ModelOption>,
    pub selected_model: ModelOption,
    pub thinking_levels: Vec<ThinkingLevel>,
    pub thinking_level: ThinkingLevel,
    pub commands: Vec<SlashOrSkillCommand>,
    pub providers: Vec<PublicProviderProfile>,
}

pub(super) fn parse_data_json(resp: &PiRpcResponse) -> Option<JsonValue> {
    resp.data_json
        .as_deref()
        .and_then(|raw| parse_json(raw).ok())
}

fn opt_timestamp(val: &JsonValue, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|k| match val.get(k) {
        Some(JsonValue::String(s)) if !s.trim().is_empty() => Some(s.clone()),
        Some(JsonValue::Number(n)) if n.is_finite() && *n >= 0.0 => Some((*n as u64).to_string()),
        _ => None,
    })
}

fn opt_usize(val: &JsonValue, keys: &[&str]) -> Option<usize> {
    keys.iter().find_map(|k| match val.get(k) {
        Some(JsonValue::Number(n)) if *n >= 0.0 && n.is_finite() => Some(*n as usize),
        _ => None,
    })
}

pub(super) fn opt_bool(val: &JsonValue, keys: &[&str]) -> Option<bool> {
    keys.iter()
        .find_map(|k| val.get(k).and_then(JsonValue::as_bool))
}

fn opt_i32(val: &JsonValue, keys: &[&str]) -> Option<i32> {
    keys.iter().find_map(|k| match val.get(k) {
        Some(JsonValue::Number(n)) if n.is_finite() => {
            let rounded = n.trunc();
            if rounded == *n && rounded >= i32::MIN as f64 && rounded <= i32::MAX as f64 {
                Some(rounded as i32)
            } else {
                None
            }
        }
        _ => None,
    })
}

fn normalize_role(raw: Option<String>) -> String {
    match raw.as_deref() {
        Some("user") => "user".to_string(),
        Some("system") => "system".to_string(),
        Some("custom") | Some("notice") => "notice".to_string(),
        _ => "assistant".to_string(),
    }
}

fn extract_message_content(val: &JsonValue) -> String {
    match val.get("content") {
        Some(JsonValue::String(s)) => s.clone(),
        Some(JsonValue::Array(blocks)) => {
            let mut parts = Vec::new();
            for block in blocks {
                if let Some(text) = block.as_str() {
                    parts.push(text.to_string());
                } else if let Some(text) = opt_str(block, &["text", "content"]) {
                    parts.push(text);
                }
            }
            parts.join("\n")
        }
        _ => opt_str(val, &["text", "message"]).unwrap_or_default(),
    }
}

fn is_shell_tool_name(name: &str) -> bool {
    matches!(
        name.trim().to_ascii_lowercase().as_str(),
        "bash" | "shell" | "run_command" | "pwsh" | "sh" | "zsh" | "cmd" | "powershell"
    )
}

fn extract_tool_args_object(item: &JsonValue) -> Option<JsonValue> {
    let raw = item
        .get("arguments")
        .or_else(|| item.get("args"))
        .or_else(|| item.get("input"))?;
    match raw {
        JsonValue::Object(_) => Some(raw.clone()),
        JsonValue::String(s) => parse_json(s)
            .ok()
            .filter(|parsed| parsed.as_object().is_some()),
        _ => None,
    }
}

fn extract_mode_summary(args: &JsonValue) -> Option<String> {
    match args.get("mode") {
        Some(JsonValue::String(s)) if !s.trim().is_empty() => Some(s.trim().to_string()),
        Some(JsonValue::Object(_)) => opt_str(args.get("mode")?, &["kind"])
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
        _ => None,
    }
}

fn summarize_tool_args(args: &JsonValue) -> Option<String> {
    if let Some(task_id) = opt_str(args, &["task_id", "taskId"]).filter(|s| !s.trim().is_empty()) {
        let summary = match extract_mode_summary(args) {
            Some(mode) => format!("{} ({})", task_id.trim(), mode),
            None => task_id.trim().to_string(),
        };
        return summarize_tool_detail(&summary);
    }
    if let Some(primary) = opt_str(
        args,
        &[
            "path",
            "file_path",
            "filePath",
            "pattern",
            "query",
            "url",
            "target",
            "command",
            "goal",
        ],
    )
    .filter(|s| !s.trim().is_empty())
    {
        return summarize_tool_detail(primary.trim());
    }
    if let Some(mode) = extract_mode_summary(args) {
        return summarize_tool_detail(&mode);
    }
    None
}

fn extract_tool_result_exit_code(item: &JsonValue) -> Option<i32> {
    let keys = &["exitCode", "exit_code"];
    opt_i32(item, keys)
        .or_else(|| item.get("details").and_then(|d| opt_i32(d, keys)))
        .or_else(|| item.get("metadata").and_then(|m| opt_i32(m, keys)))
        .or_else(|| {
            item.get("result").and_then(|r| {
                opt_i32(r, keys).or_else(|| r.get("details").and_then(|d| opt_i32(d, keys)))
            })
        })
}

fn parse_tool_call_item(item: &JsonValue, fallback_index: usize) -> PiToolCallState {
    let name =
        opt_str(item, &["name", "toolName", "tool_name"]).unwrap_or_else(|| "tool".to_string());
    let args_obj = extract_tool_args_object(item);
    let command = opt_str(item, &["command"])
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            if is_shell_tool_name(&name) {
                args_obj
                    .as_ref()
                    .and_then(|args| opt_str(args, &["command", "cmd"]))
                    .filter(|s| !s.trim().is_empty())
            } else {
                None
            }
        });
    let args_summary = opt_str(item, &["argsSummary", "args_summary"])
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            if command.is_none() {
                args_obj.as_ref().and_then(summarize_tool_args)
            } else {
                None
            }
        });
    let exit_code = extract_tool_result_exit_code(item);

    PiToolCallState {
        id: opt_str(item, &["id", "toolCallId", "tool_call_id"])
            .unwrap_or_else(|| format!("tc-{}", fallback_index)),
        name,
        status: opt_str(item, &["status"]).unwrap_or_else(|| "done".to_string()),
        detail: opt_str(item, &["detail", "output", "error"]),
        partial_output: opt_str(item, &["partialOutput", "partial_output"])
            .map(truncate_tool_output),
        command,
        args_summary,
        exit_code,
    }
}

fn parse_tool_calls(val: &JsonValue) -> Option<Vec<PiToolCallState>> {
    let arr = val
        .get("toolCalls")
        .or_else(|| val.get("tool_calls"))
        .and_then(JsonValue::as_array)?;
    let parsed: Vec<PiToolCallState> = arr
        .iter()
        .enumerate()
        .map(|(idx, item)| parse_tool_call_item(item, idx + 1))
        .collect();
    if parsed.is_empty() {
        None
    } else {
        Some(parsed)
    }
}

fn is_tool_result_role(raw_role: Option<&str>) -> bool {
    matches!(raw_role, Some("toolResult" | "tool_result" | "tool"))
}

fn extract_content_blocks_text(blocks: &[JsonValue]) -> Option<String> {
    let mut parts = Vec::new();
    for block in blocks {
        if let Some(s) = block.as_str() {
            if !s.is_empty() {
                parts.push(s.to_string());
            }
        } else if block.as_object().is_some() {
            let is_text_or_untyped = matches!(
                block.get("type").and_then(JsonValue::as_str),
                Some("text") | None
            );
            if is_text_or_untyped {
                if let Some(t) = opt_str(block, &["text", "content"]).filter(|s| !s.is_empty()) {
                    parts.push(t);
                }
            }
        }
    }
    (!parts.is_empty()).then(|| parts.join("\n"))
}

fn extract_tool_result_output(item: &JsonValue) -> Option<String> {
    if let Some(content) = item.get("content") {
        match content {
            JsonValue::String(s) if !s.is_empty() => return Some(s.clone()),
            JsonValue::Array(blocks) => {
                if let Some(text) = extract_content_blocks_text(blocks) {
                    return Some(text);
                }
            }
            _ => {}
        }
    }
    for key in [
        "result",
        "output",
        "text",
        "errorMessage",
        "error_message",
        "error",
    ] {
        if let Some(v) = item.get(key) {
            if let Some(text) = extract_tool_output_text(v) {
                let trimmed = text.trim();
                if !trimmed.is_empty() && trimmed != "[]" && trimmed != "{}" {
                    return Some(text);
                }
            }
        }
    }
    None
}

fn summarize_tool_detail(text: &str) -> Option<String> {
    let first = text.lines().map(str::trim).find(|line| !line.is_empty())?;
    const MAX_DETAIL_BYTES: usize = 200;
    if first.len() > MAX_DETAIL_BYTES {
        let mut end = MAX_DETAIL_BYTES;
        while !first.is_char_boundary(end) {
            end -= 1;
        }
        Some(format!("{}...", &first[..end]))
    } else {
        Some(first.to_string())
    }
}

fn update_tool_call_state(
    tc: &mut PiToolCallState,
    status: &str,
    partial_output: Option<&str>,
    detail: Option<&str>,
    exit_code: Option<i32>,
) {
    tc.status = status.to_string();
    if let Some(output) = partial_output {
        tc.partial_output = Some(truncate_tool_output(output.to_string()));
    }
    if let Some(d) = detail {
        tc.detail = Some(d.to_string());
    }
    if let Some(code) = exit_code {
        tc.exit_code = Some(code);
    }
}

fn apply_tool_result(
    messages: &mut [PiChatMessage],
    tool_call_id: &str,
    status: &str,
    partial_output: Option<&str>,
    detail: Option<&str>,
    exit_code: Option<i32>,
) {
    for msg in messages.iter_mut().rev() {
        if msg.role != "assistant" {
            continue;
        }
        let mut matched = false;
        if let Some(calls) = msg.tool_calls.as_mut() {
            for tc in calls.iter_mut() {
                if tc.id == tool_call_id {
                    update_tool_call_state(tc, status, partial_output, detail, exit_code);
                    matched = true;
                }
            }
        }
        if let Some(steps) = msg.steps.as_mut() {
            for step in steps.iter_mut() {
                if let PiTurnStep::ToolCall { tool } = step {
                    if tool.id == tool_call_id {
                        update_tool_call_state(tool, status, partial_output, detail, exit_code);
                        matched = true;
                    }
                }
            }
        }
        if matched {
            return;
        }
    }
}

#[allow(clippy::type_complexity)]
fn parse_assistant_message_parts(
    msg_id: &str,
    item: &JsonValue,
) -> (
    String,
    Option<String>,
    Option<Vec<PiToolCallState>>,
    Option<Vec<PiTurnStep>>,
) {
    let mut text_parts = Vec::new();
    let mut thinking_parts = Vec::new();
    let mut tool_calls = Vec::new();
    let mut steps = Vec::new();

    match item.get("content") {
        Some(JsonValue::String(s)) => {
            if !s.is_empty() {
                text_parts.push(s.clone());
                steps.push(PiTurnStep::Text {
                    id: format!("{msg_id}-step-{}", steps.len() + 1),
                    text: s.clone(),
                });
            }
        }
        Some(JsonValue::Array(blocks)) => {
            for block in blocks {
                if let Some(s) = block.as_str() {
                    if !s.is_empty() {
                        text_parts.push(s.to_string());
                        steps.push(PiTurnStep::Text {
                            id: format!("{msg_id}-step-{}", steps.len() + 1),
                            text: s.to_string(),
                        });
                    }
                    continue;
                }
                match block.get("type").and_then(JsonValue::as_str) {
                    Some("thinking") | Some("reasoning") => {
                        if let Some(t) = opt_str(
                            block,
                            &[
                                "thinking",
                                "text",
                                "content",
                                "reasoning",
                                "reasoning_content",
                            ],
                        )
                        .filter(|s| !s.is_empty())
                        {
                            thinking_parts.push(t.clone());
                            steps.push(PiTurnStep::Thinking {
                                id: format!("{msg_id}-step-{}", steps.len() + 1),
                                text: t,
                            });
                        }
                    }
                    Some("text") => {
                        if let Some(t) =
                            opt_str(block, &["text", "content"]).filter(|s| !s.is_empty())
                        {
                            text_parts.push(t.clone());
                            steps.push(PiTurnStep::Text {
                                id: format!("{msg_id}-step-{}", steps.len() + 1),
                                text: t,
                            });
                        }
                    }
                    Some("toolCall") | Some("tool_use") | Some("tool_call") => {
                        let tc = parse_tool_call_item(block, tool_calls.len() + 1);
                        tool_calls.push(tc.clone());
                        steps.push(PiTurnStep::ToolCall { tool: tc });
                    }
                    None => {
                        if let Some(t) = opt_str(block, &["thinking"]).filter(|s| !s.is_empty()) {
                            thinking_parts.push(t.clone());
                            steps.push(PiTurnStep::Thinking {
                                id: format!("{msg_id}-step-{}", steps.len() + 1),
                                text: t,
                            });
                        } else if let Some(t) =
                            opt_str(block, &["text", "content"]).filter(|s| !s.is_empty())
                        {
                            text_parts.push(t.clone());
                            steps.push(PiTurnStep::Text {
                                id: format!("{msg_id}-step-{}", steps.len() + 1),
                                text: t,
                            });
                        }
                    }
                    Some(_) => {}
                }
            }
        }
        _ => {
            if let Some(t) = opt_str(item, &["text", "message"]).filter(|s| !s.is_empty()) {
                text_parts.push(t.clone());
                steps.push(PiTurnStep::Text {
                    id: format!("{msg_id}-step-{}", steps.len() + 1),
                    text: t,
                });
            }
        }
    }

    if thinking_parts.is_empty() {
        if let Some(t) = opt_str(item, &["thinking"]).filter(|s| !s.is_empty()) {
            thinking_parts.push(t.clone());
            steps.insert(
                0,
                PiTurnStep::Thinking {
                    id: format!("{msg_id}-step-0"),
                    text: t,
                },
            );
        }
    }

    if let Some(extra_calls) = parse_tool_calls(item) {
        for tc in extra_calls {
            if !tool_calls.iter().any(|existing| existing.id == tc.id) {
                tool_calls.push(tc.clone());
                steps.push(PiTurnStep::ToolCall { tool: tc });
            }
        }
    }

    let content = text_parts.join("\n");
    let thinking = (!thinking_parts.is_empty()).then(|| thinking_parts.join("\n"));
    let tool_calls = (!tool_calls.is_empty()).then_some(tool_calls);
    let steps = (!steps.is_empty()).then_some(steps);
    (content, thinking, tool_calls, steps)
}

pub(super) fn has_transcript(value: &JsonValue) -> bool {
    value.as_array().is_some()
        || value
            .get("messages")
            .and_then(JsonValue::as_array)
            .is_some()
}

pub fn parse_chat_messages(val: &JsonValue) -> Vec<PiChatMessage> {
    let items = match val {
        JsonValue::Array(arr) => arr,
        JsonValue::Object(_) => match val.get("messages").and_then(JsonValue::as_array) {
            Some(arr) => arr,
            None => return Vec::new(),
        },
        _ => return Vec::new(),
    };

    let mut out = Vec::with_capacity(items.len());
    for (idx, item) in items.iter().enumerate() {
        let raw_role = opt_str(item, &["role"]);
        if is_tool_result_role(raw_role.as_deref()) {
            let tool_call_id = opt_str(item, &["toolCallId", "tool_call_id", "id"]);
            let is_error = opt_bool(item, &["isError", "is_error"]).unwrap_or(false);
            let status = if is_error { "error" } else { "done" };
            let output_text = extract_tool_result_output(item).map(truncate_tool_output);
            let exit_code = extract_tool_result_exit_code(item);
            let detail = opt_str(item, &["detail", "errorMessage", "error_message", "error"])
                .or_else(|| output_text.as_deref().and_then(summarize_tool_detail));
            if let Some(call_id) = tool_call_id {
                apply_tool_result(
                    &mut out,
                    &call_id,
                    status,
                    output_text.as_deref(),
                    detail.as_deref(),
                    exit_code,
                );
            }
            continue;
        }

        let id = opt_str(item, &["id", "messageId", "message_id"])
            .unwrap_or_else(|| format!("msg-{}", idx + 1));
        let custom_type = opt_str(item, &["customType", "custom_type"]);
        let raw_content = extract_message_content(item);
        let is_notice = raw_role.as_deref() == Some("custom")
            || raw_role.as_deref() == Some("notice")
            || custom_type.as_deref() == Some("verity-subagent-complete")
            || raw_content
                .trim_start()
                .starts_with("[verity-subagent-complete]");
        let role = if is_notice {
            "notice".to_string()
        } else {
            normalize_role(raw_role)
        };
        let timestamp = opt_timestamp(item, &["timestamp", "createdAt", "created_at"])
            .unwrap_or_else(|| "now".to_string());
        let streaming = opt_bool(item, &["streaming"]);

        if role == "assistant" {
            let (content, thinking, tool_calls, steps) = parse_assistant_message_parts(&id, item);
            out.push(PiChatMessage {
                id,
                role,
                content,
                thinking,
                timestamp,
                streaming,
                attachments: None,
                tool_calls,
                steps,
                custom_type,
            });
        } else {
            out.push(PiChatMessage {
                id,
                role,
                content: raw_content,
                thinking: None,
                timestamp,
                streaming,
                attachments: None,
                tool_calls: parse_tool_calls(item),
                steps: None,
                custom_type,
            });
        }
    }
    out
}

/// Returns the next unused `"Untitled"` session title (case-insensitive):
/// `"Untitled"`, `"Untitled 2"`, `"Untitled 3"`, ...
pub fn next_untitled_session_name(existing_names: &[String]) -> String {
    let taken: HashSet<String> = existing_names
        .iter()
        .map(|name| name.trim().to_ascii_lowercase())
        .filter(|name| !name.is_empty())
        .collect();
    if !taken.contains("untitled") {
        return "Untitled".to_string();
    }
    let mut index = 2usize;
    loop {
        let candidate = format!("Untitled {index}");
        if !taken.contains(&candidate.to_ascii_lowercase()) {
            return candidate;
        }
        index += 1;
    }
}

pub fn parse_session_summary(
    val: &JsonValue,
    fallback_project_id: &str,
    fallback_id: &str,
    fallback_name: &str,
) -> PiSessionSummary {
    let obj = val.get("session").unwrap_or(val);
    let id =
        opt_str(obj, &["id", "sessionId", "session_id"]).unwrap_or_else(|| fallback_id.to_string());
    let project_id = opt_str(obj, &["projectId", "project_id"])
        .unwrap_or_else(|| fallback_project_id.to_string());
    let name = opt_str(obj, &["name", "sessionName", "session_name", "title"])
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| fallback_name.to_string());
    let path = opt_str(
        obj,
        &[
            "path",
            "sessionPath",
            "session_path",
            "sessionFile",
            "session_file",
        ],
    )
    .unwrap_or_default();
    let updated_at = opt_timestamp(obj, &["updatedAt", "updated_at", "timestamp"])
        .unwrap_or_else(|| "Just now".to_string());
    let message_count = opt_usize(obj, &["messageCount", "message_count"]).unwrap_or(0);
    let parent_session_id = opt_str(obj, &["parentSessionId", "parent_session_id"]);

    let archived = opt_bool(obj, &["archived"]).unwrap_or(false);

    PiSessionSummary {
        id,
        project_id,
        name,
        path,
        updated_at,
        message_count,
        parent_session_id,
        archived,
    }
}

fn flatten_history_tree_nodes(
    items: &[JsonValue],
    default_depth: usize,
    out: &mut Vec<HistoryTreeNode>,
) {
    for item in items {
        let node_obj = item
            .get("entry")
            .filter(|v| v.as_object().is_some())
            .unwrap_or(item);
        let msg_obj = node_obj.get("message").filter(|v| v.as_object().is_some());

        let id = opt_str(node_obj, &["id", "entryId", "entry_id"])
            .unwrap_or_else(|| format!("node-{}", out.len() + 1));
        let parent_id = opt_str(node_obj, &["parentId", "parent_id"]);
        let custom_type = opt_str(node_obj, &["customType", "custom_type"])
            .or_else(|| msg_obj.and_then(|m| opt_str(m, &["customType", "custom_type"])));
        let raw_role =
            opt_str(node_obj, &["role"]).or_else(|| msg_obj.and_then(|m| opt_str(m, &["role"])));
        let role = if custom_type.as_deref() == Some("verity-subagent-complete") {
            "notice".to_string()
        } else {
            normalize_role(raw_role)
        };
        let preview = opt_str(node_obj, &["preview", "text", "content"])
            .or_else(|| msg_obj.map(extract_message_content))
            .unwrap_or_default();
        let timestamp = opt_timestamp(node_obj, &["timestamp", "createdAt", "created_at"])
            .or_else(|| {
                msg_obj.and_then(|m| opt_timestamp(m, &["timestamp", "createdAt", "created_at"]))
            })
            .unwrap_or_else(|| "now".to_string());
        let depth = opt_usize(item, &["depth"])
            .or_else(|| opt_usize(node_obj, &["depth"]))
            .unwrap_or(default_depth);
        let is_active_branch = opt_bool(item, &["isActiveBranch", "is_active_branch"])
            .or_else(|| opt_bool(node_obj, &["isActiveBranch", "is_active_branch"]))
            .unwrap_or(true);

        out.push(HistoryTreeNode {
            id,
            parent_id,
            role,
            preview,
            timestamp,
            depth,
            is_active_branch,
        });

        if let Some(children) = item.get("children").and_then(JsonValue::as_array) {
            flatten_history_tree_nodes(children, depth + 1, out);
        }
    }
}

pub fn parse_history_tree(val: &JsonValue) -> Vec<HistoryTreeNode> {
    let items = match val {
        JsonValue::Array(arr) => arr,
        JsonValue::Object(_) => match val
            .get("nodes")
            .or_else(|| val.get("tree"))
            .or_else(|| val.get("entries"))
            .and_then(JsonValue::as_array)
        {
            Some(arr) => arr,
            None => return Vec::new(),
        },
        _ => return Vec::new(),
    };

    let mut out = Vec::new();
    flatten_history_tree_nodes(items, 0, &mut out);
    out
}

pub(super) fn fork_candidate_items(val: &JsonValue) -> Option<&[JsonValue]> {
    match val {
        JsonValue::Array(items) => Some(items),
        JsonValue::Object(_) => val
            .get("messages")
            .or_else(|| val.get("candidates"))
            .or_else(|| val.get("entries"))
            .and_then(JsonValue::as_array),
        _ => None,
    }
}

pub fn parse_fork_candidates(val: &JsonValue) -> Vec<ForkCandidate> {
    fork_candidate_items(val)
        .unwrap_or_default()
        .iter()
        .filter_map(|item| {
            let entry_id = opt_str(item, &["entryId", "entry_id", "id"])?;
            if entry_id.trim().is_empty() {
                return None;
            }
            let role = match opt_str(item, &["role"]).as_deref() {
                Some("assistant") => "assistant".to_string(),
                _ => "user".to_string(),
            };
            Some(ForkCandidate {
                entry_id,
                role,
                preview: opt_str(item, &["preview", "text", "content"]).unwrap_or_default(),
                timestamp: opt_timestamp(item, &["timestamp", "createdAt", "created_at"])
                    .unwrap_or_else(|| "now".to_string()),
            })
        })
        .collect()
}

pub fn parse_model_option(
    val: &JsonValue,
    fallback_provider: &str,
    fallback_model_id: &str,
) -> ModelOption {
    let obj = val.get("model").unwrap_or(val);
    let provider = opt_str(obj, &["provider"]).unwrap_or_else(|| fallback_provider.to_string());
    let model_id = opt_str(obj, &["modelId", "model_id", "id"])
        .unwrap_or_else(|| fallback_model_id.to_string());
    let label = opt_str(obj, &["label", "name"]).unwrap_or_else(|| model_id.clone());
    ModelOption {
        provider,
        model_id,
        label,
    }
}

pub fn try_parse_model_option(val: &JsonValue) -> Option<ModelOption> {
    let obj = val
        .get("model")
        .filter(|v| matches!(v, JsonValue::Object(_)))
        .unwrap_or(val);
    if !matches!(obj, JsonValue::Object(_)) {
        return None;
    }
    let model_id = opt_str(obj, &["modelId", "model_id", "id"])?;
    let provider = opt_str(obj, &["provider"]).unwrap_or_else(|| "default".to_string());
    let label = opt_str(obj, &["label", "name"]).unwrap_or_else(|| model_id.clone());
    Some(ModelOption {
        provider,
        model_id,
        label,
    })
}

pub fn parse_models_list(val: &JsonValue) -> Vec<ModelOption> {
    let items = match val {
        JsonValue::Array(arr) => arr,
        JsonValue::Object(_) => match val.get("models").and_then(JsonValue::as_array) {
            Some(arr) => arr,
            None => return Vec::new(),
        },
        _ => return Vec::new(),
    };

    items.iter().filter_map(try_parse_model_option).collect()
}

pub fn parse_thinking_levels(val: &JsonValue) -> Vec<ThinkingLevel> {
    let items = match val {
        JsonValue::Array(arr) => arr,
        JsonValue::Object(_) => match val
            .get("levels")
            .or_else(|| val.get("thinkingLevels"))
            .or_else(|| val.get("thinking_levels"))
            .and_then(JsonValue::as_array)
        {
            Some(arr) => arr,
            None => return ThinkingLevel::all(),
        },
        _ => return ThinkingLevel::all(),
    };

    let parsed: Vec<ThinkingLevel> = items
        .iter()
        .filter_map(|v| v.as_str().and_then(ThinkingLevel::parse))
        .collect();
    if parsed.is_empty() {
        ThinkingLevel::all()
    } else {
        parsed
    }
}

pub fn parse_commands_list(val: &JsonValue) -> Vec<SlashOrSkillCommand> {
    let items = match val {
        JsonValue::Array(arr) => arr,
        JsonValue::Object(_) => match val.get("commands").and_then(JsonValue::as_array) {
            Some(arr) => arr,
            None => return Vec::new(),
        },
        _ => return Vec::new(),
    };

    items
        .iter()
        .filter_map(|item| {
            let name = opt_str(item, &["name"])?;
            let trigger = match opt_str(item, &["trigger"]).as_deref() {
                Some("$") => "$".to_string(),
                _ => "/".to_string(),
            };
            let description = opt_str(item, &["description"]).unwrap_or_default();
            let insert_text = opt_str(item, &["insertText", "insert_text"])
                .unwrap_or_else(|| format!("{}{} ", trigger, name));
            let source = opt_str(item, &["source"]);
            let location = opt_str(item, &["location", "path"]);
            Some(SlashOrSkillCommand {
                trigger,
                name,
                description,
                insert_text,
                source,
                location,
            })
        })
        .collect()
}

pub(super) fn rpc_response_to_serde_value(resp: &PiRpcResponse) -> serde_json::Value {
    resp.data_json
        .as_deref()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())
        .unwrap_or(serde_json::Value::Null)
}

pub(super) fn validate_queue_mode(field: &str, mode: &str) -> Result<String, String> {
    let trimmed = mode.trim();
    match trimmed {
        "all" | "one-at-a-time" => Ok(trimmed.to_string()),
        other => Err(format!(
            "{} must be 'all' or 'one-at-a-time' (got '{}')",
            field, other
        )),
    }
}

fn read_allowed_export_html(raw_path: &str, project_root: Option<&Path>) -> Option<String> {
    let candidate = Path::new(raw_path);
    let ext_ok = candidate
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("html") || ext.eq_ignore_ascii_case("htm"));
    if !ext_ok {
        return None;
    }
    let meta = fs::symlink_metadata(candidate).ok()?;
    if !meta.file_type().is_file() {
        return None;
    }
    let canonical = fs::canonicalize(candidate).ok()?;
    let mut allowed_roots = Vec::new();
    if let Ok(tmp) = fs::canonicalize(env::temp_dir()) {
        allowed_roots.push(tmp);
    }
    if let Some(root) = project_root {
        if let Ok(canon_root) = fs::canonicalize(root) {
            allowed_roots.push(canon_root);
        }
    }
    if !allowed_roots.iter().any(|root| canonical.starts_with(root)) {
        return None;
    }
    fs::read_to_string(&canonical).ok()
}

pub fn parse_export_html(
    val: &JsonValue,
    fallback_path: Option<&str>,
    project_root: Option<&Path>,
) -> ExportHtmlResult {
    let path = opt_str(val, &["path", "outputPath", "output_path"])
        .or_else(|| fallback_path.map(ToString::to_string))
        .unwrap_or_default();
    let html = opt_str(val, &["html", "content"]).unwrap_or_else(|| {
        if !path.is_empty() {
            read_allowed_export_html(&path, project_root).unwrap_or_default()
        } else {
            String::new()
        }
    });
    ExportHtmlResult { path, html }
}

pub(super) fn models_from_providers(providers: &[PublicProviderProfile]) -> Vec<ModelOption> {
    let mut out = Vec::new();
    for p in providers {
        for m in &p.models {
            out.push(ModelOption {
                provider: p.id.clone(),
                model_id: m.clone(),
                label: m.clone(),
            });
        }
    }
    out
}

/// Built-in fallback catalog used whenever live Pi RPC, custom `ProviderStore`,
/// and `~/.pi/agent/models.json` yield no models so the picker is never empty or `"default"`.
pub fn default_catalog_models() -> Vec<ModelOption> {
    vec![
        ModelOption {
            provider: "anthropic".to_string(),
            model_id: "claude-sonnet-5-5".to_string(),
            label: "Claude Sonnet 5.5".to_string(),
        },
        ModelOption {
            provider: "anthropic".to_string(),
            model_id: "claude-opus-5".to_string(),
            label: "Claude Opus 5".to_string(),
        },
        ModelOption {
            provider: "openai".to_string(),
            model_id: "gpt-6.1-sol".to_string(),
            label: "GPT-6.1 Sol".to_string(),
        },
        ModelOption {
            provider: "google".to_string(),
            model_id: "gemini-2.5-pro".to_string(),
            label: "Gemini 2.5 Pro".to_string(),
        },
    ]
}

/// Pure boundary parser for `~/.pi/agent/models.json` supporting both Pi's
/// `{"providers": {"<provider>": {"models": [...]}}}` map and top-level `models` arrays.
pub fn parse_pi_agent_models(val: &JsonValue) -> Vec<ModelOption> {
    let mut out = Vec::new();
    let mut seen: HashSet<(String, String)> = HashSet::new();

    let mut push_unique = |provider: String, model_id: String, label: String| {
        let p = provider.trim();
        let m = model_id.trim();
        if p.is_empty() || m.is_empty() {
            return;
        }
        let key = (p.to_string(), m.to_string());
        if seen.insert(key) {
            let lbl = if label.trim().is_empty() {
                m.to_string()
            } else {
                label.trim().to_string()
            };
            out.push(ModelOption {
                provider: p.to_string(),
                model_id: m.to_string(),
                label: lbl,
            });
        }
    };

    if let Some(JsonValue::Object(providers)) = val.get("providers") {
        for (provider_id, provider_cfg) in providers {
            if let Some(models) = provider_cfg.get("models").and_then(JsonValue::as_array) {
                for item in models {
                    match item {
                        JsonValue::String(id) => {
                            push_unique(provider_id.clone(), id.clone(), id.clone());
                        }
                        JsonValue::Object(_) => {
                            if let Some(model_id) = opt_str(item, &["id", "modelId", "model_id"]) {
                                let provider = opt_str(item, &["provider"])
                                    .unwrap_or_else(|| provider_id.clone());
                                let label = opt_str(item, &["label", "name"])
                                    .unwrap_or_else(|| model_id.clone());
                                push_unique(provider, model_id, label);
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    for model in parse_models_list(val) {
        push_unique(model.provider, model.model_id, model.label);
    }

    out
}

/// Reads and parses a Pi agent `models.json` file from an explicit path.
pub fn load_pi_agent_models_from_path(path: &Path) -> Vec<ModelOption> {
    let Ok(raw) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(val) = parse_json(&raw) else {
        return Vec::new();
    };
    parse_pi_agent_models(&val)
}

/// Optionally reads `$PI_CODING_AGENT_DIR/models.json` (or `~/.pi/agent/models.json`)
/// and extracts configured models cleanly.
pub fn load_pi_agent_models() -> Vec<ModelOption> {
    let models_path = env::var("PI_CODING_AGENT_DIR")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(|dir| PathBuf::from(dir).join("models.json"))
        .or_else(|| {
            env::var("HOME")
                .ok()
                .or_else(|| env::var("USERPROFILE").ok())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .map(|home| {
                    PathBuf::from(home)
                        .join(".pi")
                        .join("agent")
                        .join("models.json")
                })
        });

    match models_path {
        Some(path) => load_pi_agent_models_from_path(&path),
        None => Vec::new(),
    }
}

/// Merges RPC, custom provider store, and Pi agent models deduplicated by `(provider, model_id)`.
/// Falls back to `default_catalog_models()` if all sources yield no models.
pub fn merge_models_with_fallback(
    rpc_models: Vec<ModelOption>,
    provider_models: Vec<ModelOption>,
    agent_models: Vec<ModelOption>,
) -> Vec<ModelOption> {
    let mut seen: HashSet<(String, String)> = HashSet::new();
    let mut merged = Vec::new();
    for model in rpc_models
        .into_iter()
        .chain(provider_models)
        .chain(agent_models)
    {
        let p = model.provider.trim();
        let m = model.model_id.trim();
        if p.is_empty() || m.is_empty() {
            continue;
        }
        let key = (p.to_string(), m.to_string());
        if seen.insert(key) {
            merged.push(model);
        }
    }
    if merged.is_empty() {
        default_catalog_models()
    } else {
        merged
    }
}

pub(super) fn resolve_model_label(provider: &str, model_id: &str) -> String {
    default_catalog_models()
        .into_iter()
        .find(|m| m.provider == provider && m.model_id == model_id)
        .map(|m| m.label)
        .unwrap_or_else(|| model_id.to_string())
}

pub(super) fn fallback_model(models: &[ModelOption]) -> ModelOption {
    models.first().cloned().unwrap_or_else(|| {
        default_catalog_models()
            .into_iter()
            .next()
            .expect("default catalog must not be empty")
    })
}

pub(super) fn require_non_empty(field: &str, value: &str) -> Result<String, String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(format!("{} must not be empty", field));
    }
    Ok(trimmed.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pi_session::MAX_TOOL_OUTPUT_BYTES;

    #[test]
    fn tool_call_and_tool_result_preserve_command_args_summary_exit_code_and_detail() {
        let raw = serde_json::json!({
            "messages": [
                {
                    "id": "a-1",
                    "role": "assistant",
                    "timestamp": "2026-12-03T10:00:00Z",
                    "content": [
                        {
                            "type": "toolCall",
                            "id": "tc-bash",
                            "name": "bash",
                            "arguments": { "command": "cargo test -p verity-core" }
                        },
                        {
                            "type": "toolCall",
                            "id": "tc-read",
                            "name": "read",
                            "arguments": { "path": "crates/verity-core/src/lib.rs" }
                        }
                    ]
                },
                {
                    "role": "toolResult",
                    "toolCallId": "tc-bash",
                    "isError": true,
                    "details": { "exitCode": 101 },
                    "content": [{ "type": "text", "text": "test result: FAILED. 1 failed" }]
                },
                {
                    "role": "toolResult",
                    "toolCallId": "tc-read",
                    "isError": false,
                    "content": [{ "type": "text", "text": "pub mod session;" }]
                }
            ]
        })
        .to_string();
        let parsed = parse_chat_messages(&parse_json(&raw).unwrap());
        assert_eq!(parsed.len(), 1);
        let calls = parsed[0].tool_calls.as_ref().expect("tool calls");
        assert_eq!(calls.len(), 2);

        assert_eq!(calls[0].id, "tc-bash");
        assert_eq!(
            calls[0].command.as_deref(),
            Some("cargo test -p verity-core")
        );
        assert_eq!(calls[0].exit_code, Some(101));
        assert_eq!(
            calls[0].detail.as_deref(),
            Some("test result: FAILED. 1 failed")
        );
        assert_eq!(calls[0].status, "error");

        assert_eq!(calls[1].id, "tc-read");
        assert_eq!(calls[1].command, None);
        assert_eq!(
            calls[1].args_summary.as_deref(),
            Some("crates/verity-core/src/lib.rs")
        );
        assert_eq!(calls[1].detail.as_deref(), Some("pub mod session;"));

        let oversized = "x".repeat(MAX_TOOL_OUTPUT_BYTES + 2048);
        let capped = truncate_tool_output(oversized);
        assert!(capped.len() <= MAX_TOOL_OUTPUT_BYTES);
        assert!(capped.contains("[truncated "));
    }

    #[test]
    fn custom_subagent_complete_message_reloads_as_notice() {
        let raw = serde_json::json!({
            "messages": [
                {
                    "id": "n-1",
                    "role": "custom",
                    "customType": "verity-subagent-complete",
                    "timestamp": "2026-12-03T10:01:00Z",
                    "content": "[verity-subagent-complete] Background delegation finished (task-1)"
                },
                {
                    "id": "n-2",
                    "role": "assistant",
                    "timestamp": "2026-12-03T10:02:00Z",
                    "content": "[verity-subagent-complete] Background delegation finished (task-2)"
                }
            ]
        })
        .to_string();
        let parsed = parse_chat_messages(&parse_json(&raw).unwrap());
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].role, "notice");
        assert_eq!(
            parsed[0].custom_type.as_deref(),
            Some("verity-subagent-complete")
        );
        assert_eq!(parsed[1].role, "notice");
    }
}
