use super::locks::{controller_active, with_cleanup_git, ActiveTask};
use super::{candidate_ref_for, ge, io};
use crate::checks;
use crate::git;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use verity_core::delegation::{CheckingOutcome, DelegationResult, FailureKind, Lifecycle};
use verity_core::{CommitOid, SpecDigest, TaskId};

pub(super) fn repository(path: &Path) -> Result<PathBuf, String> {
    let path = checks::external_native_path(&path.canonicalize().map_err(io)?);
    let output = git::run_git(&path, &["rev-parse", "--show-toplevel"]).map_err(ge)?;
    if !output.status.success() {
        return Err("repo_path is not a Git working tree".into());
    }
    let top = checks::external_native_path(
        &Path::new(String::from_utf8_lossy(&output.stdout).trim())
            .canonicalize()
            .map_err(io)?,
    );
    if top != path {
        return Err("repo_path must identify the repository root".into());
    }
    Ok(path)
}

pub(super) fn storage(repo: &Path) -> Result<PathBuf, String> {
    let common = git::git_common_dir(repo)
        .map_err(ge)?
        .canonicalize()
        .map_err(io)?;
    Ok(checks::external_native_path(&common).join("verity-delegations"))
}

pub(super) fn task_dir(repo: &Path, task: &TaskId) -> Result<PathBuf, String> {
    Ok(storage(repo)?.join(task.as_str()))
}

pub(super) fn task_directory(repo: &Path, task: &str) -> Result<PathBuf, String> {
    let task = TaskId::parse(task).map_err(|e| e.to_string())?;
    task_dir(repo, &task)
}

pub(super) fn private_directory(path: &Path) -> Result<(), String> {
    fs::create_dir_all(path).map_err(io)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).map_err(io)?;
    }
    Ok(())
}

pub(super) fn atomic_write(path: &Path, text: &str) -> Result<(), String> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = NEXT.fetch_add(1, Ordering::Relaxed);
    let temporary = path.with_extension(format!("tmp-{}-{seq}", std::process::id()));
    let write_result = (|| -> Result<(), String> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
            .map_err(io)?;
        file.write_all(text.as_bytes())
            .and_then(|_| file.sync_all())
            .map_err(io)?;
        drop(file);
        fs::rename(&temporary, path).map_err(io)
    })();
    if write_result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    write_result
}

pub(super) fn reserve_task_directory(
    repo: &Path,
    directory: &Path,
    task: &TaskId,
    candidate_reference: &str,
) -> Result<ActiveTask, String> {
    match fs::create_dir(directory) {
        Ok(()) => {
            private_directory(directory)?;
            ActiveTask::acquire_new(directory.join("active"))
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            let _guard = ActiveTask::try_acquire(directory.join("cleanup.lock")).map_err(|e| {
                format!("task_id already reserved or unavailable; retry with a new task_id: {e}")
            })?;
            if controller_active(&directory.join("active"))?
                || directory.join("result.json").exists()
            {
                return Err(
                    "task_id already reserved or unavailable; retry with a new task_id".into(),
                );
            }
            let stale_worktree = repo.join(".verity/worktrees").join(task.as_str());
            if fs::symlink_metadata(&stale_worktree).is_ok() {
                let _ = with_cleanup_git(|| git::remove_worktree(repo, &stale_worktree));
            }
            let _ =
                with_cleanup_git(|| git::run_git(repo, &["update-ref", "-d", candidate_reference]));
            for entry in fs::read_dir(directory).map_err(io)? {
                let entry = entry.map_err(io)?;
                if entry.file_name() == "cleanup.lock" {
                    continue;
                }
                let path = entry.path();
                if entry.file_type().map_err(io)?.is_dir() {
                    fs::remove_dir_all(&path).map_err(io)?;
                } else {
                    fs::remove_file(&path).map_err(io)?;
                }
            }
            private_directory(directory)?;
            ActiveTask::acquire_new(directory.join("active"))
        }
        Err(error) => Err(format!(
            "task_id already reserved or unavailable; retry with a new task_id: {error}"
        )),
    }
}

