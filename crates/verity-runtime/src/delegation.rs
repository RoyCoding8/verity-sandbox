use crate::checks::{self, CheckContext};
use crate::git::{self, GitError};
use crate::pi_rpc::{run_selected_pi_prompt, PiRpcConfig, PiRpcError};
use crate::process::Deadline;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use verity_core::delegation::*;
use verity_core::{
    check_scope, resolve_delegation_outcome, AbortSignal, CommitOid, RelPath, TaskId,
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

fn io(error: std::io::Error) -> String {
    error.to_string()
}
fn ge(error: GitError) -> String {
    error.to_string()
}

fn repository(path: &Path) -> Result<PathBuf, String> {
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

fn storage(repo: &Path) -> Result<PathBuf, String> {
    let common = git::git_common_dir(repo)
        .map_err(ge)?
        .canonicalize()
        .map_err(io)?;
    Ok(checks::external_native_path(&common).join("verity-delegations"))
}

fn task_dir(repo: &Path, task: &TaskId) -> Result<PathBuf, String> {
    Ok(storage(repo)?.join(task.as_str()))
}

fn task_directory(repo: &Path, task: &str) -> Result<PathBuf, String> {
    let task = TaskId::parse(task).map_err(|e| e.to_string())?;
    task_dir(repo, &task)
}

fn private_directory(path: &Path) -> Result<(), String> {
    fs::create_dir_all(path).map_err(io)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).map_err(io)?;
    }
    Ok(())
}

fn atomic_write(path: &Path, text: &str) -> Result<(), String> {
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

struct ActiveTask {
    file: Option<File>,
    path: PathBuf,
    unlink_on_drop: bool,
}

impl ActiveTask {
    fn acquire_new(path: PathBuf) -> Result<Self, String> {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let seq = NEXT.fetch_add(1, Ordering::Relaxed);
        let temp = path.with_extension(format!("{}.{seq}.tmp", std::process::id()));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)
            .map_err(io)?;
        let published = (|| -> Result<(), String> {
            file.lock().map_err(io)?;
            file.write_all(b"locked\n").map_err(io)?;
            file.sync_all().map_err(io)?;
            fs::hard_link(&temp, &path).map_err(io)?;
            Ok(())
        })();
        if let Err(error) = published {
            drop(file);
            let _ = fs::remove_file(&temp);
            return Err(error);
        }
        let _ = fs::remove_file(&temp);
        Ok(Self {
            file: Some(file),
            path,
            unlink_on_drop: true,
        })
    }

    fn try_acquire(path: PathBuf) -> Result<Self, String> {
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .map_err(|e| format!("cleanup already active or unknown: {e}"))?;
        match file.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                return Err("cleanup already active or unknown: lock held".into());
            }
            Err(TryLockError::Error(error)) => {
                return Err(format!("cleanup already active or unknown: {error}"));
            }
        }
        Ok(Self {
            file: Some(file),
            path,
            unlink_on_drop: false,
        })
    }
}

impl Drop for ActiveTask {
    fn drop(&mut self) {
        if self.unlink_on_drop {
            let _ = fs::remove_file(&self.path);
        }
        drop(self.file.take());
    }
}

fn controller_active(marker: &Path) -> Result<bool, String> {
    let mut file = match OpenOptions::new().read(true).write(true).open(marker) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(io(error)),
    };
    match file.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => return Ok(true),
        Err(TryLockError::Error(error)) => return Err(io(error)),
    }
    let mut owner = String::new();
    file.read_to_string(&mut owner).map_err(io)?;
    if owner == "locked\n" {
        return Ok(false);
    }
    match owner.trim().parse::<u32>() {
        Ok(pid) if pid != 0 => legacy_controller_alive(pid),
        _ => Ok(true),
    }
}

#[cfg(unix)]
fn legacy_controller_alive(pid: u32) -> Result<bool, String> {
    unsafe extern "C" {
        fn kill(pid: i32, signal: i32) -> i32;
    }
    let pid = i32::try_from(pid).map_err(|_| "invalid controller PID")?;
    if unsafe { kill(pid, 0) } == 0 {
        return Ok(true);
    }
    const ESRCH: i32 = 3;
    Ok(std::io::Error::last_os_error().raw_os_error() != Some(ESRCH))
}

