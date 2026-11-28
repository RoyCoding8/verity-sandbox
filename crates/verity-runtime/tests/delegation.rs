use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use verity_core::delegation::*;
use verity_runtime::delegation::{
    candidate_ref, cleanup, delegate_with_options, list_results, DelegateOptions,
};
use verity_runtime::git::{commit_worktree_changes, read_ref, run_git};

struct Repository(PathBuf);
impl Repository {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "verity-delegation-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(path.join("src")).unwrap();
        fs::create_dir_all(path.join("tests")).unwrap();
        fs::write(path.join("src/value.mjs"), "export const value = 1;\n").unwrap();
        fs::write(
            path.join("src/config.rs"),
            "fn config() { let _ = \"a\".split(','); wait(); }\n",
        )
        .unwrap();
        fs::write(path.join("package.json"), "{\"type\":\"module\"}\n").unwrap();
        fs::write(path.join("tests/value.test.mjs"), "import {test} from 'node:test'; import assert from 'node:assert/strict'; import {value} from '../src/value.mjs'; test('required value',()=>assert.equal(value,2));\n").unwrap();
        assert!(run_git(&path, &["init", "-b", "main"])
            .unwrap()
            .status
            .success());
        commit_worktree_changes(&path, "baseline").unwrap();
        Self(path)
    }

    fn request(&self, task: &str, mode: &str) -> DelegationRequest {
        let mode = match mode {
            "audit" => DelegationMode::Audit,
            "tested" => DelegationMode::Tested {
                base_ref: "HEAD".into(),
                write_scope: vec!["src".into(), "tests".into(), "package.json".into()],
                forbidden: vec![],
                acceptance: "value equals two".into(),
                checks: vec![TestCheck {
                    id: "value".into(),
                    language: Language::JavaScript,
                    adapter: TestAdapter::Node,
                    project_dir: ".".into(),
                    targets: vec!["tests/value.test.mjs".into()],
                    protected_paths: vec![],
                }],
            },
            _ => DelegationMode::Unchecked {
                base_ref: "HEAD".into(),
                write_scope: vec!["src".into()],
                forbidden: vec![],
                exception_reason: "fixture explicitly exercises unchecked completion".into(),
            },
        };
        DelegationRequest {
            repo_path: self.0.to_string_lossy().into_owned(),
            task_id: task.into(),
            retry_of: None,
            goal: "update only assigned tree and commit".into(),
            execution: Execution {
                provider: "fixture".into(),
                model: "model".into(),
                thinking: Some("off".into()),
                timeout_secs: 5,
                max_tool_calls: 8,
            },
            mode,
        }
    }
}
impl Drop for Repository {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn options(scenario: &str) -> DelegateOptions {
    DelegateOptions { pi_program: Some("node".into()), pi_args: vec![Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/delegation-worker.mjs").to_string_lossy().into_owned(), scenario.into()],
        providers_json: Some(r#"[{"id":"fixture","base_url":"http://127.0.0.1:1/v1","api":"openai_compatible","models":["model"],"api_key_env":null},{"id":"other","base_url":"http://127.0.0.1:1","models":["other"]}]"#.into()),
        provider_keys: BTreeMap::from([("VERITY_DESKTOP_KEY_OTHER".into(), "unused-fixture-value".into())]), cancelled: Arc::new(AtomicBool::new(false)) }
}

#[test]
fn native_worker_retains_exact_candidate_checks_required_test_and_cleans_only_explicitly() {
    let repo = Repository::new();
    let base = read_ref(&repo.0, "HEAD").unwrap();
    let audit = delegate_with_options(repo.request("audit", "audit"), options("pass")).unwrap();
    assert_eq!(audit.lifecycle, Lifecycle::Completed);
    assert_eq!(audit.checking, CheckingOutcome::NotChecked);
    assert!(audit.worktree_path.is_none());
    let request = repo.request("tested", "tested");
    let result = delegate_with_options(request.clone(), options("pass")).unwrap();
    assert_eq!(
        result.checking,
        CheckingOutcome::Passed,
        "{}",
        result.reason
    );
    assert_eq!(result.checked_commit, result.candidate_commit);
    assert_eq!(result.checks[0].executed, 1);
    assert_eq!(read_ref(&repo.0, "HEAD").unwrap(), base);
    let candidate = result.candidate_commit.as_deref().unwrap();
    assert_eq!(
        read_ref(&repo.0, &candidate_ref("tested").unwrap())
            .unwrap()
            .unwrap()
            .as_str(),
        candidate
    );
    assert!(delegate_with_options(request, options("pass"))
        .unwrap_err()
        .contains("task_id"));
    assert!(cleanup(&repo.0, "tested", &"0".repeat(40)).is_err());
    let worktree = Path::new(result.worktree_path.as_ref().unwrap());
    fs::write(worktree.join("untracked.txt"), "retain me").unwrap();
    assert!(cleanup(&repo.0, "tested", candidate)
        .unwrap_err()
        .contains("dirty"));
    fs::remove_file(worktree.join("untracked.txt")).unwrap();
    let cleaned = cleanup(&repo.0, "tested", candidate).unwrap();
    assert!(cleaned.cleaned_up);
    assert!(!worktree.exists());
    assert!(read_ref(&repo.0, &candidate_ref("tested").unwrap())
        .unwrap()
        .is_none());
    assert_eq!(list_results(&repo.0).unwrap().len(), 2);
    assert!(cleanup(&repo.0, "tested", candidate).unwrap().cleaned_up);
}

#[test]
fn baseline_tests_cannot_be_deleted_weakened_or_reconfigured() {
    let repo = Repository::new();
    for scenario in ["weaken", "delete", "config"] {
        let result =
            delegate_with_options(repo.request(scenario, "tested"), options(scenario)).unwrap();
        assert_eq!(result.checking, CheckingOutcome::Failed);
        assert!(
            result
                .reason
                .contains("baseline test/config changed or deleted"),
            "{}",
            result.reason
        );
        assert!(Path::new(result.worktree_path.as_ref().unwrap()).exists());
    }
    let base = read_ref(&repo.0, "HEAD").unwrap().unwrap();
    let checks = match repo.request("frozen", "tested").mode {
        DelegationMode::Tested { checks, .. } => checks,
        _ => unreachable!(),
    };
    let frozen = verity_runtime::checks::freeze_baseline(&repo.0, &base, &checks).unwrap();
    assert!(frozen.contains_key("tests/value.test.mjs"));
    assert!(frozen.contains_key("package.json"));
    assert!(!frozen.contains_key("src/config.rs"));
}

#[test]
fn native_failures_retain_work_and_never_become_checked_passes() {
    let repo = Repository::new();
    for scenario in ["wrong-model", "wrong-sha", "dirty", "malformed", "crash"] {
        let result =
            delegate_with_options(repo.request(scenario, "tested"), options(scenario)).unwrap();
        assert_eq!(result.lifecycle, Lifecycle::Failed, "{}", result.reason);
        assert_eq!(result.checking, CheckingOutcome::Failed);
        assert!(Path::new(result.worktree_path.as_ref().unwrap()).exists());
        assert!(result.candidate_commit.is_some());
    }
    let unchecked =
        delegate_with_options(repo.request("unchecked", "unchecked"), options("pass")).unwrap();
    assert_eq!(
        unchecked.lifecycle,
        Lifecycle::Completed,
        "{}",
        unchecked.reason
    );
    assert_eq!(unchecked.checking, CheckingOutcome::NotChecked);
    assert!(unchecked.checks.is_empty());
    assert!(unchecked.checked_commit.is_none());
    let mut timeout = repo.request("timeout", "tested");
    timeout.execution.timeout_secs = 1;
    let result = delegate_with_options(timeout, options("timeout")).unwrap();
    assert_eq!(result.lifecycle, Lifecycle::TimedOut, "{}", result.reason);
    assert!(Path::new(result.worktree_path.as_ref().unwrap()).exists());
    let cancelled = options("pass");
    cancelled
        .cancelled
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let result = delegate_with_options(repo.request("cancelled", "tested"), cancelled).unwrap();
    assert_eq!(result.lifecycle, Lifecycle::Cancelled);
    assert!(Path::new(result.worktree_path.as_ref().unwrap()).exists());
}