fn has_exact_task_dir(root: &Path, task_id: &str) -> Result<bool, String> {
    let entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(io(error)),
    };
    for entry in entries {
        let entry = entry.map_err(io)?;
        if entry.file_name() == task_id {
            return Ok(true);
        }
    }
    Ok(false)
}

fn reconcile_interrupted(result: &mut DelegationResult) {
    result.lifecycle = Lifecycle::Failed;
    if result.checking == CheckingOutcome::Pending {
        result.checking = CheckingOutcome::Failed;
    }
    if result.failure_kind.is_none() {
        result.failure_kind = Some(FailureKind::ControllerRejected);
    }
    result.reason = "controller interrupted before completion".into();
}

pub fn try_load_result(repo: &Path, task_id: &str) -> Result<Option<DelegationResult>, String> {
    let repo = repository(repo)?;
    let directory = task_directory(&repo, task_id)?;
    let path = directory.join("result.json");
    let raw = match fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(io(error)),
    };
    let mut result = DelegationResult::from_json(&raw)?;
    if result.task_id != task_id {
        return Err("result task identity mismatch".into());
    }
    if result.lifecycle == Lifecycle::Running && !controller_active(&directory.join("active"))? {
        // Re-read once so a controller that finished and dropped its active lock
        // between our first read and controller_active() is never clobbered.
        let fresh_raw = fs::read_to_string(&path).map_err(io)?;
        let mut fresh = DelegationResult::from_json(&fresh_raw)?;
        if fresh.task_id != task_id {
            return Err("result task identity mismatch".into());
        }
        if fresh.lifecycle == Lifecycle::Running {
            reconcile_interrupted(&mut fresh);
            let _ = atomic_write(&path, &fresh.to_json());
        }
        result = fresh;
    }
    Ok(Some(result))
}

pub fn load_result(repo: &Path, task_id: &str) -> Result<DelegationResult, String> {
    try_load_result(repo, task_id)?
        .ok_or_else(|| format!("delegation result not found for task '{task_id}'"))
}

pub fn cancel(repo: &Path, task_id: &str) -> Result<(), String> {
    let repo = repository(repo)?;
    let root = storage(&repo)?;
    let directory = task_directory(&repo, task_id)?;
    if !has_exact_task_dir(&root, task_id)? || !controller_active(&directory.join("active"))? {
        return Err("task is not active".into());
    }
    if let Ok(raw) = fs::read_to_string(directory.join("result.json")) {
        let result = DelegationResult::from_json(&raw)?;
        if result.task_id != task_id {
            return Err("result task identity mismatch".into());
        }
    }
    match OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(directory.join("cancel-requested"))
    {
        Ok(mut file) => file
            .write_all(b"requested\n")
            .and_then(|_| file.sync_all())
            .map_err(io),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(io(error)),
    }
}

pub fn list_results(repo: &Path) -> Result<Vec<DelegationResult>, String> {
    let repo = repository(repo)?;
    let root = storage(&repo)?;
    if !root.exists() {
        return Ok(vec![]);
    }
    let mut results = vec![];
    for entry in fs::read_dir(root).map_err(io)? {
        let entry = entry.map_err(io)?;
        let task = entry.file_name().to_string_lossy().into_owned();
        if TaskId::parse(&task).is_err() || !entry.path().join("result.json").is_file() {
            continue;
        }
        if let Ok(result) = load_result(&repo, &task) {
            results.push(result);
        }
    }
    results.sort_by(|a, b| a.task_id.cmp(&b.task_id));
    Ok(results)
}

const CLEANUP_INTENT_FILE: &str = "cleanup_intent.json";
const CLEANUP_TOKEN_FILE: &str = ".verity-cleanup-token";

fn generate_cleanup_token(task_id: &str, expected_candidate: &str) -> String {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = NEXT.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    SpecDigest::of_spec(&format!(
        "{task_id}\n{expected_candidate}\n{}\n{nanos}\n{seq}",
        std::process::id()
    ))
    .to_hex()
}

