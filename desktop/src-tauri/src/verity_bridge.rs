use serde::Serialize;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::State;
use verity_core::delegation::{DelegationRequest, DelegationResult};
use verity_core::{TaskId, VerdictStatus};
use verity_desktop::pi_ipc::PiAppState;
use verity_desktop::projects::normalize_project_path;
use verity_runtime::delegation::{self, DelegateOptions};
use verity_runtime::handoff::RunLog;
use verity_runtime::orchestrator::{
    approve_and_merge, load_handoff, verifier_kind_str, MergeResult, PersistedHandoff,
};

type DelegationTokens = HashMap<(String, String), Arc<AtomicBool>>;

const DELEGATION_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);

fn normalize_delegation_key(repo_path: &str, task_id: &str) -> (String, String) {
    let norm_repo = normalize_project_path(Path::new(repo_path.trim()))
        .to_string_lossy()
        .into_owned();
    (norm_repo, task_id.trim().to_string())
}

#[derive(Clone, Default)]
pub struct ActiveDelegations {
    tasks: Arc<Mutex<DelegationTokens>>,
    closing: Arc<AtomicBool>,
}

impl ActiveDelegations {
    pub fn shutdown(&self) {
        self.shutdown_with_timeout(DELEGATION_SHUTDOWN_TIMEOUT);
    }