#[cfg(windows)]
fn legacy_controller_alive(pid: u32) -> Result<bool, String> {
    use std::ffi::c_void;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut c_void;
        fn WaitForSingleObject(handle: *mut c_void, timeout: u32) -> u32;
        fn CloseHandle(handle: *mut c_void) -> i32;
    }
    const SYNCHRONIZE: u32 = 0x0010_0000;
    const ERROR_INVALID_PARAMETER: i32 = 87;
    const WAIT_OBJECT_0: u32 = 0;
    let handle = unsafe { OpenProcess(SYNCHRONIZE, 0, pid) };
    if handle.is_null() {
        return Ok(std::io::Error::last_os_error().raw_os_error() != Some(ERROR_INVALID_PARAMETER));
    }
    let status = unsafe { WaitForSingleObject(handle, 0) };
    unsafe { CloseHandle(handle) };
    Ok(status != WAIT_OBJECT_0)
}

struct CheckerTree {
    repo: PathBuf,
    path: PathBuf,
}

struct CancellationMonitor {
    finished: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}
impl CancellationMonitor {
    fn start(directory: &Path, cancelled: Arc<AtomicBool>) -> Self {
        let finished = Arc::new(AtomicBool::new(false));
        let stopped = finished.clone();
        let marker = directory.join("cancel-requested");
        let thread = std::thread::spawn(move || {
            while !stopped.load(Ordering::Relaxed) {
                if marker.exists() {
                    cancelled.store(true, Ordering::Relaxed);
                    return;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        });
        Self {
            finished,
            thread: Some(thread),
        }
    }
}
impl Drop for CancellationMonitor {
    fn drop(&mut self) {
        self.finished.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
fn with_cleanup_git<T>(run: impl FnOnce() -> T) -> T {
    git::with_deadline(
        Instant::now(),
        Duration::from_secs(15),
        &Arc::new(AtomicBool::new(false)),
        run,
    )
}

fn create_delegation_worktree(
    repo: &Path,
    path: &Path,
    task: &TaskId,
    commit: &CommitOid,
) -> Result<(), String> {
    let existed = path.exists();
    git::create_worktree(repo, path, task, commit)
        .map(|_| ())
        .map_err(|error| {
            if !existed && path.exists() {
                let _ = with_cleanup_git(|| git::remove_worktree(repo, path));
            }
            ge(error)
        })
}

impl Drop for CheckerTree {
    fn drop(&mut self) {
        let _ = with_cleanup_git(|| git::remove_worktree(&self.repo, &self.path));
    }
}

fn reserve_task_directory(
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

fn candidate_ref_for(task: &TaskId) -> String {
    format!("refs/verity/candidates/{}", task.as_str())
}

pub fn candidate_ref(task_id: &str) -> Result<String, String> {
    let task = TaskId::parse(task_id).map_err(|e| e.to_string())?;
    Ok(candidate_ref_for(&task))
}

fn check_context<'a>(
    repo: &'a Path,
    checkout: &'a Path,
    evidence: &'a Path,
    deadline: &Deadline,
    cancelled: &'a AtomicBool,
) -> Result<CheckContext<'a>, String> {
    Ok(CheckContext {
        repo,
        checkout,
        evidence,
        timeout: deadline.remaining(cancelled)?,
        cancelled,
    })
}

pub fn delegate_with_options(
    request: DelegationRequest,
    options: DelegateOptions,
) -> Result<DelegationResult, String> {
    request.validate()?;
    let task = TaskId::parse(&request.task_id).map_err(|e| e.to_string())?;
    let candidate_reference = candidate_ref_for(&task);
    let started = Instant::now();
    let timeout = Duration::from_secs(request.execution.timeout_secs);
    let deadline = Deadline::new(started, timeout);
    let locate = || {
        let repo = repository(Path::new(&request.repo_path))?;
        let directory = task_dir(&repo, &task)?;
        Ok::<_, String>((repo, directory))
    };
    let (repo, directory) = match git::with_deadline(started, timeout, &options.cancelled, locate) {
        Err(reason) if deadline.abort_signal(&options.cancelled) != AbortSignal::None => {
            // Resolve controller storage within the cleanup budget to persist the abort.
            with_cleanup_git(locate).map_err(|_| reason)?
        }
        located => located?,
    };
    if crate::orchestrator::handoff_path_for(&repo, &task).exists() {
        return Err("task_id belongs to a legacy formal handoff; retry with a new task_id".into());
    }
    private_directory(directory.parent().ok_or("missing controller directory")?)?;
    let _active = reserve_task_directory(&repo, &directory, &task, &candidate_reference)?;
    let cancellation = CancellationMonitor::start(&directory, options.cancelled.clone());
    atomic_write(&directory.join("request.json"), &request.to_json())?;
    let mut result = DelegationResult {
        schema_version: SCHEMA_VERSION, task_id: request.task_id.clone(), mode: request.mode.kind().into(),
        lifecycle: Lifecycle::Running, checking: if matches!(request.mode, DelegationMode::Tested { .. } | DelegationMode::Formal { .. }) { CheckingOutcome::Failed } else { CheckingOutcome::NotChecked },
        reason: "delegation did not complete".into(), provider: request.execution.provider.clone(), model: request.execution.model.clone(), thinking: request.execution.thinking.clone(),
        worktree_path: None, base_commit: None, candidate_commit: None, checked_commit: None, request_digest: request.digest(),
        checks: vec![], evidence: vec![directory.join("request.json").to_string_lossy().into_owned()], summary: String::new(), elapsed_ms: 0, tool_calls: 0, cleaned_up: false,
        claim_limits: vec!["Native shell commands are cooperative. Dedicated edit/write guards are not OS filesystem isolation.".into(), "Passing tests establish the observed cases, not complete capture of the requested goal.".into(), "Formal scope, assumptions and bounds belong to each required check. A model check does not prove production code.".into(), "No candidate is automatically accepted or merged. Later edits require checking again.".into()],
    };
    let mut worker_timed_out = false;
    let outcome = git::with_deadline(started, timeout, &options.cancelled, || {
        deadline.remaining(&options.cancelled)?;
        execute(
            &request,
            &task,
            &candidate_reference,
            &options,
            &repo,
            &directory,
            &deadline,
            &mut result,
            &mut worker_timed_out,
        )
    });
    if result.checked_commit.is_none() {
        if let Some(worktree) = &result.worktree_path {
            with_cleanup_git(|| {
                if let Ok(Some(candidate)) = git::read_ref(Path::new(worktree), "HEAD") {
                    if let Ok(Some(old)) = git::read_ref(&repo, &candidate_reference) {
                        if git::update_ref_cas(&repo, &candidate_reference, &candidate, Some(&old))
                            .is_ok()
                        {
                            result.candidate_commit = Some(candidate.as_str().into());
                        }
                    }
                }
            });
        }
    }
    for name in ["worker.jsonl", "worker.stderr", "baseline.json"] {
        let path = directory.join(name);
        let text = path.to_string_lossy().into_owned();
        if path.is_file() && !result.evidence.contains(&text) {
            result.evidence.push(text);
        }
    }
    drop(cancellation);
    if directory.join("cancel-requested").is_file() {
        options.cancelled.store(true, Ordering::Relaxed);
    }
    let abort = match deadline.abort_signal(&options.cancelled) {
        AbortSignal::None if worker_timed_out => AbortSignal::TimedOut,
        signal => signal,
    };
    let worker_ok = outcome.is_ok();
    let checks_passed = worker_ok
        && !result.checks.is_empty()
        && result
            .checks
            .iter()
            .all(|check| check.outcome == CheckingOutcome::Passed);
    let (lifecycle, checking) =
        resolve_delegation_outcome(abort, request.mode.mode_kind(), worker_ok, checks_passed);
    result.lifecycle = lifecycle;
    result.checking = checking;
    match abort {
        AbortSignal::Cancelled => result.reason = "cancelled".into(),
        AbortSignal::TimedOut => {
            result.reason = match outcome {
                Err(reason) if worker_timed_out => reason,
                _ => "delegation wall-clock timeout".into(),
            };
        }
        AbortSignal::None => {
            if let Err(reason) = outcome {
                result.reason = reason;
            }
        }
    }
    result.elapsed_ms = started.elapsed().as_millis().min(u64::MAX as u128) as u64;
    atomic_write(&directory.join("result.json"), &result.to_json())?;
    Ok(result)
}

fn worker_environment(
    request: &DelegationRequest,
    options: &DelegateOptions,
    directory: &Path,
    cwd: &Path,
) -> Result<Vec<(String, String)>, String> {
    let mut env = vec![
        ("VERITY_WORKER_MODE".into(), request.mode.kind().into()),
        (
            "VERITY_WORKTREE".into(),
            if matches!(request.mode, DelegationMode::Audit) {
                String::new()
            } else {
                cwd.to_string_lossy().into_owned()
            },
        ),
        ("VERITY_DISABLE_SUBAGENT_TOOLS".into(), "1".into()),
        (
            "PI_CODING_AGENT_DIR".into(),
            directory.join("pi-agent").to_string_lossy().into_owned(),
        ),
    ];
    private_directory(&directory.join("pi-agent"))?;
    if let Some(raw) = &options.providers_json {
        let providers: Vec<serde_json::Value> = serde_json::from_str(raw)
            .map_err(|e| format!("invalid controller provider registration: {e}"))?;
        let matching: Vec<_> = providers
            .into_iter()
            .filter(|entry| entry["id"].as_str() == Some(request.execution.provider.as_str()))
            .collect();
        if matching.len() > 1 {
            return Err("duplicate selected provider registration".into());
        }
        if let Some(provider) = matching.first() {
            if !provider["models"].as_array().is_some_and(|models| {
                models
                    .iter()
                    .any(|model| model.as_str() == Some(request.execution.model.as_str()))
            }) {
                return Err("selected model is absent from selected provider registration".into());
            }
            if let Some(key_name) = provider["api_key_env"]
                .as_str()
                .filter(|key| !key.is_empty())
            {
                if !key_name.starts_with("VERITY_DESKTOP_KEY_")
                    || !key_name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'_')
                {
                    return Err("invalid selected credential variable".into());
                }
                let key = options
                    .provider_keys
                    .get(key_name)
                    .ok_or("selected provider credential unavailable")?;
                env.push((key_name.into(), key.clone()));
            }
            env.push((
                "VERITY_DESKTOP_PROVIDERS".into(),
                serde_json::to_string(&matching).map_err(|e| e.to_string())?,
            ));
            return Ok(env);
        }
    }
    env.push(("VERITY_DESKTOP_PROVIDERS".into(), "[]".into()));
    let key_name = match request.execution.provider.as_str() {
        "openai" => "OPENAI_API_KEY",
        "anthropic" => "ANTHROPIC_API_KEY",
        "google" | "gemini" => "GEMINI_API_KEY",
        "openrouter" => "OPENROUTER_API_KEY",
        _ => return Err("selected provider registration unavailable".into()),
    };
    if let Some(key) = options.provider_keys.get(key_name) {
        env.push((key_name.into(), key.clone()));
    } else {
        return Err(
            "selected provider credential unavailable; no user-wide authentication fallback".into(),
        );
    }
    Ok(env)
}

fn clean_candidate(worktree: &Path) -> Result<(), String> {
    let output = git::run_git(
        worktree,
        &["status", "--porcelain=v1", "--untracked-files=all"],
    )
    .map_err(ge)?;
    if !output.status.success() || !output.stdout.is_empty() {
        return Err("candidate contains uncommitted or untracked files".into());
    }
    Ok(())
}

fn verify_checker_checkout(worktree: &Path, expected: &CommitOid) -> Result<(), String> {
    if git::read_ref(worktree, "HEAD").map_err(ge)?.as_ref() != Some(expected) {
        return Err("checker HEAD changed from the pinned commit; verdict rejected".into());
    }
    let diff =
        git::run_git(worktree, &["diff", "--exit-code", expected.as_str(), "--"]).map_err(ge)?;
    if !diff.status.success() {
        return Err("checker changed tracked candidate inputs; verdict rejected".into());
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn execute(
    request: &DelegationRequest,
    task: &TaskId,
    candidate_reference: &str,
    options: &DelegateOptions,
    repo: &Path,
    directory: &Path,
    deadline: &Deadline,
    result: &mut DelegationResult,
    worker_timed_out: &mut bool,
) -> Result<(), String> {
    let mut frozen = BTreeMap::new();
    let formal_projects: Vec<_> = match &request.mode {
        DelegationMode::Formal { contract, .. } => contract
            .checks
            .iter()
            .map(|check| check.project_dir.as_str())
            .collect(),
        _ => vec![],
    };
    let authoritative: BTreeSet<String> = match &request.mode {
        DelegationMode::Formal { contract, .. } => contract
            .checks
            .iter()
            .flat_map(|check| {
                check.artifacts.iter().map(|artifact| {
                    if check.project_dir == "." {
                        artifact.path.trim_end_matches('/').to_owned()
                    } else {
                        format!(
                            "{}/{}",
                            check.project_dir.trim_end_matches('/'),
                            artifact.path.trim_end_matches('/')
                        )
                    }
                })
            })
            .collect(),
        _ => BTreeSet::new(),
    };
    let mut baseline_cases: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let cwd = if let Some((base_ref, _, _)) = request.mode.workspace() {
        let base = git::read_ref(repo, &format!("{base_ref}^{{commit}}"))
            .map_err(ge)?
            .ok_or("base_ref does not identify a commit")?;
        if let DelegationMode::Tested { checks, .. } = &request.mode {
            frozen = checks::freeze_baseline(repo, &base, checks)?;
        } else if !formal_projects.is_empty() {
            frozen = checks::freeze_runner_configs(repo, &base, &formal_projects)?;
            frozen.retain(|path, _| !authoritative.contains(path));
        }
        let worktree = repo.join(".verity/worktrees").join(task.as_str());
        create_delegation_worktree(repo, &worktree, task, &base)?;
        let worktree = checks::external_native_path(&worktree.canonicalize().map_err(io)?);
        result.worktree_path = Some(worktree.to_string_lossy().into_owned());
        result.base_commit = Some(base.as_str().into());
        git::update_ref_cas(repo, candidate_reference, &base, None).map_err(ge)?;
        result.candidate_commit = Some(base.as_str().into());
        atomic_write(&directory.join("result.json"), &result.to_json())?;
        worktree
    } else {
        repo.to_path_buf()
    };
    if let DelegationMode::Tested {
        checks: required, ..
    } = &request.mode
    {
        let base = CommitOid::parse(
            result
                .base_commit
                .as_deref()
                .ok_or("missing base identity")?,
        )
        .map_err(|e| e.to_string())?;
        let path = repo
            .join(".verity/checker-worktrees")
            .join(format!("{}-baseline", task.as_str()));
        create_delegation_worktree(repo, &path, task, &base)?;
        let baseline = CheckerTree {
            repo: repo.to_path_buf(),
            path,
        };
        let evidence = directory.join("baseline-checks");
        private_directory(&evidence)?;
        let mut number = 0;
        for check in required {
            let mut identities = vec![];
            let project = baseline.path.join(check.project_dir.trim_end_matches('/'));
            let cargo_targets = if check.adapter == TestAdapter::Cargo {
                let context = check_context(
                    repo,
                    &baseline.path,
                    &evidence,
                    deadline,
                    &options.cancelled,
                )?;
                let paths = checks::baseline_cargo_targets(&context, check)?;
                checks::freeze_cargo_targets(repo, &base, check, &paths, &mut frozen)?;
                paths
            } else {
                vec![]
            };
            for (index, target) in check.targets.iter().enumerate() {
                let existed = if check.adapter == TestAdapter::Cargo {
                    cargo_targets[index].is_some()
                } else {
                    project.join(target.trim_end_matches('/')).is_file()
                };
                if !existed {
                    continue;
                }
                let mut single = check.clone();
                single.targets = vec![target.clone()];
                let context = check_context(
                    repo,
                    &baseline.path,
                    &evidence,
                    deadline,
                    &options.cancelled,
                )?;
                let discovery = checks::run_test(&context, &single, number);
                deadline.remaining(&options.cancelled)?;
                verify_checker_checkout(&baseline.path, &base)?;
                number += 1;
                if discovery.case_ids.is_empty()
                    || discovery.unavailable
                    || !(discovery.outcome == CheckingOutcome::Passed
                        || discovery.reason.starts_with("required tests did not pass:"))
                {
                    return Err(format!(
                        "unavailable: cannot freeze required baseline case identities for {}: {}",
                        check.id, discovery.reason
                    ));
                }
                identities.extend(discovery.case_ids);
            }
            baseline_cases.insert(check.id.clone(), identities);
        }
        atomic_write(
            &directory.join("baseline-case-ids.json"),
            &serde_json::to_string(&baseline_cases).map_err(|e| e.to_string())?,
        )?;
        result
            .evidence
            .push(evidence.to_string_lossy().into_owned());
    }
    if result.base_commit.is_some() {
        atomic_write(
            &directory.join("baseline.json"),
            &serde_json::to_string(&frozen).map_err(|e| e.to_string())?,
        )?;
    }
    atomic_write(&directory.join("result.json"), &result.to_json())?;
    let bootstrap = directory.join("verity-worker.ts");
    fs::write(&bootstrap, include_str!("../resources/verity-worker.ts")).map_err(io)?;
    fs::write(
        directory.join("worker-policy.mjs"),
        include_str!("../resources/worker-policy.mjs"),
    )
    .map_err(io)?;
    let environment = worker_environment(request, options, directory, &cwd)?;
    let mut cfg = PiRpcConfig::default_pi(cwd.clone());
    if let Some(program) = &options.pi_program {
        cfg.program = program.clone();
    }
    cfg.args = options.pi_args.clone();
    cfg.args.extend(
        [
            "--mode",
            "rpc",
            "--no-session",
            "--no-extensions",
            "--no-skills",
            "--no-prompt-templates",
            "--no-themes",
            "-e",
        ]
        .into_iter()
        .map(str::to_string),
    );
    cfg.args.push(bootstrap.to_string_lossy().into_owned());
    if matches!(request.mode, DelegationMode::Audit) {
        cfg.args
            .extend(["--tools".into(), "read,grep,find,ls".into()]);
    }
    cfg.timeout = deadline.remaining(&options.cancelled)?;
    cfg.max_tool_calls = request.execution.max_tool_calls;
    let prompt = if matches!(request.mode, DelegationMode::Audit) {
        format!("Read-only audit. Repository {}. No worktree was created. Do not modify files or Git state. Only inspect and report.\n\n{}", repo.display(), request.goal)
    } else {
        let warning = if let DelegationMode::Unchecked {
            exception_reason, ..
        } = &request.mode
        {
            format!("WARNING: unchecked work is discouraged. Stop and use a checked mode unless supported testing/formal paths genuinely cannot apply. Exception supplied by the main agent: {exception_reason}\n")
        } else {
            String::new()
        };
        format!("{warning}Assigned worktree: {}\nWork and commit ONLY in this exact worktree. Do not create another worktree. Do not edit shared Git/controller metadata. Dedicated edit/write tools are restricted to this tree; native shell commands remain cooperative. The fixed main-owned request follows. Do not weaken baseline tests, configuration or formal artifacts. Commit all intended files. Your FINAL answer must be a JSON object {{\"candidate_commit\":\"<full HEAD SHA>\",\"summary\":\"what changed\"}}. The controller independently checks the committed candidate; never report a checker verdict.\n\n{}\n\n{}", cwd.display(), request.to_json(), request.goal)
    };
    let worker = run_selected_pi_prompt(
        &cfg,
        &request.execution,
        &environment,
        &prompt,
        &options.cancelled,
        &directory.join("worker"),
    )
    .map_err(|error| match error {
        PiRpcError::Timeout => {
            *worker_timed_out = true;
            "worker timed out".to_string()
        }
        other => other.to_string(),
    })?;
    result.tool_calls = worker.tool_calls;
    result.summary = worker.final_text.clone();
    deadline.remaining(&options.cancelled)?;
    if !worker.settled {
        return Err("worker did not settle".into());
    }
    if matches!(request.mode, DelegationMode::Audit) {
        result.reason = "audit completed without a worker worktree or checking operation".into();
        return Ok(());
    }
    let submission: serde_json::Value = serde_json::from_str(worker.final_text.trim())
        .map_err(|e| format!("missing or malformed structured candidate submission: {e}"))?;
    result.summary = submission["summary"]
        .as_str()
        .filter(|summary| !summary.trim().is_empty())
        .ok_or("submission requires a readable summary")?
        .into();
    let declared = CommitOid::parse(
        submission["candidate_commit"]
            .as_str()
            .ok_or("submission requires candidate_commit")?,
    )
    .map_err(|e| e.to_string())?;
    let head = git::read_ref(&cwd, "HEAD^{commit}")
        .map_err(ge)?
        .ok_or("missing worker HEAD")?;
    if declared != head {
        return Err("submitted candidate does not match stopped worker HEAD".into());
    }
    let base = CommitOid::parse(
        result
            .base_commit
            .as_deref()
            .ok_or("missing base identity")?,
    )
    .map_err(|e| e.to_string())?;
    if head == base {
        return Err("worker did not commit a candidate".into());
    }
    clean_candidate(&cwd)?;
    if !git::is_ancestor(repo, &base, &head).map_err(ge)? {
        return Err("candidate is not descended from the assigned base".into());
    }
    git::update_ref_cas(repo, candidate_reference, &head, Some(&base)).map_err(ge)?;
    result.candidate_commit = Some(head.as_str().into());
    atomic_write(&directory.join("result.json"), &result.to_json())?;
    let changed = git::changed_paths(repo, &base, &head).map_err(ge)?;
    let (_, scope, forbidden) = request.mode.workspace().ok_or("missing write scope")?;
    let paths = |values: &[String]| {
        values
            .iter()
            .map(|p| RelPath::parse(p).map_err(|e| e.to_string()))
            .collect::<Result<Vec<_>, _>>()
    };
    check_scope(&changed, &paths(scope)?, &paths(forbidden)?).map_err(|e| e.to_string())?;
    checks::validate_baseline(repo, &head, &frozen)?;
    if let DelegationMode::Tested { checks, .. } = &request.mode {
        checks::validate_added_runner_configs(repo, &base, &head, checks)?;
    } else if !formal_projects.is_empty() {
        checks::validate_added_configs(repo, &base, &head, &formal_projects, &authoritative)?;
    }
    if matches!(request.mode, DelegationMode::Unchecked { .. }) {
        result.reason =
            "unchecked candidate retained; no tests or formal obligations were run".into();
        return Ok(());
    }
    let checker_path = repo.join(".verity/checker-worktrees").join(task.as_str());
    create_delegation_worktree(repo, &checker_path, task, &head)?;
    let checker = CheckerTree {
        repo: repo.to_path_buf(),
        path: checker_path,
    };
    verify_checker_checkout(&checker.path, &head)?;
    if let DelegationMode::Formal { contract, .. } = &request.mode {
        checks::validate_formal_artifacts(&checker.path, &contract.checks)?;
    }
    let mut record = |mut checked: CheckResult| -> Result<(), String> {
        let verified = verify_checker_checkout(&checker.path, &head);
        if let Err(reason) = &verified {
            checked.outcome = CheckingOutcome::Failed;
            checked.reason.clone_from(reason);
        }
        result.checks.push(checked);
        verified?;
        deadline.remaining(&options.cancelled).map(|_| ())
    };
    match &request.mode {
        DelegationMode::Tested { checks, .. } => {
            for (index, check) in checks.iter().enumerate() {
                let context =
                    check_context(repo, &checker.path, directory, deadline, &options.cancelled)?;
                let mut checked = checks::run_test(&context, check, index);
                if let Some(required) = baseline_cases.get(&check.id) {
                    if let Some(missing) = required
                        .iter()
                        .find(|identity| !checked.case_ids.contains(identity))
                    {
                        checked.outcome = CheckingOutcome::Failed;
                        checked.reason =
                            format!("required baseline test case did not execute: {missing}");
                    }
                }
                record(checked)?;
            }
        }
        DelegationMode::Formal { contract, .. } => {
            for (index, check) in contract.checks.iter().enumerate() {
                let context =
                    check_context(repo, &checker.path, directory, deadline, &options.cancelled)?;
                record(checks::run_formal(&context, check, index))?;
            }
        }
        _ => unreachable!(),
    }
    if git::read_ref(&cwd, "HEAD").map_err(ge)?.as_ref() != Some(&head)
        || git::read_ref(repo, candidate_reference)
            .map_err(ge)?
            .as_ref()
            != Some(&head)
    {
        return Err("candidate identity changed during checking".into());
    }
    clean_candidate(&cwd)?;
    result.checked_commit = Some(head.as_str().into());
    deadline.remaining(&options.cancelled)?;
    if !result.checks.is_empty()
        && result
            .checks
            .iter()
            .all(|check| check.outcome == CheckingOutcome::Passed)
    {
        result.reason = "every required check passed on the exact candidate commit".into();
    } else {
        result.reason = result
            .checks
            .iter()
            .filter(|check| check.outcome != CheckingOutcome::Passed)
            .map(|check| format!("{}: {}", check.id, check.reason))
            .collect::<Vec<_>>()
            .join("; ");
    }
    Ok(())
}

pub fn try_load_result(repo: &Path, task_id: &str) -> Result<Option<DelegationResult>, String> {
    let repo = repository(repo)?;
    let path = task_directory(&repo, task_id)?.join("result.json");
    let raw = match fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(io(error)),
    };
    let result = DelegationResult::from_json(&raw)?;
    if result.task_id != task_id {
        return Err("result task identity mismatch".into());
    }
    Ok(Some(result))
}

pub fn load_result(repo: &Path, task_id: &str) -> Result<DelegationResult, String> {
    try_load_result(repo, task_id)?
        .ok_or_else(|| format!("delegation result not found for task '{task_id}'"))
}

pub fn cancel(repo: &Path, task_id: &str) -> Result<(), String> {
    let repo = repository(repo)?;
    let directory = task_directory(&repo, task_id)?;
    if !controller_active(&directory.join("active"))? {
        return Err("task is not active".into());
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
    let ref_present = match fs::symlink_metadata(&worktree) {
        Ok(_) => {
            if checks::external_native_path(&worktree.canonicalize().map_err(io)?) != expected_path
            {
                return Err("refusing unknown or redirected worker path".into());
            }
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
            if !status.status.success() || !status.stdout.is_empty() {
                return Err("refusing cleanup of dirty worker, including ignored files".into());
            }
            git::remove_worktree(&repo, &worktree).map_err(ge)?;
            true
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
        result.lifecycle = Lifecycle::Failed;
        result.reason = "controller interrupted before completion".into();
    }
    atomic_write(&directory.join("result.json"), &result.to_json())?;
    match fs::remove_file(active) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(io(error)),
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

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
                checking: CheckingOutcome::Failed,
                reason: "interrupted".into(),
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
            };
            atomic_write(&dir.join("result.json"), &record.to_json()).unwrap();
            let cleaned = cleanup(&repo, task_name, base.as_str()).unwrap();
            assert!(cleaned.cleaned_up);
            assert_eq!(cleaned.lifecycle, Lifecycle::Failed);
            assert_eq!(git::read_ref(&repo, &cref).unwrap(), None);
            // Calling cleanup again is idempotent.
            assert!(cleanup(&repo, task_name, base.as_str()).unwrap().cleaned_up);
        }

        let _ = fs::remove_dir_all(&root);
    }
}