fn write_cleanup_intent(
    path: &Path,
    expected_candidate: &str,
    expected_path: &Path,
    token: &str,
) -> Result<(), String> {
    let payload = serde_json::to_string_pretty(&serde_json::json!({
        "expected_candidate": expected_candidate,
        "expected_path": expected_path.to_string_lossy(),
        "token": token,
    }))
    .map_err(|e| e.to_string())?;
    atomic_write(path, &payload)
}

fn cleanup_intent_token(
    path: &Path,
    expected_candidate: &str,
    expected_path: &Path,
) -> Result<Option<String>, String> {
    let raw = match fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(io(error)),
    };
    let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return Ok(None);
    };
    let matches = parsed
        .get("expected_candidate")
        .and_then(serde_json::Value::as_str)
        == Some(expected_candidate)
        && parsed
            .get("expected_path")
            .and_then(serde_json::Value::as_str)
            == Some(expected_path.to_string_lossy().as_ref());
    if !matches {
        return Ok(None);
    }
    Ok(parsed
        .get("token")
        .and_then(serde_json::Value::as_str)
        .filter(|token| !token.is_empty())
        .map(str::to_owned))
}

fn cleanup_token_matches(worktree: &Path, expected_token: &str) -> Result<bool, String> {
    let token_path = worktree.join(CLEANUP_TOKEN_FILE);
    match fs::symlink_metadata(&token_path) {
        Ok(meta) if meta.file_type().is_file() => {}
        Ok(_) => return Ok(false),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(io(error)),
    }
    let actual = fs::read_to_string(&token_path).map_err(io)?;
    Ok(actual.trim() == expected_token)
}

