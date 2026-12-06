mod locks;
mod run;
mod storage;

use crate::git::GitError;
use std::collections::BTreeMap;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use verity_core::TaskId;

pub use run::delegate_with_options;
pub use storage::{
    cancel, cleanup, list_results, list_results_with_errors, load_result, load_transcript,
    try_load_result, UnreadableTaskResult,
};

#[derive(Clone, Default)]
pub struct DelegateOptions {
    pub pi_program: Option<String>,
    pub pi_args: Vec<String>,
    pub providers_json: Option<String>,
    pub provider_keys: BTreeMap<String, String>,
    pub cancelled: Arc<AtomicBool>,
}

impl DelegateOptions {
    pub fn from_environment() -> Self {
        Self {
            pi_program: std::env::var("VERITY_PI_BIN").ok(),
            providers_json: std::env::var("VERITY_DESKTOP_PROVIDERS").ok(),
            provider_keys: std::env::vars()
                .filter(|(name, _)| {
                    name.starts_with("VERITY_DESKTOP_KEY_") || name.ends_with("_API_KEY")
                })
                .collect(),
            ..Self::default()
        }
    }
}

pub(super) fn io(error: std::io::Error) -> String {
    error.to_string()
}
pub(super) fn ge(error: GitError) -> String {
    error.to_string()
}

pub(super) fn candidate_ref_for(task: &TaskId) -> String {
    format!("refs/verity/candidates/{}", task.as_str())
}

pub fn candidate_ref(task_id: &str) -> Result<String, String> {
    let task = TaskId::parse(task_id).map_err(|e| e.to_string())?;
    Ok(candidate_ref_for(&task))
}

#[cfg(test)]
mod tests {
    use super::storage::{atomic_write, repository, reserve_task_directory, storage, task_dir};
    use super::*;
    use crate::git;
    use std::fs;
    use verity_core::delegation::*;