    fn shutdown_with_timeout(&self, timeout: Duration) {
        self.closing.store(true, Ordering::Release);
        let deadline = Instant::now() + timeout;
        loop {
            {
                let tasks = self.tasks.lock().unwrap_or_else(|p| p.into_inner());
                if tasks.is_empty() {
                    break;
                }
                for token in tasks.values() {
                    token.store(true, Ordering::Release);
                }
            }
            if Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

struct ActiveDelegation {
    active: ActiveDelegations,
    key: (String, String),
}

impl Drop for ActiveDelegation {
    fn drop(&mut self) {
        self.active
            .tasks
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&self.key);
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HygieneViolationView {
    pub rule: String,
    pub path: String,
    pub line: usize,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct VerdictView {
    pub status: String,
    pub reason: String,
    pub checks_passed: usize,
    pub probes_satisfied: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HandoffView {
    pub task_id: String,
    pub base_commit: String,
    pub verifier: String,
    pub candidate_commit: String,
    pub changed_paths: Vec<String>,
    pub extracted_spec: String,
    pub back_translation: Option<String>,
    pub hygiene_clean: bool,
    pub hygiene_violations: Vec<HygieneViolationView>,
    pub verdict: VerdictView,
    pub spec_digest: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MergeResponse {
    pub status: String,
    pub commit: Option<String>,
    pub already_merged: bool,
    pub conflicts: Vec<String>,
}

fn verdict_status_str(status: VerdictStatus) -> &'static str {
    match status {
        VerdictStatus::Pass => "pass",
        VerdictStatus::Counterexample => "counterexample",
        VerdictStatus::Inconclusive => "inconclusive",
        VerdictStatus::InvalidReport => "invalid_report",
    }
}

impl From<PersistedHandoff> for HandoffView {
    fn from(record: PersistedHandoff) -> Self {
        let h = record.handoff;
        let hygiene_clean = h.hygiene.is_clean();
        Self {
            task_id: record.task_id.as_str().to_string(),
            base_commit: record.base_commit.as_str().to_string(),
            verifier: verifier_kind_str(record.verifier).to_string(),
            candidate_commit: h.candidate_commit.as_str().to_string(),
            changed_paths: h
                .changed_paths
                .into_iter()
                .map(|p| p.as_str().to_string())
                .collect(),
            extracted_spec: h.extracted_spec,
            back_translation: h.back_translation,
            hygiene_clean,
            hygiene_violations: h
                .hygiene
                .violations
                .into_iter()
                .map(|v| HygieneViolationView {
                    rule: v.rule,
                    path: v.path,
                    line: v.line,
                    detail: v.detail,
                })
                .collect(),
            verdict: VerdictView {
                status: verdict_status_str(h.verdict.status).to_string(),
                reason: h.verdict.reason,
                checks_passed: h.verdict.checks_passed,
                probes_satisfied: h.verdict.probes_satisfied,
            },
            spec_digest: h.spec_digest.to_hex(),
        }
    }
}

pub fn load_handoff_view(repo_dir: &Path, task_id: &str) -> Result<HandoffView, String> {
    let parsed_id = TaskId::parse(task_id).map_err(|e| e.to_string())?;
    let record = load_handoff(repo_dir, &parsed_id).map_err(|e| e.to_string())?;
    Ok(HandoffView::from(record))
}

/// Lists all persisted handoff JSON files under `<repo>/.verity/handoffs/`,
/// ignoring stale temp files or non-`.json` artifacts.
pub fn list_persisted_handoffs(repo_dir: &Path) -> Result<Vec<HandoffView>, String> {
    let dir = repo_dir.join(".verity").join("handoffs");
    if !dir.exists() {
        return Ok(Vec::new());
    }
    let entries = fs::read_dir(&dir)
        .map_err(|e| format!("failed to read handoffs directory {}: {}", dir.display(), e))?;

    let mut handoffs = Vec::new();
    for entry in entries {
        let Ok(entry) = entry else {
            continue;
        };
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let Ok(task_id) = TaskId::parse(stem) else {
            continue;
        };
        let Ok(record) = load_handoff(repo_dir, &task_id) else {
            continue;
        };
        handoffs.push(HandoffView::from(record));
    }

    handoffs.sort_by(|a, b| a.task_id.cmp(&b.task_id));
    Ok(handoffs)
}

pub fn approve_and_merge_view(
    repo_dir: &Path,
    task_id: &str,
    target_ref: &str,
    approved_digest: &str,
) -> Result<MergeResponse, String> {
    let parsed_id = TaskId::parse(task_id).map_err(|e| e.to_string())?;
    let target_ref = if target_ref == "HEAD" {
        let output = verity_runtime::git::run_git(repo_dir, &["symbolic-ref", "--quiet", "HEAD"])
            .map_err(|e| e.to_string())?;
        if !output.status.success() {
            return Err(
                "merge target requires a checked-out local branch; HEAD is detached or unavailable"
                    .into(),
            );
        }
        let branch = String::from_utf8(output.stdout)
            .map_err(|_| "merge target branch is not UTF-8".to_string())?;
        let branch = branch.trim_end_matches(['\r', '\n']);
        if !branch.starts_with("refs/heads/") {
            return Err("merge target must be a checked-out local branch".into());
        }
        branch.to_string()
    } else {
        target_ref.to_string()
    };
    match approve_and_merge(repo_dir, &parsed_id, &target_ref, approved_digest)
        .map_err(|e| e.to_string())?
    {
        MergeResult::Merged {
            commit,
            already_merged,
        } => Ok(MergeResponse {
            status: "merged".to_string(),
            commit: Some(commit.as_str().to_string()),
            already_merged,
            conflicts: Vec::new(),
        }),
        MergeResult::Conflict { conflicted_paths } => Ok(MergeResponse {
            status: "conflict".to_string(),
            commit: None,
            already_merged: false,
            conflicts: conflicted_paths
                .into_iter()
                .map(|p| p.as_str().to_string())
                .collect(),
        }),
    }
}

#[tauri::command]
pub async fn list_run_log(repo_path: String) -> Result<Vec<String>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let log = RunLog::open(&PathBuf::from(repo_path)).map_err(|e| e.to_string())?;
        log.read_lines().map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("blocking task failed: {}", e))?
}

#[tauri::command]
pub async fn delegate_subagent(
    state: State<'_, PiAppState>,
    active: State<'_, ActiveDelegations>,
    input: DelegationRequest,
) -> Result<DelegationResult, String> {
    let app_state = state.inner().clone();
    let active = active.inner().clone();
    let key = normalize_delegation_key(&input.repo_path, &input.task_id);
    let cancelled = Arc::new(AtomicBool::new(false));
    {
        let mut tasks = active
            .tasks
            .lock()
            .map_err(|_| "Delegation state unavailable")?;
        if active.closing.load(Ordering::Acquire) {
            return Err("Desktop is closing".into());
        }
        if tasks.contains_key(&key) {
            return Err("Task already active".into());
        }
        tasks.insert(key.clone(), cancelled.clone());
    }
    let guard = ActiveDelegation { active, key };
    tauri::async_runtime::spawn_blocking(move || {
        let _guard = guard;
        let selected_env = app_state.delegation_selection(&input.execution)?;
        let mut options = DelegateOptions::from_environment();
        options.cancelled = cancelled;
        options.provider_keys.clear();
        for (name, value) in selected_env {
            if name == "VERITY_DESKTOP_PROVIDERS" {
                options.providers_json = Some(value);
            } else {
                options.provider_keys.insert(name, value);
            }
        }
        delegation::delegate_with_options(input, options)
    })
    .await
    .map_err(|e| format!("blocking task failed: {e}"))?
}

#[tauri::command]
pub async fn cancel_delegation(
    active: State<'_, ActiveDelegations>,
    repo_path: String,
    task_id: String,
) -> Result<(), String> {
    let key = normalize_delegation_key(&repo_path, &task_id);
    let token = active
        .tasks
        .lock()
        .map_err(|_| "Delegation state unavailable")?
        .get(&key)
        .cloned();
    if let Some(token) = &token {
        token.store(true, Ordering::Release);
    }
    tauri::async_runtime::spawn_blocking(move || {
        match delegation::cancel(Path::new(&repo_path), &task_id) {
            Err(error) if token.is_some() && error == "task is not active" => Ok(()),
            result => result,
        }
    })
    .await
    .map_err(|e| format!("blocking task failed: {e}"))?
}

#[tauri::command]
pub async fn list_delegation_results(repo_path: String) -> Result<Vec<DelegationResult>, String> {
    tauri::async_runtime::spawn_blocking(move || delegation::list_results(Path::new(&repo_path)))
        .await
        .map_err(|e| format!("blocking task failed: {e}"))?
}

#[tauri::command]
pub async fn cleanup_delegation(
    repo_path: String,
    task_id: String,
    expected_candidate: String,
) -> Result<DelegationResult, String> {
    tauri::async_runtime::spawn_blocking(move || {
        delegation::cleanup(Path::new(&repo_path), &task_id, &expected_candidate)
    })
    .await
    .map_err(|e| format!("blocking task failed: {e}"))?
}

#[tauri::command]
pub async fn list_handoffs(repo_path: String) -> Result<Vec<HandoffView>, String> {
    tauri::async_runtime::spawn_blocking(move || list_persisted_handoffs(&PathBuf::from(repo_path)))
        .await
        .map_err(|e| format!("blocking task failed: {}", e))?
}

#[tauri::command]
pub async fn get_handoff(repo_path: String, task_id: String) -> Result<HandoffView, String> {
    tauri::async_runtime::spawn_blocking(move || {
        load_handoff_view(&PathBuf::from(repo_path), &task_id)
    })
    .await
    .map_err(|e| format!("blocking task failed: {}", e))?
}

#[tauri::command]
pub async fn approve_and_merge_handoff(
    repo_path: String,
    task_id: String,
    target_ref: String,
    approved_digest: String,
) -> Result<MergeResponse, String> {
    tauri::async_runtime::spawn_blocking(move || {
        approve_and_merge_view(
            &PathBuf::from(repo_path),
            &task_id,
            &target_ref,
            &approved_digest,
        )
    })
    .await
    .map_err(|e| format!("blocking task failed: {}", e))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::env;
    use std::time::{SystemTime, UNIX_EPOCH};
    use verity_core::{CheckerVerdict, CommitOid, RelPath, VerifierKind};
    use verity_runtime::handoff::build_spec_handoff;
    use verity_runtime::orchestrator::{handoff_path_for, handoff_to_json};

    fn git(repo: &Path, args: &[&str]) -> String {
        let output = verity_runtime::git::run_git(repo, args).unwrap();
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    }

    fn merge_fixture(scenario: &str) -> (PathBuf, String, String) {
        let repo = unique_temp_repo("merge-head");
        git(&repo, &["init", "-b", "develop"]);
        git(&repo, &["config", "user.email", "fixture@example.test"]);
        git(&repo, &["config", "user.name", "Fixture"]);
        fs::write(repo.join(".gitignore"), ".verity/\nignored.txt\n").unwrap();
        fs::write(repo.join("unchanged.txt"), "preserve tracked content\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-m", "base"]);
        let base = git(&repo, &["rev-parse", "HEAD"]);
        git(&repo, &["branch", "main"]);
        git(&repo, &["checkout", "-b", "candidate"]);
        let code = if scenario == "hygiene" {
            "pub fn value() -> u32 { 2 }\nkani::assume(false);\nassert!(true);\n"
        } else {
            "pub fn value() -> u32 { 2 }\nassert!(true);\n"
        };
        fs::write(repo.join("candidate.rs"), code).unwrap();
        git(&repo, &["add", "candidate.rs"]);
        git(&repo, &["commit", "-m", "candidate"]);
        let candidate = git(&repo, &["rev-parse", "HEAD"]);
        git(&repo, &["checkout", "develop"]);
        fs::write(repo.join("notes.txt"), "preserve untracked content\n").unwrap();
        fs::write(repo.join("ignored.txt"), "preserve ignored content\n").unwrap();
        let id = TaskId::parse("merge-head").unwrap();
        let handoff = build_spec_handoff(
            CommitOid::parse(&candidate).unwrap(),
            &[(RelPath::parse("candidate.rs").unwrap(), code.to_string())],
            VerifierKind::RustKani,
            CheckerVerdict {
                status: if scenario == "verdict" {
                    VerdictStatus::Inconclusive
                } else {
                    VerdictStatus::Pass
                },
                reason: "fixture".into(),
                checks_passed: 1,
                probes_satisfied: 1,
            },
            None,
        );
        let digest = handoff.spec_digest.to_hex();
        let record = PersistedHandoff {
            task_id: id.clone(),
            base_commit: CommitOid::parse(&base).unwrap(),
            verifier: VerifierKind::RustKani,
            handoff,
        };
        let path = handoff_path_for(&repo, &id);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, handoff_to_json(&record)).unwrap();
        (repo, base, digest)
    }

    #[test]
    fn head_target_merges_checked_out_non_main_branch_and_preserves_other_state() {
        let (repo, base, digest) = merge_fixture("pass");
        let result = approve_and_merge_view(&repo, "merge-head", "HEAD", &digest).unwrap();
        assert_eq!(result.status, "merged");
        assert!(!result.already_merged);
        let merged = result.commit.unwrap();
        assert_ne!(merged, base);
        assert_eq!(git(&repo, &["rev-parse", "refs/heads/develop"]), merged);
        assert_eq!(git(&repo, &["symbolic-ref", "HEAD"]), "refs/heads/develop");
        assert_eq!(git(&repo, &["rev-parse", "refs/heads/main"]), base);
        git(
            &repo,
            &["merge-base", "--is-ancestor", "candidate", "develop"],
        );
        assert!(repo.join("candidate.rs").exists());
        for (path, expected) in [
            ("unchanged.txt", "preserve tracked content\n"),
            ("notes.txt", "preserve untracked content\n"),
            ("ignored.txt", "preserve ignored content\n"),
        ] {
            assert_eq!(fs::read_to_string(repo.join(path)).unwrap(), expected);
        }
        assert_eq!(
            git(&repo, &["status", "--porcelain", "--untracked-files=no"]),
            ""
        );
        assert!(
            approve_and_merge_view(&repo, "merge-head", "HEAD", &digest)
                .unwrap()
                .already_merged
        );
        fs::remove_dir_all(repo).unwrap();
    }

    #[test]
    fn head_target_refuses_detached_moved_dirty_and_unapproved_targets() {
        for scenario in ["detached", "moved", "dirty", "digest", "verdict", "hygiene"] {
            let (repo, base, digest) = merge_fixture(scenario);
            let mut approved = digest;
            match scenario {
                "detached" => {
                    git(&repo, &["checkout", "--detach"]);
                }
                "moved" => {
                    git(&repo, &["commit", "--allow-empty", "-m", "moved"]);
                }
                "dirty" => {
                    fs::write(repo.join("unchanged.txt"), "user edit\n").unwrap();
                }
                "digest" => {
                    approved = "f".repeat(64);
                }
                "verdict" | "hygiene" => {}
                _ => unreachable!(),
            }
            let before = git(&repo, &["rev-parse", "refs/heads/develop"]);
            let error = approve_and_merge_view(&repo, "merge-head", "HEAD", &approved).unwrap_err();
            let expected = match scenario {
                "detached" => "checked-out local branch",
                "moved" => "differs from the verified base",
                "dirty" => "contains tracked changes",
                "digest" => "approved digest mismatch",
                "verdict" => "machine checker verdict",
                "hygiene" => "spec hygiene check failed",
                _ => unreachable!(),
            };
            assert!(error.contains(expected), "{scenario}: {error}");
            assert_eq!(
                git(&repo, &["rev-parse", "refs/heads/develop"]),
                before,
                "{scenario}"
            );
            assert_eq!(
                git(&repo, &["rev-parse", "refs/heads/main"]),
                base,
                "{scenario}"
            );
            if scenario == "dirty" {
                assert_eq!(
                    fs::read_to_string(repo.join("unchanged.txt")).unwrap(),
                    "user edit\n"
                );
            }
            fs::remove_dir_all(repo).unwrap();
        }
    }

    fn unique_temp_repo(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = env::temp_dir().join(format!(
            "verity-bridge-{}-{}-{}",
            label,
            std::process::id(),
            nanos
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_sample_handoff(repo_dir: &Path, task_id: &str, path: &str, code: &str) -> String {
        let id = TaskId::parse(task_id).unwrap();
        let base = CommitOid::parse(&"1".repeat(40)).unwrap();
        let candidate = CommitOid::parse(&"2".repeat(40)).unwrap();
        let rel = RelPath::parse(path).unwrap();
        let handoff = build_spec_handoff(
            candidate,
            &[(rel, code.to_string())],
            VerifierKind::RustKani,
            CheckerVerdict {
                status: VerdictStatus::Pass,
                reason: "all checks passed".to_string(),
                checks_passed: 2,
                probes_satisfied: 1,
            },
            Some("Safe addition checked.".to_string()),
        );
        let digest = handoff.spec_digest.to_hex();
        let record = PersistedHandoff {
            task_id: id.clone(),
            base_commit: base,
            verifier: VerifierKind::RustKani,
            handoff,
        };
        let target = handoff_path_for(repo_dir, &id);
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::write(&target, handoff_to_json(&record)).unwrap();
        digest
    }

    #[test]
    fn lists_and_loads_persisted_handoffs_and_ignores_temp_files() {
        let repo = unique_temp_repo("handoffs");

        // Empty repo without .verity/handoffs returns empty list.
        assert!(list_persisted_handoffs(&repo).unwrap().is_empty());

        let digest_b = write_sample_handoff(
            &repo,
            "task-b",
            "src/b.rs",
            "pub fn b() -> u32 { 1 }\nassert!(true);\n",
        );
        let digest_a = write_sample_handoff(
            &repo,
            "task-a",
            "src/a.rs",
            "pub fn a() -> u32 { 2 }\nkani::cover!(true);\n",
        );

        // Stale temp file from an interrupted write must be ignored.
        let stale_tmp = repo
            .join(".verity")
            .join("handoffs")
            .join("task-c.json.tmp.9999");
        fs::write(&stale_tmp, "{half written").unwrap();

        let listed = list_persisted_handoffs(&repo).unwrap();
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].task_id, "task-a");
        assert_eq!(listed[0].spec_digest, digest_a);
        assert_eq!(listed[1].task_id, "task-b");
        assert_eq!(listed[1].spec_digest, digest_b);

        let single = load_handoff_view(&repo, "task-a").unwrap();
        assert_eq!(single.task_id, "task-a");
        assert_eq!(single.verifier, "kani");
        assert!(single.hygiene_clean);
        assert_eq!(single.verdict.status, "pass");
        assert_eq!(single.changed_paths, vec!["src/a.rs"]);
        assert_eq!(
            single.back_translation.as_deref(),
            Some("Safe addition checked.")
        );

        // Invalid task IDs are rejected at the boundary.
        assert!(load_handoff_view(&repo, "../escape").is_err());

        let _ = fs::remove_dir_all(&repo);
    }

    #[test]
    fn list_persisted_handoffs_skips_corrupt_json_and_invalid_task_id_files() {
        let repo = unique_temp_repo("corrupt-handoff");
        let digest_ok = write_sample_handoff(
            &repo,
            "task-good",
            "src/good.rs",
            "pub fn good() -> u32 { 1 }\nassert!(true);\n",
        );
        let handoffs_dir = repo.join(".verity").join("handoffs");
        fs::write(handoffs_dir.join("task-corrupt.json"), "{not valid json").unwrap();
        fs::write(handoffs_dir.join("bad name!.json"), "{}").unwrap();

        let listed = list_persisted_handoffs(&repo).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].task_id, "task-good");
        assert_eq!(listed[0].spec_digest, digest_ok);

        let _ = fs::remove_dir_all(&repo);
    }

    #[test]
    fn delegation_keys_normalize_paths_and_shutdown_is_bounded() {
        let repo = unique_temp_repo("deleg-key");
        let k1 = normalize_delegation_key(&repo.to_string_lossy(), "task-1");
        let k2 = normalize_delegation_key(&repo.join(".").to_string_lossy(), " task-1 ");
        assert_eq!(k1, k2);

        let active = ActiveDelegations::default();
        let token = Arc::new(AtomicBool::new(false));
        active.tasks.lock().unwrap().insert(k1, Arc::clone(&token));

        let start = Instant::now();
        active.shutdown_with_timeout(Duration::from_millis(120));
        assert!(token.load(Ordering::Acquire));
        assert!(active.closing.load(Ordering::Acquire));
        assert!(start.elapsed() < Duration::from_secs(2));

        let _ = fs::remove_dir_all(&repo);
    }
}