fn worktree_is_registered(repo: &Path, canonical_worktree: &Path) -> Result<bool, String> {
    let output = git::run_git(repo, &["worktree", "list", "--porcelain", "-z"]).map_err(ge)?;
    if !output.status.success() {
        return Err(format!(
            "git worktree list failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    for entry in output.stdout.split(|&b| b == 0) {
        let Some(raw_path) = entry.strip_prefix(b"worktree ") else {
            continue;
        };
        let Ok(path_str) = std::str::from_utf8(raw_path) else {
            continue;
        };
        let candidate = Path::new(path_str);
        let normalized = candidate
            .canonicalize()
            .map(|p| checks::external_native_path(&p))
            .unwrap_or_else(|_| checks::external_native_path(candidate));
        if normalized == canonical_worktree {
            return Ok(true);
        }
    }
    Ok(false)
}

pub fn cleanup(
    repo: &Path,
    task_id: &str,
    expected_candidate: &str,
) -> Result<DelegationResult, String> {
    let repo = repository(repo)?;
    let task = TaskId::parse(task_id).map_err(|e| e.to_string())?;
    let candidate_reference = candidate_ref_for(&task);
    let expected = CommitOid::parse(expected_candidate).map_err(|e| e.to_string())?;
    let directory = task_dir(&repo, &task)?;
    if !directory.is_dir() {
        return Err(format!("delegation result not found for task '{task_id}'"));
    }
    let _guard = ActiveTask::try_acquire(directory.join("cleanup.lock"))?;
    let active = directory.join("active");
    if controller_active(&active)? {
        return Err("refusing cleanup of active or interrupted-unknown worker".into());
    }
    let mut result = load_result(&repo, task.as_str())?;
    if result.candidate_commit.as_deref() != Some(expected_candidate) {
        return Err("cleanup candidate identity mismatch".into());
    }
    if result.cleaned_up {
        return Ok(result);
    }
    let worktree = PathBuf::from(
        result
            .worktree_path
            .as_ref()
            .ok_or("audit has no worker worktree to clean")?,
    );
    let expected_path = repo.join(".verity/worktrees").join(task.as_str());
    if worktree != expected_path {
        return Err("refusing unknown or redirected worker path".into());
    }
    let intent_path = directory.join(CLEANUP_INTENT_FILE);
    let ref_present = match fs::symlink_metadata(&worktree) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err("refusing unknown or redirected worker path".into());
            }
            let canonical_worktree =
                checks::external_native_path(&worktree.canonicalize().map_err(io)?);
            if canonical_worktree != expected_path {
                return Err("refusing unknown or redirected worker path".into());
            }
            let intent_token =
                cleanup_intent_token(&intent_path, expected_candidate, &canonical_worktree)?;
            let token_matches = match &intent_token {
                Some(token) => cleanup_token_matches(&worktree, token)?,
                None => false,
            };
            let git_missing_or_stale_file = match fs::symlink_metadata(worktree.join(".git")) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => true,
                Ok(meta) => meta.file_type().is_file(),
                Err(error) => return Err(io(error)),
            };
            if token_matches
                && git_missing_or_stale_file
                && !worktree_is_registered(&repo, &canonical_worktree)?
            {
                let ref_present = match git::read_ref(&repo, &candidate_reference).map_err(ge)? {
                    Some(actual) if actual == expected => true,
                    Some(_) => return Err("cleanup candidate ref or worker HEAD changed".into()),
                    None => false,
                };
                fs::remove_dir_all(&worktree).map_err(io)?;
                ref_present
            } else {
                if checks::external_native_path(
                    &git::git_common_dir(&worktree)
                        .map_err(ge)?
                        .canonicalize()
                        .map_err(io)?,
                ) != checks::external_native_path(
                    &git::git_common_dir(&repo)
                        .map_err(ge)?
                        .canonicalize()
                        .map_err(io)?,
                ) {
                    return Err("worker belongs to a different repository".into());
                }
                if git::read_ref(&worktree, "HEAD").map_err(ge)?.as_ref() != Some(&expected)
                    || git::read_ref(&repo, &candidate_reference)
                        .map_err(ge)?
                        .as_ref()
                        != Some(&expected)
                {
                    return Err("cleanup candidate ref or worker HEAD changed".into());
                }
                let status = git::run_git(
                    &worktree,
                    &[
                        "status",
                        "--porcelain=v1",
                        "--untracked-files=all",
                        "--ignored=matching",
                    ],
                )
                .map_err(ge)?;
                let only_cleanup_token = token_matches
                    && status.stdout == format!("?? {CLEANUP_TOKEN_FILE}\n").as_bytes();
                if !status.status.success() || (!status.stdout.is_empty() && !only_cleanup_token) {
                    return Err("refusing cleanup of dirty worker, including ignored files".into());
                }
                let token = intent_token
                    .filter(|_| token_matches)
                    .unwrap_or_else(|| generate_cleanup_token(task.as_str(), expected_candidate));
                atomic_write(&worktree.join(CLEANUP_TOKEN_FILE), &token)?;
                write_cleanup_intent(
                    &intent_path,
                    expected_candidate,
                    &canonical_worktree,
                    &token,
                )?;
                git::remove_worktree(&repo, &worktree).map_err(ge)?;
                true
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            match git::read_ref(&repo, &candidate_reference).map_err(ge)? {
                Some(actual) if actual == expected => true,
                Some(_) => return Err("cleanup candidate ref or worker HEAD changed".into()),
                None => false,
            }
        }
        Err(error) => return Err(io(error)),
    };
    if ref_present {
        let output = git::run_git(
            &repo,
            &["update-ref", "-d", &candidate_reference, expected_candidate],
        )
        .map_err(ge)?;
        if !output.status.success() {
            return Err("candidate ref changed during cleanup; record retained".into());
        }
    }
    result.cleaned_up = true;
    if result.lifecycle == Lifecycle::Running {
        reconcile_interrupted(&mut result);
    }
    atomic_write(&directory.join("result.json"), &result.to_json())?;
    match fs::remove_file(active) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(io(error)),
    }
    match fs::remove_file(&intent_path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(io(error)),
    }
    Ok(result)
}