    #[test]
    fn list_results_skips_corrupt_and_non_task_id_entries() {
        let root =
            std::env::temp_dir().join(format!("verity-list-results-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let init = git::run_git(&root, &["init"]).unwrap();
        assert!(init.status.success());

        let store = storage(&root).unwrap();
        fs::create_dir_all(&store).unwrap();

        // Valid result entry
        let valid = DelegationResult {
            schema_version: SCHEMA_VERSION,
            task_id: "valid-task".into(),
            mode: "audit".into(),
            lifecycle: Lifecycle::Completed,
            checking: CheckingOutcome::NotChecked,
            reason: "ok".into(),
            provider: "openai".into(),
            model: "gpt-5".into(),
            thinking: None,
            worktree_path: None,
            base_commit: None,
            candidate_commit: None,
            checked_commit: None,
            request_digest: "0".repeat(64),
            checks: vec![],
            evidence: vec![],
            summary: "done".into(),
            elapsed_ms: 1,
            tool_calls: 0,
            claim_limits: vec![],
            cleaned_up: false,
            failure_kind: None,
            phase: None,
        };
        let valid_dir = store.join("valid-task");
        fs::create_dir_all(&valid_dir).unwrap();
        fs::write(valid_dir.join("result.json"), valid.to_json()).unwrap();

        // Corrupt result.json entry
        let corrupt_dir = store.join("corrupt-task");
        fs::create_dir_all(&corrupt_dir).unwrap();
        fs::write(corrupt_dir.join("result.json"), "{not valid json").unwrap();

        // Non-TaskId directory name (spaces / invalid chars)
        let bad_name_dir = store.join("not a task id!");
        fs::create_dir_all(&bad_name_dir).unwrap();
        fs::write(bad_name_dir.join("result.json"), valid.to_json()).unwrap();

        let listed = list_results(&root).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].task_id, "valid-task");

        let (listed_with_err, unreadable) = list_results_with_errors(&root).unwrap();
        assert_eq!(listed_with_err, listed);
        assert_eq!(unreadable.len(), 1);
        assert_eq!(unreadable[0].task_id, "corrupt-task");
        assert!(!unreadable[0].error.is_empty());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn cleanup_is_idempotent_after_partial_crash_and_partial_task_dir_recovers() {
        let root = std::env::temp_dir().join(format!(
            "verity-cleanup-recovery-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        assert!(git::run_git(&root, &["init", "-b", "main"])
            .unwrap()
            .status
            .success());
        fs::write(
            root.join("a.txt"),
            "hello
",
        )
        .unwrap();
        let base = git::commit_worktree_changes(&root, "base").unwrap();
        let repo = repository(&root).unwrap();

        // 1. Partial task dir (crash before first result.json write) recovers cleanly.
        let partial_task = TaskId::parse("partial-task").unwrap();
        let partial_dir = task_dir(&repo, &partial_task).unwrap();
        fs::create_dir_all(&partial_dir).unwrap();
        fs::write(
            partial_dir.join("active"),
            "locked
",
        )
        .unwrap();
        fs::write(partial_dir.join("request.json"), "{}").unwrap();
        let cand_ref = candidate_ref_for(&partial_task);
        let active = reserve_task_directory(&repo, &partial_dir, &partial_task, &cand_ref).unwrap();
        // While live controller holds active lock, second reservation is rejected.
        assert!(reserve_task_directory(&repo, &partial_dir, &partial_task, &cand_ref).is_err());
        drop(active);

        // 2. Cleanup after prior crash between worktree removal and update-ref -d / result.json.
        for (task_name, delete_ref_first) in
            [("crash-before-ref", false), ("crash-after-ref", true)]
        {
            let tid = TaskId::parse(task_name).unwrap();
            let dir = task_dir(&repo, &tid).unwrap();
            fs::create_dir_all(&dir).unwrap();
            let cref = candidate_ref_for(&tid);
            if !delete_ref_first {
                git::update_ref_cas(&repo, &cref, &base, None).unwrap();
            }
            let expected_wt = repo.join(".verity/worktrees").join(tid.as_str());
            let record = DelegationResult {
                schema_version: SCHEMA_VERSION,
                task_id: task_name.into(),
                mode: "tested".into(),
                lifecycle: Lifecycle::Running,
                checking: CheckingOutcome::Pending,
                reason: "delegation in progress".into(),
                provider: "openai".into(),
                model: "gpt-5".into(),
                thinking: None,
                worktree_path: Some(expected_wt.to_string_lossy().into_owned()),
                base_commit: Some(base.as_str().into()),
                candidate_commit: Some(base.as_str().into()),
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
                phase: Some("worker".into()),
            };
            atomic_write(&dir.join("result.json"), &record.to_json()).unwrap();
            let cleaned = cleanup(&repo, task_name, base.as_str()).unwrap();
            assert!(cleaned.cleaned_up);
            assert_eq!(cleaned.lifecycle, Lifecycle::Failed);
            assert_eq!(cleaned.checking, CheckingOutcome::Failed);
            assert_eq!(cleaned.phase.as_deref(), Some("worker"));
            assert_eq!(git::read_ref(&repo, &cref).unwrap(), None);
            // Calling cleanup again is idempotent.
            assert!(cleanup(&repo, task_name, base.as_str()).unwrap().cleaned_up);
        }

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn worker_transcript_extracts_prompt_thinking_messages_tool_calls_and_duration() {
        let jsonl = [
            r#"{"type":"message_update","assistantMessageEvent":{"type":"thinking_delta","delta":"plan "}}"#,
            r#"{"type":"message_update","assistantMessageEvent":{"type":"thinking_delta","delta":"step"}}"#,
            r#"{"type":"tool_call","toolCallId":"tc-1","name":"read","arguments":{"path":"src/lib.rs"}}"#,
            r#"{"type":"tool_execution_start","toolCallId":"tc-1","toolName":"read","args":{"path":"src/lib.rs"}}"#,
            r#"{"type":"tool_execution_end","toolCallId":"tc-1","toolName":"read","isError":false,"result":{"content":[{"type":"text","text":"pub fn ok() {}"}],"details":{"exitCode":0}}}"#,
            r#"{"type":"tool_call","toolCallId":"tc-2","name":"bash","arguments":{"command":"false"}}"#,
            r#"{"type":"tool_execution_end","toolCallId":"tc-2","toolName":"bash","isError":true,"result":{"content":[{"type":"text","text":"command failed"}],"details":{"exitCode":2}}}"#,
            r#"{"type":"message_end","message":{"role":"toolResult","toolCallId":"tc-3","toolName":"bash","isError":false,"content":[],"details":{"exit_code":127}}}"#,
            r#"{"type":"message_end","message":{"role":"assistant","content":[{"type":"thinking","thinking":"final thought"},{"type":"text","text":"all done"}]}}"#,
        ]
        .join("\n");
        let raw = super::storage::build_worker_transcript("task-1", "fix bug", &jsonl, 12.3456);
        let parsed: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(parsed["task_id"], "task-1");
        assert_eq!(parsed["prompt"], "fix bug");
        assert_eq!(parsed["worked_duration_secs"], 12.346);
        let entries = parsed["entries"].as_array().unwrap();
        assert_eq!(entries.len(), 6);
        assert_eq!(
            entries[0],
            serde_json::json!({"kind": "thinking", "text": "plan step"})
        );
        assert_eq!(entries[1]["kind"], "tool_call");
        assert_eq!(entries[1]["id"], "tc-1");
        assert_eq!(entries[1]["name"], "read");
        assert_eq!(
            entries[1]["arguments"],
            serde_json::json!({"path": "src/lib.rs"})
        );
        assert_eq!(entries[1]["output"], "pub fn ok() {}");
        assert_eq!(entries[1]["is_error"], false);
        assert_eq!(entries[1]["exit_code"], 0);
        assert!(entries[1]["result"].is_object());

        assert_eq!(entries[2]["kind"], "tool_call");
        assert_eq!(entries[2]["id"], "tc-2");
        assert_eq!(
            entries[2]["arguments"],
            serde_json::json!({"command": "false"})
        );
        assert_eq!(entries[2]["output"], "command failed");
        assert_eq!(entries[2]["is_error"], true);
        assert_eq!(entries[2]["exit_code"], 2);
        assert_ne!(entries[2]["output"], "Done");

        assert_eq!(entries[3]["kind"], "tool_result");
        assert_eq!(entries[3]["id"], "tc-3");
        assert_eq!(entries[3]["is_error"], true);
        assert_eq!(entries[3]["exit_code"], 127);
        assert_ne!(entries[3]["output"], "Done");

        assert_eq!(
            entries[4],
            serde_json::json!({"kind": "thinking", "text": "final thought"})
        );
        assert_eq!(
            entries[5],
            serde_json::json!({"kind": "assistant", "text": "all done"})
        );
    }

    #[cfg(unix)]
    #[test]
    fn worker_jsonl_and_transcript_flush_incrementally_while_running() {
        use std::time::{Duration, Instant};

        let root =
            std::env::temp_dir().join(format!("verity-live-flush-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        assert!(git::run_git(&root, &["init", "-b", "main"])
            .unwrap()
            .status
            .success());
        fs::write(root.join("README.md"), "hi\n").unwrap();
        git::commit_worktree_changes(&root, "init").unwrap();

        let release = root.join("release");
        let script = format!(
            r#"read -r m
printf '%s\n' '{{"type":"response","id":"verity-model","success":true}}'
read -r s
printf '%s\n' '{{"type":"response","id":"verity-state","success":true,"data":{{"model":{{"provider":"openai","id":"gpt-5"}}}}}}'
read -r p
printf '%s\n' '{{"type":"tool_call","toolCallId":"tc-live","name":"bash","arguments":{{"command":"false"}}}}'
printf '%s\n' '{{"type":"tool_execution_end","toolCallId":"tc-live","toolName":"bash","isError":true,"result":{{"content":[{{"type":"text","text":"live failure"}}],"details":{{"exitCode":9}}}}}}'
while [ ! -f "{release}" ]; do sleep 0.02; done
printf '%s\n' '{{"type":"agent_settled","summary":"finished"}}'"#,
            release = release.display()
        );
        let request = DelegationRequest {
            retry_of: None,
            repo_path: root.to_string_lossy().into_owned(),
            task_id: "live-flush".into(),
            goal: "check live transcript".into(),
            execution: Execution {
                provider: "openai".into(),
                model: "gpt-5".into(),
                thinking: None,
                timeout_secs: 10,
                max_tool_calls: 4,
            },
            mode: DelegationMode::Audit,
        };
        let mut opts = DelegateOptions {
            pi_program: Some("/bin/sh".into()),
            pi_args: vec!["-c".into(), script],
            ..DelegateOptions::default()
        };
        opts.provider_keys
            .insert("OPENAI_API_KEY".into(), "test".into());

        let repo_canon = repository(&root).unwrap();
        let dir = task_dir(&repo_canon, &TaskId::parse("live-flush").unwrap()).unwrap();
        let handle = std::thread::spawn(move || delegate_with_options(request, opts));

        let until = Instant::now() + Duration::from_secs(5);
        let mut saw_live = false;
        while Instant::now() < until {
            let jsonl_ok = fs::read_to_string(dir.join("worker.jsonl"))
                .map(|raw| raw.contains("live failure"))
                .unwrap_or(false);
            let transcript_ok = load_transcript(&root, "live-flush")
                .ok()
                .flatten()
                .and_then(|doc| {
                    doc["entries"].as_array().and_then(|entries| {
                        entries.iter().find(|e| e["id"] == "tc-live").map(|e| {
                            e["output"] == "live failure"
                                && e["is_error"] == true
                                && e["exit_code"] == 9
                        })
                    })
                })
                .unwrap_or(false);
            if jsonl_ok && transcript_ok {
                saw_live = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        fs::write(&release, "go").unwrap();
        let result = handle.join().unwrap().unwrap();
        assert!(
            saw_live,
            "expected live worker.jsonl and transcript.json while running"
        );
        assert_eq!(result.lifecycle, Lifecycle::Completed);

        let _ = fs::remove_dir_all(&root);
    }
}