fn extract_tool_call_entry(
    value: &serde_json::Value,
    seen_ids: &mut std::collections::BTreeSet<String>,
) -> Option<serde_json::Value> {
    let id = value
        .get("toolCallId")
        .or_else(|| value.get("tool_call_id"))
        .or_else(|| value.get("id"))
        .and_then(serde_json::Value::as_str)
        .filter(|s| !s.is_empty());
    if let Some(call_id) = id {
        if !seen_ids.insert(call_id.to_string()) {
            return None;
        }
    }
    let name = value
        .get("toolName")
        .or_else(|| value.get("name"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or("unknown");
    let arguments = value
        .get("arguments")
        .or_else(|| value.get("args"))
        .or_else(|| value.get("input"))
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    Some(serde_json::json!({
        "kind": "tool_call",
        "id": id,
        "name": name,
        "arguments": arguments,
    }))
}

fn push_assistant_content(
    content: &[serde_json::Value],
    entries: &mut Vec<serde_json::Value>,
    seen_ids: &mut std::collections::BTreeSet<String>,
    saw_assistant_text: &mut bool,
) {
    for part in content {
        match part.get("type").and_then(serde_json::Value::as_str) {
            Some("thinking") => {
                if let Some(text) = part
                    .get("thinking")
                    .or_else(|| part.get("text"))
                    .and_then(serde_json::Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    entries.push(serde_json::json!({ "kind": "thinking", "text": text }));
                }
            }
            Some("text") => {
                if let Some(text) = part
                    .get("text")
                    .and_then(serde_json::Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    *saw_assistant_text = true;
                    entries.push(serde_json::json!({ "kind": "assistant", "text": text }));
                }
            }
            Some("toolCall" | "tool_call" | "tool_use") => {
                if let Some(entry) = extract_tool_call_entry(part, seen_ids) {
                    entries.push(entry);
                }
            }
            _ => {}
        }
    }
}

/// Builds a compact JSON worker transcript from raw Pi RPC JSONL events so the
/// Desktop UI subagent tab can render prompt, thinking, assistant messages,
/// tool calls, and worked duration without re-parsing raw RPC frames.
pub(super) fn build_worker_transcript(
    task_id: &str,
    prompt: &str,
    raw_jsonl: &str,
    worked_duration_secs: f64,
) -> String {
    let mut entries: Vec<serde_json::Value> = Vec::new();
    let mut seen_tool_call_ids = std::collections::BTreeSet::new();
    let mut pending_thinking = String::new();
    let mut pending_text = String::new();
    let mut saw_assistant_text = false;

    let flush_buffers = |entries: &mut Vec<serde_json::Value>,
                         pending_thinking: &mut String,
                         pending_text: &mut String,
                         saw_assistant_text: &mut bool| {
        if !pending_thinking.is_empty() {
            entries.push(serde_json::json!({
                "kind": "thinking",
                "text": std::mem::take(pending_thinking),
            }));
        }
        if !pending_text.is_empty() {
            *saw_assistant_text = true;
            entries.push(serde_json::json!({
                "kind": "assistant",
                "text": std::mem::take(pending_text),
            }));
        }
    };

    for line in raw_jsonl.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(event) = serde_json::from_str::<serde_json::Value>(trimmed) else {
            continue;
        };
        let Some(event_type) = event.get("type").and_then(serde_json::Value::as_str) else {
            continue;
        };
        match event_type {
            "agent_start" | "message_start" => {
                flush_buffers(
                    &mut entries,
                    &mut pending_thinking,
                    &mut pending_text,
                    &mut saw_assistant_text,
                );
            }
            "message_update" => {
                if let Some(ame) = event.get("assistantMessageEvent") {
                    match ame.get("type").and_then(serde_json::Value::as_str) {
                        Some("text_delta") => {
                            if let Some(delta) = ame
                                .get("delta")
                                .or_else(|| ame.get("text"))
                                .and_then(serde_json::Value::as_str)
                            {
                                pending_text.push_str(delta);
                            }
                        }
                        Some("thinking_delta") => {
                            if let Some(delta) = ame
                                .get("delta")
                                .or_else(|| ame.get("text"))
                                .and_then(serde_json::Value::as_str)
                            {
                                pending_thinking.push_str(delta);
                            }
                        }
                        _ => {}
                    }
                } else if let Some(delta) = event.get("delta").and_then(serde_json::Value::as_str) {
                    pending_text.push_str(delta);
                }
            }
            "message_end" => {
                if let Some(message) = event.get("message") {
                    if message.get("role").and_then(serde_json::Value::as_str) == Some("assistant")
                    {
                        if let Some(content) =
                            message.get("content").and_then(serde_json::Value::as_array)
                        {
                            pending_thinking.clear();
                            pending_text.clear();
                            push_assistant_content(
                                content,
                                &mut entries,
                                &mut seen_tool_call_ids,
                                &mut saw_assistant_text,
                            );
                        } else {
                            flush_buffers(
                                &mut entries,
                                &mut pending_thinking,
                                &mut pending_text,
                                &mut saw_assistant_text,
                            );
                        }
                    }
                }
            }
            "tool_call" | "tool_execution_start" => {
                flush_buffers(
                    &mut entries,
                    &mut pending_thinking,
                    &mut pending_text,
                    &mut saw_assistant_text,
                );
                if let Some(entry) = extract_tool_call_entry(&event, &mut seen_tool_call_ids) {
                    entries.push(entry);
                }
            }
            "agent_end" => {
                flush_buffers(
                    &mut entries,
                    &mut pending_thinking,
                    &mut pending_text,
                    &mut saw_assistant_text,
                );
                if !saw_assistant_text {
                    if let Some(messages) =
                        event.get("messages").and_then(serde_json::Value::as_array)
                    {
                        for message in messages {
                            if message.get("role").and_then(serde_json::Value::as_str)
                                == Some("assistant")
                            {
                                if let Some(content) =
                                    message.get("content").and_then(serde_json::Value::as_array)
                                {
                                    push_assistant_content(
                                        content,
                                        &mut entries,
                                        &mut seen_tool_call_ids,
                                        &mut saw_assistant_text,
                                    );
                                }
                            }
                        }
                    }
                }
            }
            "agent_settled" => {
                flush_buffers(
                    &mut entries,
                    &mut pending_thinking,
                    &mut pending_text,
                    &mut saw_assistant_text,
                );
                if !saw_assistant_text {
                    if let Some(summary) = event
                        .get("summary")
                        .and_then(serde_json::Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        saw_assistant_text = true;
                        entries.push(serde_json::json!({ "kind": "assistant", "text": summary }));
                    }
                }
            }
            _ => {}
        }
    }
    flush_buffers(
        &mut entries,
        &mut pending_thinking,
        &mut pending_text,
        &mut saw_assistant_text,
    );

    let rounded_secs = (worked_duration_secs.max(0.0) * 1000.0).round() / 1000.0;
    serde_json::to_string_pretty(&serde_json::json!({
        "schema_version": 1,
        "task_id": task_id,
        "prompt": prompt,
        "worked_duration_secs": rounded_secs,
        "entries": entries,
    }))
    .unwrap_or_else(|_| "{}".to_string())
}

pub fn load_transcript(repo: &Path, task_id: &str) -> Result<Option<serde_json::Value>, String> {
    let repo = repository(repo)?;
    let path = task_directory(&repo, task_id)?.join("transcript.json");
    let raw = match fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(io(error)),
    };
    let parsed: serde_json::Value = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
    Ok(Some(parsed))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            loop {
                let unique = NEXT.fetch_add(1, Ordering::Relaxed);
                let path = std::env::temp_dir().join(format!(
                    "verity-storage-cleanup-{}-{unique}-{label}",
                    std::process::id()
                ));
                match fs::create_dir(&path) {
                    Ok(()) => return Self(path),
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(error) => panic!("create {}: {error}", path.display()),
                }
            }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn setup_partial_removal_fixture(
        label: &str,
        task_name: &str,
        write_intent: bool,
    ) -> (TempDir, PathBuf, PathBuf, PathBuf, CommitOid, String) {
        let temp = TempDir::new(label);
        let repo = temp.0.join("repo");
        fs::create_dir(&repo).unwrap();
        assert!(git::run_git(&repo, &["init", "-b", "main"])
            .unwrap()
            .status
            .success());
        fs::write(
            repo.join(".gitignore"),
            ".verity/
",
        )
        .unwrap();
        fs::write(
            repo.join("file.txt"),
            "base
",
        )
        .unwrap();
        let base = git::commit_worktree_changes(&repo, "base").unwrap();

        let repo = repository(&repo).unwrap();
        let task = TaskId::parse(task_name).unwrap();
        let worktree = repo.join(".verity/worktrees").join(task.as_str());
        git::create_worktree(&repo, &worktree, &task, &base).unwrap();
        fs::write(
            worktree.join("file.txt"),
            "candidate
",
        )
        .unwrap();
        let candidate = git::commit_worktree_changes(&worktree, "candidate").unwrap();

        let candidate_ref = candidate_ref_for(&task);
        git::update_ref_cas(&repo, &candidate_ref, &candidate, None).unwrap();

        let directory = task_dir(&repo, &task).unwrap();
        private_directory(&directory).unwrap();
        let result = DelegationResult {
            schema_version: verity_core::delegation::SCHEMA_VERSION,
            task_id: task.as_str().into(),
            mode: "unchecked".into(),
            lifecycle: Lifecycle::Completed,
            checking: CheckingOutcome::NotChecked,
            reason: "unchecked complete".into(),
            provider: "openai".into(),
            model: "gpt-5".into(),
            thinking: None,
            worktree_path: Some(worktree.to_string_lossy().into_owned()),
            base_commit: Some(base.as_str().into()),
            candidate_commit: Some(candidate.as_str().into()),
            checked_commit: None,
            request_digest: "0".repeat(64),
            checks: vec![],
            evidence: vec![],
            summary: String::new(),
            elapsed_ms: 0,
            tool_calls: 0,
            claim_limits: vec![],
            cleaned_up: false,
            failure_kind: None,
            phase: None,
        };
        atomic_write(&directory.join("result.json"), &result.to_json()).unwrap();

        let intent_path = directory.join(CLEANUP_INTENT_FILE);
        if write_intent {
            let canonical_worktree =
                checks::external_native_path(&worktree.canonicalize().unwrap());
            let token = generate_cleanup_token(task.as_str(), candidate.as_str());
            atomic_write(&worktree.join(CLEANUP_TOKEN_FILE), &token).unwrap();
            write_cleanup_intent(
                &intent_path,
                candidate.as_str(),
                &canonical_worktree,
                &token,
            )
            .unwrap();
        }

        // Simulate a partial Windows worktree removal: `.git` file and git worktree
        // metadata are gone, while the directory and a previously locked file remain.
        fs::remove_file(worktree.join(".git")).unwrap();
        let admin_dir = git::git_common_dir(&repo)
            .unwrap()
            .join("worktrees")
            .join(task.as_str());
        if admin_dir.exists() {
            fs::remove_dir_all(&admin_dir).unwrap();
        }
        fs::write(
            worktree.join("remnant.txt"),
            "locked-during-first-attempt\n",
        )
        .unwrap();

        (temp, repo, worktree, intent_path, candidate, candidate_ref)
    }

    #[test]
    fn cleanup_retries_after_partial_worktree_removal_with_matching_intent() {
        for (label, task_name, leave_stale_git_file) in [
            ("retry-ok", "partial-retry", false),
            ("retry-stale-git", "partial-stale-git", true),
        ] {
            let (_temp, repo, worktree, intent_path, candidate, candidate_ref) =
                setup_partial_removal_fixture(label, task_name, true);
            if leave_stale_git_file {
                fs::write(worktree.join(".git"), "gitdir: /nonexistent/stale\n").unwrap();
            }

            let cleaned = cleanup(&repo, task_name, candidate.as_str()).unwrap();
            assert!(cleaned.cleaned_up, "{label}");
            assert!(!worktree.exists(), "{label}");
            assert!(!intent_path.exists(), "{label}");
            assert_eq!(
                git::read_ref(&repo, &candidate_ref).unwrap(),
                None,
                "{label}"
            );
        }
    }

    #[test]
    fn cleanup_partial_removal_retry_rejects_mismatched_candidate_ref_or_token() {
        let (_temp, repo, worktree, intent_path, candidate, candidate_ref) =
            setup_partial_removal_fixture("retry-mismatch", "partial-mismatch", true);

        // Advance candidate ref to a different commit before retry.
        let other = git::read_ref(&repo, "HEAD").unwrap().unwrap();
        assert_ne!(other, candidate);
        git::update_ref_cas(&repo, &candidate_ref, &other, Some(&candidate)).unwrap();

        let err = cleanup(&repo, "partial-mismatch", candidate.as_str()).unwrap_err();
        assert!(
            err.contains("cleanup candidate ref or worker HEAD changed"),
            "{err}"
        );
        assert!(worktree.exists());
        assert!(intent_path.exists());

        // Spoofed/replaced directory without matching cleanup token is rejected.
        let (_temp2, repo2, worktree2, _intent2, candidate2, _ref2) =
            setup_partial_removal_fixture("retry-bad-token", "partial-bad-token", true);
        fs::write(worktree2.join(CLEANUP_TOKEN_FILE), "wrong-token").unwrap();
        assert!(cleanup(&repo2, "partial-bad-token", candidate2.as_str()).is_err());
        assert!(worktree2.exists());
    }

    #[test]
    fn cleanup_partial_removal_without_intent_fails_safely() {
        let (_temp, repo, worktree, _intent_path, candidate, _candidate_ref) =
            setup_partial_removal_fixture("retry-no-intent", "partial-no-intent", false);

        assert!(cleanup(&repo, "partial-no-intent", candidate.as_str()).is_err());
        assert!(worktree.exists());
    }

    #[test]
    fn cancel_enforces_exact_case_and_load_reconciles_dead_running_tasks() {
        let (_temp, repo, _worktree, _intent_path, candidate, _candidate_ref) =
            setup_partial_removal_fixture("cancel-reconcile", "TaskCase", false);
        let dir = task_dir(&repo, &TaskId::parse("TaskCase").unwrap()).unwrap();

        // Write a Running result with a live active lock.
        let mut running = load_result(&repo, "TaskCase").unwrap();
        running.lifecycle = Lifecycle::Running;
        running.checking = CheckingOutcome::Pending;
        atomic_write(&dir.join("result.json"), &running.to_json()).unwrap();
        let active = ActiveTask::acquire_new(dir.join("active")).unwrap();

        // Live task stays Running when loaded, and differently cased cancel is rejected.
        assert_eq!(
            load_result(&repo, "TaskCase").unwrap().lifecycle,
            Lifecycle::Running
        );
        assert!(cancel(&repo, "taskcase").is_err());
        assert!(!dir.join("cancel-requested").exists());
        cancel(&repo, "TaskCase").unwrap();
        assert!(dir.join("cancel-requested").is_file());

        // Once the controller dies (active lock dropped), load/list reconcile to Failed.
        drop(active);
        let loaded = load_result(&repo, "TaskCase").unwrap();
        assert_eq!(loaded.lifecycle, Lifecycle::Failed);
        assert_eq!(loaded.checking, CheckingOutcome::Failed);
        assert!(loaded.reason.contains("interrupted"), "{}", loaded.reason);
        assert_eq!(loaded.candidate_commit.as_deref(), Some(candidate.as_str()));
        let listed = list_results(&repo).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].lifecycle, Lifecycle::Failed);
    }
}
