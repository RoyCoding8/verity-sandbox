use crate::fs_util::{
    atomic_write_bytes, atomic_write_bytes_with_tmp, default_verity_home, read_json_or_default,
};
use crate::projects::normalize_project_path;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use verity_core::restore_policy::{
    classify_restore_entry, collect_ancestors as collect_ancestor_strings, is_legacy_checkpoint,
    paths_overlap, resolved_session_id, select_checkpoint_index, CheckpointCandidate,
    CheckpointMatch, RestoreDiffStatus, RestoreEntryAction,
};
use verity_core::types::{sha256_bytes, CommitOid, RelPath, TypeError};

static SNAPSHOT_GIT_LOCK: Mutex<()> = Mutex::new(());
static CHECKPOINT_TMP_COUNTER: AtomicU64 = AtomicU64::new(0);
static STAGE_DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

const SHADOW_GIT_EXCLUDE: &str = ".git/\ntarget/\nnode_modules/\n.worktrees/\ndist/\n";
const GIT_COMMAND_TIMEOUT: Duration = Duration::from_secs(30);
const RESTORE_JOURNAL_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TargetedRevertOutcome {
    pub reverted_files: Vec<String>,
    pub redo_tree_oid: String,
    pub target_tree_oid: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnCheckpoint {
    pub session_id: String,
    pub entry_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_index: Option<usize>,
    pub prompt_preview: String,
    pub tree_oid: String,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LastRedoState {
    pub redo_tree_oid: String,
    pub files: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_tree_oid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckpointStore {
    #[serde(default)]
    pub checkpoints: Vec<TurnCheckpoint>,
    #[serde(default)]
    pub last_redo: Option<LastRedoState>,
}

fn sha256_hex(data: &[u8]) -> String {
    use std::fmt::Write;
    sha256_bytes(data)
        .iter()
        .fold(String::with_capacity(64), |mut s, b| {
            let _ = write!(&mut s, "{b:02x}");
            s
        })
}

pub fn project_snapshot_hash(project_dir: &Path) -> String {
    let canonical = normalize_project_path(project_dir);
    sha256_hex(canonical.to_string_lossy().as_bytes())[..16].to_string()
}

pub fn snapshot_dir_for_project(project_dir: &Path) -> PathBuf {
    default_verity_home()
        .join("snapshots")
        .join(project_snapshot_hash(project_dir))
}

pub fn shadow_git_dir_for_project(project_dir: &Path) -> PathBuf {
    snapshot_dir_for_project(project_dir).join("git")
}

pub fn checkpoints_path_for_project(project_dir: &Path) -> PathBuf {
    snapshot_dir_for_project(project_dir).join("checkpoints.json")
}

fn validate_tree_oid(oid: &str) -> Result<String, String> {
    let trimmed = oid.trim();
    let lowered = trimmed.to_ascii_lowercase();
    CommitOid::parse(&lowered)
        .map(|parsed| parsed.as_str().to_string())
        .map_err(|_| format!("invalid git tree OID: '{trimmed}'"))
}

fn validate_rel_path(rel_path: &str) -> Result<PathBuf, String> {
    let parsed = RelPath::parse(rel_path)
        .map_err(|e| format!("refusing unsafe path in snapshot '{rel_path}': {e}"))?;
    Ok(PathBuf::from(parsed.as_str()))
}

fn fs_key(rel_path: &str) -> String {
    if cfg!(any(windows, target_os = "macos")) {
        rel_path.to_ascii_lowercase()
    } else {
        rel_path.to_string()
    }
}

fn is_real_dir(meta: &fs::Metadata) -> bool {
    meta.is_dir() && !meta.file_type().is_symlink()
}

fn meta_opt(path: &Path, ctx: &str) -> Result<Option<fs::Metadata>, String> {
    match fs::symlink_metadata(path) {
        Ok(m) => Ok(Some(m)),
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => Ok(None),
        Err(e) => Err(format!("{ctx}: {e}")),
    }
}

fn collect_ancestors(rel_path: &str) -> Vec<(String, PathBuf)> {
    collect_ancestor_strings(rel_path)
        .into_iter()
        .map(|anc| {
            let mut buf = PathBuf::new();
            for seg in anc.split('/') {
                buf.push(seg);
            }
            (anc, buf)
        })
        .collect()
}

fn clean_git_command() -> Command {
    let mut cmd = Command::new("git");
    cmd.stdin(Stdio::null())
        .args(["-c", "core.autocrlf=false"])
        .env("GIT_TERMINAL_PROMPT", "0");
    for v in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    ] {
        cmd.env_remove(v);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

fn run_command_with_timeout(
    mut cmd: Command,
    stdin_bytes: Option<Vec<u8>>,
    desc: &str,
) -> Result<Output, String> {
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    if stdin_bytes.is_some() {
        cmd.stdin(Stdio::piped());
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to execute {desc}: {e}"))?;

    let stdin_handle = stdin_bytes.map(|bytes| {
        let mut stdin = child.stdin.take().expect("piped stdin");
        thread::spawn(move || {
            let _ = stdin.write_all(&bytes);
        })
    });
    let mut stdout_pipe = child.stdout.take().expect("piped stdout");
    let mut stderr_pipe = child.stderr.take().expect("piped stderr");
    let stdout_handle = thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout_pipe.read_to_end(&mut buf);
        buf
    });
    let stderr_handle = thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stderr_pipe.read_to_end(&mut buf);
        buf
    });

    let deadline = Instant::now() + GIT_COMMAND_TIMEOUT;
    let mut sleep_ms = 2u64;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    // Detach pipe reader/writer threads on timeout: an orphaned grandchild
                    // may still hold inherited pipe descriptors, so joining would deadlock.
                    drop(stdin_handle);
                    drop(stdout_handle);
                    drop(stderr_handle);
                    return Err(format!(
                        "{desc} timed out after {}s",
                        GIT_COMMAND_TIMEOUT.as_secs()
                    ));
                }
                thread::sleep(Duration::from_millis(sleep_ms));
                sleep_ms = (sleep_ms * 2).min(25);
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("failed while waiting for {desc}: {e}"));
            }
        }
    };
    if let Some(h) = stdin_handle {
        let _ = h.join();
    }
    let stdout = stdout_handle.join().unwrap_or_default();
    let stderr = stderr_handle.join().unwrap_or_default();
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

fn git_output_with_stdin(
    shadow_git_dir: Option<&Path>,
    work_tree: Option<&Path>,
    args: &[&str],
    stdin_bytes: Option<Vec<u8>>,
) -> Result<Output, String> {
    let mut cmd = clean_git_command();
    if let Some(d) = shadow_git_dir {
        cmd.arg("--git-dir").arg(d);
    }
    if let Some(w) = work_tree {
        cmd.arg("--work-tree").arg(w);
    }
    cmd.args(args);
    run_command_with_timeout(cmd, stdin_bytes, &format!("git {}", args.join(" ")))
}

fn git_output(
    shadow_git_dir: Option<&Path>,
    work_tree: Option<&Path>,
    args: &[&str],
) -> Result<Output, String> {
    git_output_with_stdin(shadow_git_dir, work_tree, args, None)
}

fn run_git_with_stdin(
    shadow_git_dir: Option<&Path>,
    work_tree: Option<&Path>,
    args: &[&str],
    stdin_bytes: Option<Vec<u8>>,
) -> Result<Vec<u8>, String> {
    let out = git_output_with_stdin(shadow_git_dir, work_tree, args, stdin_bytes)?;
    if !out.status.success() {
        return Err(format!(
            "git {} failed (exit {:?}): {}",
            args.join(" "),
            out.status.code(),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(out.stdout)
}

fn run_git(
    shadow_git_dir: Option<&Path>,
    work_tree: Option<&Path>,
    args: &[&str],
) -> Result<Vec<u8>, String> {
    run_git_with_stdin(shadow_git_dir, work_tree, args, None)
}

fn ensure_shadow_git_dir(project_dir: &Path) -> Result<(PathBuf, PathBuf), String> {
    if !project_dir.is_dir() {
        return Err(format!(
            "project directory does not exist or is not a directory: {}",
            project_dir.display()
        ));
    }
    let canonical = normalize_project_path(project_dir);
    let shadow = shadow_git_dir_for_project(&canonical);
    if !shadow.join("HEAD").exists() {
        fs::create_dir_all(&shadow).map_err(|e| {
            format!(
                "failed to create shadow git directory {}: {e}",
                shadow.display()
            )
        })?;
        let mut cmd = clean_git_command();
        cmd.args(["init", "--bare"]).arg(&shadow);
        let out = run_command_with_timeout(cmd, None, "git init --bare")?;
        if !out.status.success() {
            return Err(format!(
                "git init --bare failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
    }
    RestoreJournal::recover(&canonical, &shadow)?;
    let info = shadow.join("info");
    fs::create_dir_all(&info)
        .map_err(|e| format!("failed to create shadow git info directory: {e}"))?;
    fs::write(info.join("exclude"), SHADOW_GIT_EXCLUDE)
        .map_err(|e| format!("failed to write shadow git exclude file: {e}"))?;
    Ok((canonical, shadow))
}

fn capture_snapshot_in(project: &Path, shadow: &Path) -> Result<String, String> {
    run_git(Some(shadow), Some(project), &["add", "-A"])?;
    validate_tree_oid(&String::from_utf8_lossy(&run_git(
        Some(shadow),
        None,
        &["write-tree"],
    )?))
}

pub fn capture_snapshot(project_dir: &Path) -> Result<String, String> {
    let _guard = SNAPSHOT_GIT_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let (project, shadow) = ensure_shadow_git_dir(project_dir)?;
    capture_snapshot_in(&project, &shadow)
}

pub fn recover_project_restore(project_dir: &Path) -> Result<(), String> {
    let _guard = SNAPSHOT_GIT_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let project = normalize_project_path(project_dir);
    RestoreJournal::recover(&project, &shadow_git_dir_for_project(&project)).map_err(|error| {
        format!(
            "Could not recover interrupted restore in '{}': {error}",
            project.display()
        )
    })
}

/// Discards a stuck or corrupt `restore.journal` (and any leftover staging directories) for
/// `project_dir`. Returns `Ok(true)` if a journal was removed, `Ok(false)` if none existed.
pub fn discard_interrupted_restore(project_dir: &Path) -> Result<bool, String> {
    let _guard = SNAPSHOT_GIT_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let project = normalize_project_path(project_dir);
    let shadow = shadow_git_dir_for_project(&project);
    let journal_path = RestoreJournal::path(&shadow);
    let removed = match fs::remove_file(&journal_path) {
        Ok(()) => true,
        Err(e) if e.kind() == ErrorKind::NotFound => false,
        Err(e) => {
            return Err(format!(
                "failed to discard restore journal '{}': {e}",
                journal_path.display()
            ))
        }
    };
    cleanup_stale_stage_dirs(&shadow);
    Ok(removed)
}

fn verify_tree_exists(shadow: &Path, tree_oid: &str) -> Result<(), String> {
    let out = run_git(Some(shadow), None, &["cat-file", "-t", tree_oid])?;
    let kind = String::from_utf8_lossy(&out);
    if kind.trim() != "tree" {
        return Err(format!(
            "snapshot object {tree_oid} is '{}' rather than a git tree",
            kind.trim()
        ));
    }
    Ok(())
}

fn list_tree_entries(shadow: &Path, tree_oid: &str) -> Result<HashMap<String, String>, String> {
    let raw = run_git(Some(shadow), None, &["ls-tree", "-r", "-z", tree_oid])?;
    let mut entries = HashMap::new();
    for rec in raw.split(|&b| b == 0).filter(|r| !r.is_empty()) {
        let tab = rec
            .iter()
            .position(|&b| b == b'\t')
            .ok_or("malformed git ls-tree -z output")?;
        let header = std::str::from_utf8(&rec[..tab])
            .map_err(|e| format!("non-utf8 ls-tree header: {e}"))?;
        let path = std::str::from_utf8(&rec[tab + 1..])
            .map_err(|e| format!("non-utf8 ls-tree path: {e}"))?;
        validate_rel_path(path)?;
        let kind = header
            .split_whitespace()
            .nth(1)
            .ok_or("malformed git ls-tree -z header")?;
        entries.insert(path.to_string(), kind.to_string());
    }
    Ok(entries)
}

fn diff_trees(
    shadow: &Path,
    old_oid: &str,
    new_oid: &str,
) -> Result<Vec<(String, String)>, String> {
    let raw = run_git(
        Some(shadow),
        None,
        &[
            "diff-tree",
            "--no-renames",
            "-r",
            "--name-status",
            "-z",
            old_oid,
            new_oid,
        ],
    )?;
    let mut parts = raw.split(|&b| b == 0);
    let mut out = Vec::new();
    while let Some(st) = parts.next() {
        if st.is_empty() {
            continue;
        }
        let p = parts
            .next()
            .ok_or("malformed git diff-tree -z output: missing path")?;
        let status = String::from_utf8(st.to_vec())
            .map_err(|e| format!("non-utf8 diff-tree status: {e}"))?;
        let path =
            String::from_utf8(p.to_vec()).map_err(|e| format!("non-utf8 diff-tree path: {e}"))?;
        out.push((status, path));
    }
    Ok(out)
}

fn is_git_ignored(shadow: &Path, project: &Path, rel_path: &str) -> Result<bool, String> {
    let out = git_output(
        Some(shadow),
        Some(project),
        &["check-ignore", "--no-index", "-q", "--", rel_path],
    )?;
    match out.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        code => Err(format!(
            "shadow git check-ignore failed for {rel_path} (exit {code:?}): {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )),
    }
}

fn check_ancestors_no_symlink(project: &Path, rel_path: &str) -> Result<(), String> {
    for (anc_rel, anc_buf) in collect_ancestors(rel_path) {
        if meta_opt(
            &project.join(&anc_buf),
            &format!("preflight failed inspecting ancestor '{anc_rel}'"),
        )?
        .is_some_and(|m| m.file_type().is_symlink())
        {
            return Err(format!(
                "preflight collision: ancestor '{anc_rel}' of '{rel_path}' is a symlink"
            ));
        }
    }
    Ok(())
}

fn check_dir_all_descendants_removable(
    dir_abs: &Path,
    dir_rel: &str,
    removals_lookup: &HashSet<String>,
    recovering: bool,
) -> Result<(), String> {
    let mut entries = fs::read_dir(dir_abs)
        .map_err(|e| format!("preflight failed reading directory '{dir_rel}': {e}"))?
        .peekable();
    if entries.peek().is_none() && !recovering {
        return Err(format!(
            "preflight collision: replacing '{dir_rel}' would lose an empty directory that Git cannot restore"
        ));
    }
    for entry_res in entries {
        let entry =
            entry_res.map_err(|e| format!("preflight failed reading entry in '{dir_rel}': {e}"))?;
        let os_name = entry.file_name();
        let name = os_name
            .to_str()
            .ok_or_else(|| format!("preflight collision: non-utf8 entry inside '{dir_rel}'"))?;
        let child_rel = if dir_rel.is_empty() {
            name.to_string()
        } else {
            format!("{dir_rel}/{name}")
        };
        if matches!(RelPath::parse(name), Err(TypeError::DotGitSegment)) {
            return Err(format!(
                "preflight collision: refusing to disturb .git entry at '{child_rel}'"
            ));
        }
        let child = entry.path();
        let meta = fs::symlink_metadata(&child)
            .map_err(|e| format!("preflight failed inspecting '{child_rel}': {e}"))?;
        if is_real_dir(&meta) && (!recovering || removals_lookup.contains(&fs_key(&child_rel))) {
            check_dir_all_descendants_removable(&child, &child_rel, removals_lookup, recovering)?;
        } else if !removals_lookup.contains(&fs_key(&child_rel)) {
            return Err(format!("preflight collision: replacing directory '{dir_rel}' would lose ignored or unrelated file '{child_rel}'"));
        }
    }
    Ok(())
}

fn clear_readonly(path: &Path) {
    if let Ok(meta) = fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() {
            return;
        }
        let mut perms = meta.permissions();
        if perms.readonly() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                perms.set_mode(perms.mode() | 0o200);
            }
            #[cfg(not(unix))]
            perms.set_readonly(false);
            let _ = fs::set_permissions(path, perms);
        }
    }
}

fn remove_file_clearing_readonly(path: &Path) -> std::io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() == ErrorKind::PermissionDenied => {
            clear_readonly(path);
            fs::remove_file(path)
        }
        other => other,
    }
}

fn rename_clearing_readonly(src: &Path, dst: &Path) -> std::io::Result<()> {
    match fs::rename(src, dst) {
        Err(e) if e.kind() == ErrorKind::PermissionDenied => {
            clear_readonly(dst);
            fs::rename(src, dst)
        }
        other => other,
    }
}

fn unique_sibling_tmp(dst: &Path) -> PathBuf {
    let parent = dst
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let seq = STAGE_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    parent.join(format!(
        ".verity-stage-{}-{nanos}-{seq}.tmp",
        std::process::id()
    ))
}

fn move_staged_entry(src: &Path, dst: &Path) -> Result<(), String> {
    if rename_clearing_readonly(src, dst).is_ok() {
        return Ok(());
    }
    let meta = fs::symlink_metadata(src)
        .map_err(|e| format!("inspect staged entry '{}': {e}", src.display()))?;
    if fs::symlink_metadata(dst).is_ok_and(|m| m.file_type().is_symlink()) {
        remove_file_clearing_readonly(dst)
            .map_err(|e| format!("unlink symlink '{}': {e}", dst.display()))?;
    }
    let tmp = unique_sibling_tmp(dst);
    if meta.file_type().is_symlink() {
        let target = fs::read_link(src)
            .map_err(|e| format!("read staged symlink '{}': {e}", src.display()))?;
        #[cfg(unix)]
        std::os::unix::fs::symlink(&target, &tmp)
            .map_err(|e| format!("create temp symlink '{}': {e}", tmp.display()))?;
        #[cfg(windows)]
        {
            let target_path = if target.is_absolute() {
                target.clone()
            } else {
                dst.parent()
                    .filter(|p| !p.as_os_str().is_empty())
                    .unwrap_or_else(|| Path::new("."))
                    .join(&target)
            };
            let is_dir = fs::metadata(&target_path).is_ok_and(|m| m.is_dir())
                || fs::symlink_metadata(src).is_ok_and(|m| m.is_dir());
            if is_dir {
                std::os::windows::fs::symlink_dir(&target, &tmp)
                    .map_err(|e| format!("create temp dir symlink '{}': {e}", tmp.display()))?;
            } else {
                std::os::windows::fs::symlink_file(&target, &tmp)
                    .map_err(|e| format!("create temp symlink '{}': {e}", tmp.display()))?;
            }
        }
        if let Err(e) = rename_clearing_readonly(&tmp, dst) {
            let _ = remove_file_clearing_readonly(&tmp).or_else(|_| fs::remove_dir(&tmp));
            return Err(format!("replace with symlink '{}': {e}", dst.display()));
        }
        let _ = remove_file_clearing_readonly(src);
        return Ok(());
    }
    let copy_res = (|| -> std::io::Result<()> {
        let mut reader = fs::File::open(src)?;
        let mut writer = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        std::io::copy(&mut reader, &mut writer)?;
        writer.sync_all()?;
        drop(writer);
        let _ = fs::set_permissions(&tmp, meta.permissions());
        rename_clearing_readonly(&tmp, dst)
    })();
    if let Err(e) = copy_res {
        let _ = remove_file_clearing_readonly(&tmp);
        return Err(format!("write restored file '{}': {e}", dst.display()));
    }
    let _ = remove_file_clearing_readonly(src);
    Ok(())
}

struct RestorePlan {
    tree_oid: String,
    ordered_files: Vec<String>,
    removals: Vec<(String, PathBuf)>,
    restores: Vec<(String, PathBuf, bool)>,
    removals_lookup: HashSet<String>,
    restores_ancestors: HashSet<String>,
}

fn apply_restore_plan(
    shadow: &Path,
    project: &Path,
    mut plan: RestorePlan,
) -> Result<Vec<String>, String> {
    plan.removals.sort_by_key(|a| std::cmp::Reverse(a.0.len()));

    for (rel, buf) in &plan.removals {
        check_ancestors_no_symlink(project, rel)?;
        let full = project.join(buf);
        if let Some(meta) = meta_opt(
            &full,
            &format!("preflight failed inspecting removal target '{rel}'"),
        )? {
            if is_real_dir(&meta) {
                if !plan.restores_ancestors.contains(&fs_key(rel)) {
                    check_dir_all_descendants_removable(&full, rel, &plan.removals_lookup, false)?;
                }
            } else if is_git_ignored(shadow, project, rel)? {
                return Err(format!(
                    "preflight collision: refusing to delete ignored file '{rel}'"
                ));
            }
        }
    }

    'restores: for (rel, buf, refuse_if_present) in &plan.restores {
        for (anc_rel, anc_buf) in collect_ancestors(rel) {
            if let Some(meta) = meta_opt(
                &project.join(&anc_buf),
                &format!("preflight failed inspecting ancestor '{anc_rel}' of '{rel}'"),
            )? {
                if !is_real_dir(&meta) {
                    if !plan.removals_lookup.contains(&fs_key(&anc_rel)) {
                        return Err(format!("preflight collision: cannot restore '{rel}' because ancestor '{anc_rel}' is an ignored or unrelated file/symlink"));
                    }
                    continue 'restores;
                }
            }
        }
        let full = project.join(buf);
        if let Some(meta) = meta_opt(
            &full,
            &format!("preflight failed inspecting restore target '{rel}'"),
        )? {
            if is_real_dir(&meta) {
                check_dir_all_descendants_removable(&full, rel, &plan.removals_lookup, false)?;
            } else if *refuse_if_present || is_git_ignored(shadow, project, rel)? {
                return Err(format!(
                    "preflight collision: refusing to overwrite ignored or unindexed file '{rel}'"
                ));
            }
        }
    }

    let removals: Vec<String> = plan.removals.into_iter().map(|(rel, _)| rel).collect();
    let restores: Vec<String> = plan.restores.into_iter().map(|(rel, _, _)| rel).collect();
    let keep_dirs: Vec<String> = plan.restores_ancestors.into_iter().collect();
    if !removals.is_empty() || !restores.is_empty() {
        RestoreJournal::start(
            project,
            shadow,
            plan.tree_oid,
            removals,
            restores,
            keep_dirs,
        )?;
    }
    Ok(plan.ordered_files)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
enum EntryDigest {
    Missing,
    Dir,
    File(String),
    Link(PathBuf),
}

impl EntryDigest {
    fn read(root: &Path, relative: &str) -> Result<Self, String> {
        let path = root.join(validate_rel_path(relative)?);
        for (_, ancestor) in collect_ancestors(relative) {
            if !meta_opt(&root.join(ancestor), "inspect restore ancestor")?
                .is_some_and(|m| is_real_dir(&m))
            {
                return Ok(Self::Missing);
            }
        }
        let context = format!("inspect restore path {}", path.display());
        let Some(meta) = meta_opt(&path, &context)? else {
            return Ok(Self::Missing);
        };
        if is_real_dir(&meta) {
            return Ok(Self::Dir);
        }
        if meta.file_type().is_symlink() {
            let target = fs::read_link(&path).map_err(|e| format!("{context}: {e}"))?;
            return Ok(Self::Link(target));
        }
        if !meta.is_file() {
            return Err(format!("{context}: unsupported file type"));
        }
        let bytes = fs::read(&path).map_err(|e| format!("{context}: {e}"))?;
        Ok(Self::File(sha256_hex(&bytes)))
    }
}

fn remove_empty_dir_tree(dir: &Path) -> std::io::Result<()> {
    for entry_res in fs::read_dir(dir)? {
        let entry = entry_res?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        if is_real_dir(&meta) {
            remove_empty_dir_tree(&path)?;
        } else {
            return Err(std::io::Error::new(
                ErrorKind::DirectoryNotEmpty,
                format!("unexpected entry '{}' inside directory", path.display()),
            ));
        }
    }
    fs::remove_dir(dir)
}

fn remove_dir_all_clearing_readonly(dir: &Path) -> std::io::Result<()> {
    match fs::remove_dir_all(dir) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(_) => {
            fn clear_tree_readonly(path: &Path) {
                let Ok(meta) = fs::symlink_metadata(path) else {
                    return;
                };
                if is_real_dir(&meta) {
                    clear_readonly(path);
                    if let Ok(entries) = fs::read_dir(path) {
                        for entry in entries.flatten() {
                            clear_tree_readonly(&entry.path());
                        }
                    }
                } else if !meta.file_type().is_symlink() {
                    clear_readonly(path);
                }
            }
            clear_tree_readonly(dir);
            fs::remove_dir_all(dir)
        }
    }
}

struct StageDirGuard(PathBuf);

impl Drop for StageDirGuard {
    fn drop(&mut self) {
        let _ = remove_dir_all_clearing_readonly(&self.0);
    }
}

fn cleanup_stale_stage_dirs(shadow: &Path) {
    let Some(parent) = shadow.parent() else {
        return;
    };
    let Ok(entries) = fs::read_dir(parent) else {
        return;
    };
    for entry in entries.flatten() {
        if entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with("restore-stage-"))
        {
            let _ = remove_dir_all_clearing_readonly(&entry.path());
        }
    }
}

fn fresh_stage_dir(shadow: &Path) -> Result<StageDirGuard, String> {
    let seq = STAGE_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let dir = shadow.with_file_name(format!(
        "restore-stage-{}-{nanos}-{seq}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).map_err(|e| format!("create restore staging directory: {e}"))?;
    Ok(StageDirGuard(dir))
}

fn tree_entry_mode(shadow: &Path, tree_oid: &str, rel: &str) -> Result<Option<String>, String> {
    let pathspec = format!(":(literal){rel}");
    let raw = run_git(
        Some(shadow),
        None,
        &["ls-tree", "-r", "-z", tree_oid, "--", &pathspec],
    )?;
    for rec in raw.split(|&b| b == 0).filter(|r| !r.is_empty()) {
        let tab = rec
            .iter()
            .position(|&b| b == b'\t')
            .ok_or("malformed git ls-tree -z output")?;
        let path = std::str::from_utf8(&rec[tab + 1..])
            .map_err(|e| format!("non-utf8 ls-tree path: {e}"))?;
        if path == rel {
            let header = std::str::from_utf8(&rec[..tab])
                .map_err(|e| format!("non-utf8 ls-tree header: {e}"))?;
            let mode = header
                .split_whitespace()
                .next()
                .ok_or("malformed git ls-tree -z header")?;
            return Ok(Some(mode.to_string()));
        }
    }
    Ok(None)
}

fn entry_matches_target(
    project: &Path,
    shadow: &Path,
    tree_oid: &str,
    rel: &str,
    actual: &EntryDigest,
) -> Result<bool, String> {
    if matches!(actual, EntryDigest::Missing | EntryDigest::Dir) {
        return Ok(false);
    }
    let Some(mode) = tree_entry_mode(shadow, tree_oid, rel)? else {
        return Ok(false);
    };
    let is_target_link = mode == "120000";
    let is_target_file = mode == "100644" || mode == "100755";
    match actual {
        EntryDigest::File(_) if !is_target_file => return Ok(false),
        EntryDigest::Link(_) if !is_target_link => return Ok(false),
        _ => {}
    }
    #[cfg(unix)]
    if matches!(actual, EntryDigest::File(_)) {
        use std::os::unix::fs::PermissionsExt;
        let path = project.join(validate_rel_path(rel)?);
        let Some(meta) = meta_opt(&path, &format!("inspect restore mode {}", path.display()))?
        else {
            return Ok(false);
        };
        if !meta.is_file() || meta.file_type().is_symlink() {
            return Ok(false);
        }
        let is_exec = (meta.permissions().mode() & 0o100) != 0;
        if is_exec != (mode == "100755") {
            return Ok(false);
        }
    }
    #[cfg(not(unix))]
    let _ = project;
    let spec = format!("{tree_oid}:{rel}");
    let bytes = run_git(Some(shadow), None, &["cat-file", "blob", &spec])?;
    Ok(match actual {
        EntryDigest::File(digest) => *digest == sha256_hex(&bytes),
        EntryDigest::Link(target) => {
            target.as_os_str().to_string_lossy().as_bytes() == bytes.as_slice()
        }
        EntryDigest::Missing | EntryDigest::Dir => false,
    })
}

#[derive(Debug, Serialize, Deserialize)]
struct RestoreJournal {
    version: u32,
    project: PathBuf,
    tree_oid: String,
    removals: Vec<String>,
    restores: Vec<String>,
    keep_dirs: Vec<String>,
    before: BTreeMap<String, EntryDigest>,
}

impl RestoreJournal {
    fn path(shadow: &Path) -> PathBuf {
        shadow.with_file_name("restore.journal")
    }

    fn start(
        project: &Path,
        shadow: &Path,
        tree_oid: String,
        removals: Vec<String>,
        restores: Vec<String>,
        keep_dirs: Vec<String>,
    ) -> Result<(), String> {
        let mut before = BTreeMap::new();
        for rel in removals.iter().chain(&restores) {
            for name in collect_ancestor_strings(rel)
                .into_iter()
                .chain([rel.clone()])
            {
                if let std::collections::btree_map::Entry::Vacant(entry) =
                    before.entry(fs_key(&name))
                {
                    entry.insert(EntryDigest::read(project, &name)?);
                }
            }
        }
        let journal = Self {
            version: RESTORE_JOURNAL_VERSION,
            project: project.to_path_buf(),
            tree_oid,
            removals,
            restores,
            keep_dirs,
            before,
        };
        let payload =
            serde_json::to_vec(&journal).map_err(|e| format!("serialize restore journal: {e}"))?;
        let mut record = sha256_hex(&payload).into_bytes();
        record.push(b'\n');
        record.extend(payload);
        atomic_write_bytes(&Self::path(shadow), &record, true)
            .map_err(|e| format!("persist restore journal: {e}"))?;
        #[cfg(test)]
        tests::restore_boundary("prepared");
        journal.apply(project, shadow, false)
    }

    fn recover(project: &Path, shadow: &Path) -> Result<(), String> {
        let path = Self::path(shadow);
        let Some(meta) = meta_opt(&path, "inspect restore journal")? else {
            return Ok(());
        };
        if !meta.is_file() || meta.file_type().is_symlink() {
            return Err("invalid restore journal file".into());
        }
        let record = fs::read(&path).map_err(|e| format!("read restore journal: {e}"))?;
        let Some(split) = record.iter().position(|&byte| byte == b'\n') else {
            return Err("invalid restore journal checksum".into());
        };
        let (digest, rest) = record.split_at(split);
        let payload = &rest[1..];
        if digest != sha256_hex(payload).as_bytes() {
            return Err("invalid restore journal checksum".into());
        }
        let journal: Self =
            serde_json::from_slice(payload).map_err(|e| format!("invalid restore journal: {e}"))?;
        if journal.version != RESTORE_JOURNAL_VERSION || journal.project != project {
            return Err("invalid restore journal version or project".into());
        }
        verify_tree_exists(shadow, &validate_tree_oid(&journal.tree_oid)?)?;
        for rel in journal.removals.iter().chain(&journal.restores) {
            validate_rel_path(rel)?;
        }
        journal.apply(project, shadow, true)
    }

    fn apply(&self, project: &Path, shadow: &Path, recovering: bool) -> Result<(), String> {
        let keep_dirs: HashSet<&str> = self.keep_dirs.iter().map(String::as_str).collect();
        let known: HashSet<String> = self
            .removals
            .iter()
            .chain(&self.restores)
            .flat_map(|rel| {
                collect_ancestor_strings(rel)
                    .into_iter()
                    .chain([rel.clone()])
            })
            .map(|p| fs_key(&p))
            .collect();

        for rel in self.removals.iter().chain(&self.restores) {
            for (anc_rel, _) in collect_ancestors(rel) {
                let actual = EntryDigest::read(project, &anc_rel)?;
                if matches!(actual, EntryDigest::Link(_))
                    && self.before.get(&fs_key(&anc_rel)) != Some(&actual)
                {
                    return Err(format!(
                        "interrupted restore conflicts with changes at '{anc_rel}'"
                    ));
                }
            }
        }

        let mut pending_removals = Vec::new();
        for rel in &self.removals {
            let key = fs_key(rel);
            let actual = EntryDigest::read(project, rel)?;
            if actual == EntryDigest::Missing
                || (actual == EntryDigest::Dir && keep_dirs.contains(key.as_str()))
            {
                continue;
            }
            if recovering {
                if self.before.get(&key) != Some(&actual) {
                    return Err(format!(
                        "interrupted restore conflicts with changes at '{rel}'"
                    ));
                }
                if actual == EntryDigest::Dir {
                    check_dir_all_descendants_removable(
                        &project.join(validate_rel_path(rel)?),
                        rel,
                        &known,
                        true,
                    )?;
                }
            }
            pending_removals.push(rel.as_str());
        }

        let mut pending_restores = Vec::new();
        for rel in &self.restores {
            let key = fs_key(rel);
            let actual = EntryDigest::read(project, rel)?;
            if recovering {
                match &actual {
                    EntryDigest::Missing => {}
                    EntryDigest::Dir => {
                        if self.before.get(&key) != Some(&EntryDigest::Dir) {
                            return Err(format!(
                                "interrupted restore conflicts with changes at '{rel}'"
                            ));
                        }
                        check_dir_all_descendants_removable(
                            &project.join(validate_rel_path(rel)?),
                            rel,
                            &known,
                            true,
                        )?;
                    }
                    EntryDigest::File(_) | EntryDigest::Link(_) => {
                        if entry_matches_target(project, shadow, &self.tree_oid, rel, &actual)? {
                            continue;
                        }
                        if self.before.get(&key) != Some(&actual) {
                            return Err(format!(
                                "interrupted restore conflicts with changes at '{rel}'"
                            ));
                        }
                    }
                }
            }
            pending_restores.push(rel.as_str());
        }

        if recovering {
            for rel in pending_removals.iter().chain(&pending_restores) {
                if is_git_ignored(shadow, project, rel)? {
                    return Err(format!(
                        "interrupted restore refused: '{rel}' is now ignored by Git"
                    ));
                }
            }
        }

        for rel in pending_removals {
            let buf = validate_rel_path(rel)?;
            let full = project.join(&buf);
            check_ancestors_no_symlink(project, rel)?;
            #[cfg(test)]
            tests::restore_boundary("before");
            if let Some(meta) = meta_opt(&full, "inspect removal target")? {
                if is_real_dir(&meta) {
                    if !keep_dirs.contains(fs_key(rel).as_str()) {
                        remove_empty_dir_tree(&full)
                            .map_err(|e| format!("apply restore at '{rel}': {e}"))?;
                    }
                } else {
                    remove_file_clearing_readonly(&full)
                        .map_err(|e| format!("apply restore at '{rel}': {e}"))?;
                }
            }
            #[cfg(test)]
            tests::restore_boundary("after");
            for (_, anc_buf) in collect_ancestors(rel).into_iter().rev() {
                let _ = fs::remove_dir(project.join(anc_buf));
            }
        }
        if recovering {
            for rel in &self.removals {
                for (anc_rel, anc_buf) in collect_ancestors(rel).into_iter().rev() {
                    if !keep_dirs.contains(fs_key(&anc_rel).as_str()) {
                        let _ = fs::remove_dir(project.join(anc_buf));
                    }
                }
            }
        }

        if !pending_restores.is_empty() {
            let stage = fresh_stage_dir(shadow)?;
            run_git(Some(shadow), None, &["read-tree", &self.tree_oid])?;
            #[cfg(test)]
            tests::restore_boundary("staging");
            let mut stdin_bytes = Vec::new();
            for rel in &pending_restores {
                stdin_bytes.extend_from_slice(rel.as_bytes());
                stdin_bytes.push(0);
            }
            let prefix = format!("--prefix={}/", stage.0.to_string_lossy().replace('\\', "/"));
            run_git_with_stdin(
                Some(shadow),
                Some(project),
                &["checkout-index", "--force", &prefix, "--stdin", "-z"],
                Some(stdin_bytes),
            )?;
            for rel in &pending_restores {
                let buf = validate_rel_path(rel)?;
                let staged = stage.0.join(&buf);
                check_ancestors_no_symlink(project, rel)?;
                let full = project.join(&buf);
                if let Some(parent) = full.parent() {
                    fs::create_dir_all(parent)
                        .map_err(|e| format!("create restore parent dir for '{rel}': {e}"))?;
                }
                if meta_opt(&full, "inspect restore target")?.is_some_and(|m| is_real_dir(&m)) {
                    remove_empty_dir_tree(&full)
                        .map_err(|e| format!("remove directory at restore path '{rel}': {e}"))?;
                }
                #[cfg(test)]
                tests::restore_boundary("before");
                move_staged_entry(&staged, &full)
                    .map_err(|e| format!("apply restore at '{rel}': {e}"))?;
                #[cfg(test)]
                tests::restore_boundary("after");
            }
        }

        match fs::remove_file(Self::path(shadow)) {
            Ok(()) => {}
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(format!("remove restore journal: {e}")),
        }
        cleanup_stale_stage_dirs(shadow);
        Ok(())
    }
}

/// Reverts ONLY the files differing between `target_tree_oid` and the working tree, preserving
/// exact `mtime` on untouched files and running preflight collision checks before disk mutation.
pub fn revert_to_snapshot(
    project_dir: &Path,
    target_tree_oid: &str,
) -> Result<TargetedRevertOutcome, String> {
    let target_tree_oid = validate_tree_oid(target_tree_oid)?;
    let _guard = SNAPSHOT_GIT_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let (project, shadow) = ensure_shadow_git_dir(project_dir)?;
    verify_tree_exists(&shadow, &target_tree_oid)?;

    let redo_tree_oid = capture_snapshot_in(&project, &shadow)?;
    let entries = diff_trees(&shadow, &target_tree_oid, &redo_tree_oid)?;
    if entries.is_empty() {
        return Ok(TargetedRevertOutcome {
            reverted_files: Vec::new(),
            redo_tree_oid,
            target_tree_oid,
        });
    }

    let (mut ordered_files, mut removals, mut restores) =
        (Vec::with_capacity(entries.len()), Vec::new(), Vec::new());
    let (mut removals_lookup, mut restores_ancestors) = (HashSet::new(), HashSet::new());
    for (status, rel) in entries {
        let buf = validate_rel_path(&rel)?;
        let diff_status = if status.starts_with('A') {
            RestoreDiffStatus::Added
        } else if status.starts_with('M') {
            RestoreDiffStatus::Modified
        } else if status.starts_with('D') {
            RestoreDiffStatus::Deleted
        } else if status.starts_with('T') {
            RestoreDiffStatus::TypeChanged
        } else {
            return Err(format!(
                "unexpected git diff-tree status '{status}' for path '{rel}'"
            ));
        };
        let in_target_tree = !matches!(diff_status, RestoreDiffStatus::Added);
        match classify_restore_entry(diff_status, in_target_tree) {
            RestoreEntryAction::RemoveOnly => {
                removals_lookup.insert(fs_key(&rel));
                removals.push((rel.clone(), buf));
            }
            RestoreEntryAction::RestoreOverwrite => {
                for (anc, _) in collect_ancestors(&rel) {
                    restores_ancestors.insert(fs_key(&anc));
                }
                restores.push((rel.clone(), buf, false));
            }
            RestoreEntryAction::RefuseIfPresent => {
                for (anc, _) in collect_ancestors(&rel) {
                    restores_ancestors.insert(fs_key(&anc));
                }
                restores.push((rel.clone(), buf, true));
            }
        }
        ordered_files.push(rel);
    }

    if !restores.is_empty() {
        let target_entries = list_tree_entries(&shadow, &target_tree_oid)?;
        for (rel, _, _) in &restores {
            match target_entries.get(rel).map(String::as_str) {
                Some("blob") => {}
                Some(kind) => return Err(format!("preflight error: unsupported git tree entry type '{kind}' for '{rel}'")),
                None => return Err(format!("preflight error: target snapshot {target_tree_oid} missing expected leaf '{rel}'")),
            }
        }
    }

    let reverted_files = apply_restore_plan(
        &shadow,
        &project,
        RestorePlan {
            tree_oid: target_tree_oid.clone(),
            ordered_files,
            removals,
            restores,
            removals_lookup,
            restores_ancestors,
        },
    )?;
    Ok(TargetedRevertOutcome {
        reverted_files,
        redo_tree_oid,
        target_tree_oid,
    })
}

fn check_stale_redo(
    project: &Path,
    shadow: &Path,
    expected_tree_oid: &str,
    affected: &HashSet<String>,
) -> Result<(), String> {
    let expected = validate_tree_oid(expected_tree_oid)?;
    verify_tree_exists(shadow, &expected)?;
    let current = capture_snapshot_in(project, shadow)?;
    for (_, changed) in diff_trees(shadow, &expected, &current)? {
        let key = fs_key(&changed);
        if affected.iter().any(|path| paths_overlap(path, &key)) {
            return Err(format!(
                "stale redo: affected path '{changed}' changed after revert"
            ));
        }
    }
    Ok(())
}

fn redo_targeted_revert_locked(
    project: &Path,
    shadow: &Path,
    redo_tree_oid: &str,
    files: &[String],
    expected_tree_oid: Option<&str>,
) -> Result<Vec<String>, String> {
    let redo_tree_oid = validate_tree_oid(redo_tree_oid)?;
    verify_tree_exists(shadow, &redo_tree_oid)?;

    let (mut seen, mut validated) = (HashSet::new(), Vec::with_capacity(files.len()));
    for f in files {
        let buf = validate_rel_path(f)?;
        if seen.insert(fs_key(f)) {
            validated.push((f.clone(), buf));
        }
    }
    if let Some(expected) = expected_tree_oid {
        check_stale_redo(project, shadow, expected, &seen)?;
    }
    if validated.is_empty() {
        return Ok(Vec::new());
    }

    let redo_entries = list_tree_entries(shadow, &redo_tree_oid)?;
    let (mut ordered_files, mut removals, mut restores) =
        (Vec::with_capacity(validated.len()), Vec::new(), Vec::new());
    let (mut removals_lookup, mut restores_ancestors) = (HashSet::new(), HashSet::new());
    for (rel, buf) in validated {
        match redo_entries.get(&rel).map(String::as_str) {
            Some("blob") => {
                for (anc, _) in collect_ancestors(&rel) {
                    restores_ancestors.insert(fs_key(&anc));
                }
                restores.push((rel.clone(), buf, false));
            }
            Some(kind) => {
                return Err(format!(
                    "preflight error: unsupported git tree entry type '{kind}' for '{rel}'"
                ))
            }
            None => {
                removals_lookup.insert(fs_key(&rel));
                removals.push((rel.clone(), buf));
            }
        }
        ordered_files.push(rel);
    }

    apply_restore_plan(
        shadow,
        project,
        RestorePlan {
            tree_oid: redo_tree_oid,
            ordered_files,
            removals,
            restores,
            removals_lookup,
            restores_ancestors,
        },
    )
}

pub fn redo_targeted_revert_checked(
    project_dir: &Path,
    redo_tree_oid: &str,
    files: &[String],
    expected_tree_oid: Option<&str>,
) -> Result<Vec<String>, String> {
    let _guard = SNAPSHOT_GIT_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let (project, shadow) = ensure_shadow_git_dir(project_dir)?;
    redo_targeted_revert_locked(&project, &shadow, redo_tree_oid, files, expected_tree_oid)
}

pub fn redo_targeted_revert(
    project_dir: &Path,
    redo_tree_oid: &str,
    files: &[String],
) -> Result<Vec<String>, String> {
    redo_targeted_revert_checked(project_dir, redo_tree_oid, files, None)
}

pub fn normalize_prompt_preview(prompt: &str) -> String {
    prompt
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(160)
        .collect()
}

fn now_epoch_secs_string() -> String {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs().to_string())
        .unwrap_or_else(|_| "0".into())
}

fn load_checkpoint_store_unlocked(project_dir: &Path) -> Result<CheckpointStore, String> {
    let project = normalize_project_path(project_dir);
    RestoreJournal::recover(&project, &shadow_git_dir_for_project(&project))?;
    read_json_or_default(
        &checkpoints_path_for_project(project_dir),
        "checkpoints file",
    )
}

pub fn load_checkpoint_store(project_dir: &Path) -> Result<CheckpointStore, String> {
    let _guard = SNAPSHOT_GIT_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    load_checkpoint_store_unlocked(project_dir)
}

pub fn save_checkpoint_store(project_dir: &Path, store: &CheckpointStore) -> Result<(), String> {
    let _guard = SNAPSHOT_GIT_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let _ = load_checkpoint_store_unlocked(project_dir)?;
    save_checkpoint_store_unlocked(project_dir, store)
}

fn save_checkpoint_store_unlocked(
    project_dir: &Path,
    store: &CheckpointStore,
) -> Result<(), String> {
    let path = checkpoints_path_for_project(project_dir);
    let json = serde_json::to_string_pretty(store)
        .map_err(|e| format!("failed to serialize checkpoints: {e}"))?;
    let seq = CHECKPOINT_TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_extension(format!("json.tmp.{}.{seq}", std::process::id()));
    atomic_write_bytes_with_tmp(&path, &tmp, json.as_bytes(), false)
        .map_err(|e| format!("failed to write temp checkpoints file: {e}"))
}

pub fn record_turn_checkpoint(
    project_dir: &Path,
    session_id: String,
    entry_id: String,
    turn_index: Option<usize>,
    prompt_preview: String,
    tree_oid: String,
) -> Result<TurnCheckpoint, String> {
    let tree_oid = validate_tree_oid(&tree_oid)?;
    let _guard = SNAPSHOT_GIT_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let mut store = load_checkpoint_store_unlocked(project_dir)?;
    let cp = TurnCheckpoint {
        session_id,
        entry_id,
        turn_index,
        prompt_preview: normalize_prompt_preview(&prompt_preview),
        tree_oid,
        created_at: now_epoch_secs_string(),
    };
    store.checkpoints.push(cp.clone());
    save_checkpoint_store_unlocked(project_dir, &store)?;
    Ok(cp)
}

pub fn save_last_redo(
    project_dir: &Path,
    redo_tree_oid: String,
    files: Vec<String>,
    target_tree_oid: String,
    session_id: &str,
) -> Result<(), String> {
    let redo_tree_oid = validate_tree_oid(&redo_tree_oid)?;
    let target_tree_oid = Some(validate_tree_oid(&target_tree_oid)?);
    let session_id = Some(
        resolved_session_id(session_id)
            .ok_or("revert session is unresolved")?
            .to_string(),
    );
    let _guard = SNAPSHOT_GIT_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let mut store = load_checkpoint_store_unlocked(project_dir)?;
    store.last_redo = Some(LastRedoState {
        redo_tree_oid,
        files,
        target_tree_oid,
        session_id,
    });
    save_checkpoint_store_unlocked(project_dir, &store)
}

pub fn redo_last_revert(
    project_dir: &Path,
    session_id: Option<&str>,
) -> Result<Vec<String>, String> {
    let _guard = SNAPSHOT_GIT_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let mut store = load_checkpoint_store_unlocked(project_dir)?;
    let redo = store
        .last_redo
        .as_ref()
        .ok_or("No revert operation is available to redo.")?;
    let owner = redo
        .session_id
        .as_deref()
        .and_then(resolved_session_id)
        .ok_or("Redo checkpoint lacks a session identity.")?;
    let expected_tree = redo
        .target_tree_oid
        .as_deref()
        .ok_or("Redo checkpoint lacks an expected working tree.")?;
    if session_id.and_then(resolved_session_id) != Some(owner) {
        return Err(format!(
            "refusing redo: active session does not match revert owner '{owner}'"
        ));
    }
    let (project, shadow) = ensure_shadow_git_dir(project_dir)?;
    let restored = redo_targeted_revert_locked(
        &project,
        &shadow,
        &redo.redo_tree_oid,
        &redo.files,
        Some(expected_tree),
    )?;
    store.last_redo = None;
    save_checkpoint_store_unlocked(project_dir, &store)?;
    Ok(restored)
}

/// Match Pi's entry identity across the lineage. Older checkpoints stored local ordinals, so
/// their prompt previews can identify a possible missing binding but cannot select a snapshot.
pub fn find_checkpoint_with_lineage(
    store: &CheckpointStore,
    session_ids: &[String],
    entry_id: &str,
    prompt_preview: Option<&str>,
) -> Result<Option<TurnCheckpoint>, String> {
    let candidates: Vec<CheckpointCandidate<'_>> = store
        .checkpoints
        .iter()
        .map(|checkpoint| CheckpointCandidate {
            session_id: checkpoint.session_id.as_str(),
            entry_id: checkpoint.entry_id.as_str(),
            valid_tree_oid: validate_tree_oid(&checkpoint.tree_oid).is_ok(),
        })
        .collect();
    let lineage: Vec<&str> = session_ids.iter().map(String::as_str).collect();
    match select_checkpoint_index(&candidates, &lineage, entry_id) {
        CheckpointMatch::Matched(idx) => return Ok(Some(store.checkpoints[idx].clone())),
        CheckpointMatch::Ambiguous => {
            return Err("Multiple code snapshots claim this Pi entry. The project files were left unchanged.".into());
        }
        CheckpointMatch::None => {}
    }

    let checkpoints = store.checkpoints.iter().filter(|checkpoint| {
        session_ids
            .iter()
            .any(|id| id == checkpoint.session_id.trim())
            && validate_tree_oid(&checkpoint.tree_oid).is_ok()
    });
    if checkpoints.into_iter().any(|checkpoint| {
        is_legacy_checkpoint(&checkpoint.entry_id)
            && prompt_preview.is_none_or(|prompt| {
                checkpoint.prompt_preview.is_empty() || checkpoint.prompt_preview == prompt
            })
    }) {
        return Err("An older code snapshot lacks the Pi entry ID needed to restore this turn. Revert the chat without restoring project files to continue.".into());
    }
    Ok(None)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::env;

    pub(crate) static TEST_ENV_LOCK: Mutex<()> = Mutex::new(());

    pub(crate) struct TestEnv {
        pub(crate) root: PathBuf,
        pub(crate) project: PathBuf,
        prev_vh: Option<String>,
        _lock: std::sync::MutexGuard<'static, ()>,
    }

    impl TestEnv {
        pub(crate) fn new(prefix: &str, init_git: bool) -> Self {
            let lock = TEST_ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
            let root = crate::fs_util::unique_temp_dir(&format!("snap-{prefix}"));
            let (home, project) = (root.join("home"), root.join("project"));
            fs::create_dir_all(&home).unwrap();
            fs::create_dir_all(&project).unwrap();
            let prev_vh = env::var("VERITY_HOME").ok();
            env::set_var("VERITY_HOME", &home);
            if init_git {
                run_git(None, None, &["init", project.to_str().unwrap()]).unwrap();
            }
            Self {
                root,
                project,
                prev_vh,
                _lock: lock,
            }
        }
        fn path(&self, rel: &str) -> PathBuf {
            self.project.join(rel)
        }
        pub(crate) fn write(&self, rel: &str, content: &str) {
            let full = self.path(rel);
            if let Some(p) = full.parent() {
                fs::create_dir_all(p).unwrap();
            }
            fs::write(full, content).unwrap();
        }
        fn read(&self, rel: &str) -> String {
            fs::read_to_string(self.path(rel)).unwrap()
        }
        fn rm(&self, rel: &str) {
            let full = self.path(rel);
            if full.is_dir() {
                fs::remove_dir_all(full).unwrap();
            } else {
                fs::remove_file(full).unwrap();
            }
        }
        pub(crate) fn capture(&self) -> String {
            capture_snapshot(&self.project).unwrap()
        }
        fn revert(&self, oid: &str) -> Result<TargetedRevertOutcome, String> {
            revert_to_snapshot(&self.project, oid)
        }
        fn redo(&self, o: &TargetedRevertOutcome) -> Result<Vec<String>, String> {
            redo_targeted_revert(&self.project, &o.redo_tree_oid, &o.reverted_files)
        }
    }

    impl Drop for TestEnv {
        fn drop(&mut self) {
            match &self.prev_vh {
                Some(v) => env::set_var("VERITY_HOME", v),
                None => env::remove_var("VERITY_HOME"),
            }
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[derive(Debug, Deserialize, Serialize)]
    pub(crate) struct RestoreObservation(
        pub(crate) String,
        pub(crate) [String; 2],
        pub(crate) String,
        pub(crate) String,
        pub(crate) bool,
    );

    pub(crate) fn observe_restore(
        project: &Path,
        event: &str,
        session: &str,
    ) -> RestoreObservation {
        let read = |path| match fs::read_to_string(project.join(path)) {
            Ok(content) => content.trim().to_owned(),
            Err(err) if err.kind() == ErrorKind::NotFound => "Missing".into(),
            Err(err) => panic!("failed to read {path}: {err}"),
        };
        RestoreObservation(
            event.into(),
            [read("a.txt"), read("z.txt")],
            read("sibling.txt"),
            session.into(),
            load_checkpoint_store(project).unwrap().last_redo.is_some(),
        )
    }

    pub(crate) fn print_restore_trace(case: &str, steps: &[RestoreObservation]) {
        println!(
            "VERITY_RESTORE_TRACE {}",
            serde_json::to_string(&(case, steps)).unwrap()
        );
    }

    pub(crate) fn with_checkpoint_write_blocked<T>(project: &Path, run: impl FnOnce() -> T) -> T {
        let seq = CHECKPOINT_TMP_COUNTER.load(Ordering::Relaxed);
        let tmp = checkpoints_path_for_project(project)
            .with_extension(format!("json.tmp.{}.{seq}", std::process::id()));
        fs::create_dir(&tmp).unwrap();
        let result = run();
        fs::remove_dir(tmp).unwrap();
        result
    }

    static RESTORE_CRASH: Mutex<Option<(&str, usize)>> = Mutex::new(None);

    pub(super) fn restore_boundary(boundary: &str) {
        if let Some((phase, remaining)) = RESTORE_CRASH.lock().unwrap().as_mut() {
            if *phase == boundary {
                if *remaining == 0 {
                    std::process::exit(86);
                }
                *remaining -= 1;
            }
        }
    }

    #[test]
    fn restore_child_process() {
        let Some(project) = env::var_os("VERITY_TEST_RESTORE_PROJECT") else {
            return;
        };
        let project = Path::new(&project);
        let phase = match env::var("VERITY_TEST_RESTORE_PHASE").unwrap().as_str() {
            "prepared" => "prepared",
            "staging" => "staging",
            "before" => "before",
            "after" => "after",
            phase => panic!("unknown restore boundary {phase}"),
        };
        let count = env::var("VERITY_TEST_RESTORE_COUNT")
            .unwrap()
            .parse()
            .unwrap();
        *RESTORE_CRASH.lock().unwrap() = Some((phase, count));
        match env::var("VERITY_TEST_RESTORE_OPERATION").unwrap().as_str() {
            "revert" => {
                revert_to_snapshot(project, &env::var("VERITY_TEST_RESTORE_TREE").unwrap())
                    .unwrap();
            }
            "redo" => {
                redo_last_revert(project, Some("Child")).unwrap();
            }
            "reopen" => {
                load_checkpoint_store(project).unwrap();
            }
            other => panic!("unknown restore operation {other}"),
        }
    }

    pub(crate) fn interrupt_restore(
        env: &TestEnv,
        operation: &str,
        tree: &str,
        phase: &str,
        count: usize,
    ) {
        let child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "snapshots::tests::restore_child_process"])
            .env("VERITY_TEST_RESTORE_PROJECT", &env.project)
            .env("VERITY_TEST_RESTORE_OPERATION", operation)
            .env("VERITY_TEST_RESTORE_TREE", tree)
            .env("VERITY_TEST_RESTORE_PHASE", phase)
            .env("VERITY_TEST_RESTORE_COUNT", count.to_string())
            .output()
            .unwrap();
        assert_eq!(
            child.status.code(),
            Some(86),
            "{operation}/{phase}/{count}: {}{}",
            String::from_utf8_lossy(&child.stdout),
            String::from_utf8_lossy(&child.stderr),
        );
    }

    #[test]
    fn restore_replaces_and_removes_readonly_files() {
        for remove in [false, true] {
            let env = TestEnv::new("restore-readonly", false);
            if !remove {
                env.write("a.txt", "checkpoint");
            }
            let checkpoint = env.capture();
            env.write("a.txt", "before");
            let file = env.path("a.txt");
            let mut perms = fs::metadata(&file).unwrap().permissions();
            perms.set_readonly(true);
            fs::set_permissions(&file, perms).unwrap();

            env.revert(&checkpoint).unwrap();
            if remove {
                assert!(!file.exists());
            } else {
                assert_eq!(env.read("a.txt"), "checkpoint");
            }
        }
    }

    #[test]
    fn restore_and_redo_recover_at_every_project_mutation() {
        let env = TestEnv::new("restore-crash-boundaries", false);
        env.write(".gitignore", "*.ignored\n");
        env.write("a.txt", "old a");
        env.write("z.txt", "old z");
        env.write("shape", "old shape");
        env.write("shared/untouched", "untouched");
        env.write("shared/local.ignored", "local");
        let checkpoint = env.capture();
        let untouched_mtime = fs::metadata(env.path("shared/untouched"))
            .unwrap()
            .modified()
            .unwrap();
        env.rm("shape");
        env.write("a.txt", "new a");
        env.write("z.txt", "new z");
        env.write("shape/a/leaf", "new shape");
        env.write("shared/removed", "new sibling");
        let before = env.capture();
        let files = vec![
            "a.txt".into(),
            "shape".into(),
            "shape/a/leaf".into(),
            "shared/removed".into(),
            "z.txt".into(),
        ];

        for (phase, count) in [("prepared", 0)]
            .into_iter()
            .chain((0..5).flat_map(|count| [("before", count), ("after", count)]))
        {
            interrupt_restore(&env, "revert", &checkpoint, phase, count);
            assert!(load_checkpoint_store(&env.project)
                .unwrap()
                .last_redo
                .is_none());
            assert_eq!(env.capture(), checkpoint);
            save_last_redo(
                &env.project,
                before.clone(),
                files.clone(),
                checkpoint.clone(),
                "Child",
            )
            .unwrap();

            let (redo_phase, redo_count) = if phase == "prepared" {
                ("before", 0)
            } else {
                (phase, count)
            };
            interrupt_restore(&env, "redo", "", redo_phase, redo_count);
            assert_eq!(env.capture(), before);
            assert!(redo_last_revert(&env.project, Some("Child"))
                .unwrap_err()
                .contains("stale redo"));
            assert_eq!(env.read("shared/local.ignored"), "local");
            assert_eq!(
                fs::metadata(env.path("shared/untouched"))
                    .unwrap()
                    .modified()
                    .unwrap(),
                untouched_mtime
            );

            let mut store = load_checkpoint_store(&env.project).unwrap();
            store.last_redo = None;
            save_checkpoint_store(&env.project, &store).unwrap();
        }
    }

    #[test]
    fn recovery_refuses_edits_and_corrupt_journals_without_more_writes() {
        let env = TestEnv::new("restore-crash-conflict", false);
        env.write(".gitignore", "*.ignored\n");
        env.write("a.txt", "old a");
        env.write("shape", "old shape");
        env.write("z.txt", "old z");
        let checkpoint = env.capture();
        env.rm("shape");
        env.write("shape/leaf", "new shape");
        env.write("a.txt", "new a");
        env.write("z.txt", "new z");

        interrupt_restore(&env, "revert", &checkpoint, "after", 0);
        env.write("shape/local.ignored", "new ignored");
        assert!(load_checkpoint_store(&env.project)
            .unwrap_err()
            .contains("ignored or unrelated"));
        assert_eq!(env.read("shape/local.ignored"), "new ignored");
        assert_eq!(env.read("a.txt"), "new a");
        env.rm("shape/local.ignored");

        env.write(".gitignore", "*.ignored\nz.txt\n");
        assert!(load_checkpoint_store(&env.project)
            .unwrap_err()
            .contains("is now ignored by Git"));
        assert_eq!(env.read("a.txt"), "new a");
        assert_eq!(env.read("z.txt"), "new z");
        env.write(".gitignore", "*.ignored\n");

        env.write("z.txt", "user edit");
        assert!(env
            .revert(&checkpoint)
            .unwrap_err()
            .contains("conflicts with changes at 'z.txt'"));
        assert_eq!(env.read("a.txt"), "new a");
        assert_eq!(env.read("z.txt"), "user edit");

        let journal = RestoreJournal::path(&shadow_git_dir_for_project(&env.project));
        let mut corrupt = fs::read(&journal).unwrap();
        corrupt.pop();
        corrupt.push(b' ');
        fs::write(&journal, &corrupt).unwrap();
        assert!(capture_snapshot(&env.project)
            .unwrap_err()
            .contains("invalid restore journal checksum"));
        assert_eq!(fs::read(&journal).unwrap(), corrupt);
        assert_eq!(env.read("a.txt"), "new a");
        assert_eq!(env.read("z.txt"), "user edit");

        // Escape hatch clears the corrupt journal cleanly and is idempotent.
        assert!(discard_interrupted_restore(&env.project).unwrap());
        assert!(!discard_interrupted_restore(&env.project).unwrap());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            env.write("script.sh", "#!/bin/sh\n");
            fs::set_permissions(env.path("script.sh"), fs::Permissions::from_mode(0o740)).unwrap();
            let mode_cp = env.capture();
            fs::set_permissions(env.path("script.sh"), fs::Permissions::from_mode(0o641)).unwrap();
            interrupt_restore(&env, "revert", &mode_cp, "before", 0);
            load_checkpoint_store(&env.project).unwrap();
            assert_ne!(
                fs::metadata(env.path("script.sh"))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o100,
                0
            );
        }
        assert!(!journal.exists());
    }

    #[test]
    fn recovery_succeeds_after_crash_during_staging_with_fresh_stage_dir() {
        let env = TestEnv::new("restore-crash-staging", false);
        env.write("a.txt", "old a");
        env.write("z.txt", "old z");
        let checkpoint = env.capture();
        env.write("a.txt", "new a");
        env.write("z.txt", "new z");
        interrupt_restore(&env, "revert", &checkpoint, "staging", 0);

        // No temporary staging files or markers should ever be created in the working tree.
        for entry in fs::read_dir(&env.project).unwrap() {
            let name = entry.unwrap().file_name().to_string_lossy().into_owned();
            assert!(!name.starts_with(".verity-restore-"), "unexpected {name}");
        }

        // Recovery uses a fresh staging directory and converges cleanly.
        load_checkpoint_store(&env.project).unwrap();
        assert_eq!([env.read("a.txt"), env.read("z.txt")], ["old a", "old z"]);
    }

    #[test]
    fn recovery_preserves_a_new_ignored_sibling_during_optional_prune() {
        let env = TestEnv::new("restore-crash-sibling", false);
        env.write(".gitignore", "*.ignored\n");
        env.write("z.txt", "old");
        let checkpoint = env.capture();
        env.write("shared/removed.txt", "new");
        env.write("z.txt", "new");
        interrupt_restore(&env, "revert", &checkpoint, "before", 1);
        env.write("shared/local.ignored", "created while stopped");

        assert_eq!(env.capture(), checkpoint);
        assert_eq!(env.read("shared/local.ignored"), "created while stopped");
    }

    #[test]
    fn recovery_refuses_an_edit_to_the_already_written_file() {
        let env = TestEnv::new("restore-crash-written-edit", false);
        env.write("a.txt", "old a");
        env.write("z.txt", "old z");
        let checkpoint = env.capture();
        env.write("a.txt", "new a");
        env.write("z.txt", "new z");
        interrupt_restore(&env, "revert", &checkpoint, "after", 0);
        env.write("a.txt", "user edit");

        assert!(load_checkpoint_store(&env.project)
            .unwrap_err()
            .contains("conflicts with changes at 'a.txt'"));
        assert_eq!(env.read("a.txt"), "user edit");
        assert_eq!(env.read("z.txt"), "new z");
    }

    #[cfg(unix)]
    #[test]
    fn recovery_refuses_an_ancestor_replaced_by_a_symlink() {
        let env = TestEnv::new("restore-crash-symlink", false);
        env.write("a.txt", "old a");
        env.write("shape/leaf", "old leaf");
        let checkpoint = env.capture();
        env.write("a.txt", "new a");
        env.write("shape/leaf", "new leaf");
        interrupt_restore(&env, "revert", &checkpoint, "after", 0);

        let outside = env.root.join("outside");
        fs::rename(env.path("shape"), &outside).unwrap();
        std::os::unix::fs::symlink(&outside, env.path("shape")).unwrap();
        assert!(load_checkpoint_store(&env.project)
            .unwrap_err()
            .contains("conflicts with changes at 'shape'"));
        assert_eq!(
            fs::read_to_string(outside.join("leaf")).unwrap(),
            "new leaf"
        );
    }

    #[test]
    fn restore_model_snapshot_boundaries() {
        let env = TestEnv::new("restore-model-files", true);
        env.write("a.txt", "Checkpoint\n");
        env.write("z.txt", "Checkpoint\n");
        env.write("sibling.txt", "Before\n");
        env.write(".gitattributes", "z.txt filter=verity-test\n");
        let target = env.capture();
        env.write("a.txt", "Before\n");
        env.write("z.txt", "Before\n");

        env.write(".gitignore", "z.txt\n");
        let refusal = env.revert(&target).unwrap_err();
        assert!(refusal.contains("preflight collision"), "{refusal}");
        assert_eq!(env.read("a.txt"), "Before\n");
        assert_eq!(env.read("z.txt"), "Before\n");
        print_restore_trace(
            "preflight",
            &[observe_restore(&env.project, "PreflightRefused", "Parent")],
        );
        env.rm(".gitignore");

        let shadow = shadow_git_dir_for_project(&env.project);
        for (key, value) in [
            ("filter.verity-test.clean", "cat"),
            ("filter.verity-test.smudge", "exit 1"),
            ("filter.verity-test.required", "true"),
        ] {
            run_git(Some(&shadow), Some(&env.project), &["config", key, value]).unwrap();
        }
        let failure = env.revert(&target).unwrap_err();
        assert!(failure.contains("smudge filter"), "{failure}");
        assert_eq!(env.read("a.txt"), "Checkpoint\n");
        assert_eq!(env.read("z.txt"), "Before\n");
        assert!(load_checkpoint_store(&env.project)
            .unwrap_err()
            .contains("smudge filter"));
        let persisted: CheckpointStore = read_json_or_default(
            &checkpoints_path_for_project(&env.project),
            "checkpoints file",
        )
        .unwrap();
        print_restore_trace(
            "partial_apply",
            &[RestoreObservation(
                "ApplyFailed".into(),
                [
                    env.read("a.txt").trim().into(),
                    env.read("z.txt").trim().into(),
                ],
                env.read("sibling.txt").trim().into(),
                "Parent".into(),
                persisted.last_redo.is_some(),
            )],
        );
        run_git(
            Some(&shadow),
            Some(&env.project),
            &["config", "filter.verity-test.smudge", "cat"],
        )
        .unwrap();
        load_checkpoint_store(&env.project).unwrap();
        assert_eq!(env.read("z.txt"), "Checkpoint\n");
    }

    #[test]
    fn snapshots_belong_to_the_canonical_project() {
        let env = TestEnv::new("project-isolation", false);
        let sibling = env.root.join("sibling");
        fs::create_dir(&sibling).unwrap();
        fs::write(sibling.join("notes.txt"), "other project").unwrap();
        env.write("notes.txt", "original");
        let tree = env.capture();
        assert_eq!(capture_snapshot(&env.project.join(".")).unwrap(), tree);
        capture_snapshot(&sibling).unwrap();

        assert!(revert_to_snapshot(&sibling, &tree).is_err());
        assert_eq!(
            fs::read_to_string(sibling.join("notes.txt")).unwrap(),
            "other project"
        );

        env.write("notes.txt", "changed");
        revert_to_snapshot(&env.project.join("."), &tree).unwrap();
        assert_eq!(env.read("notes.txt"), "original");
    }

    #[test]
    fn targeted_revert_restores_modified_deletes_new_and_preserves_untouched_mtime() {
        let env = TestEnv::new("revert", false);
        env.write("untouched.txt", "never changed\n");
        env.write("src/app.rs", "fn main() { println!(\"v1\"); }\n");
        env.write("keep_me.txt", "important data\n");
        let mtime_before = fs::metadata(env.path("untouched.txt"))
            .unwrap()
            .modified()
            .unwrap();

        let snap1 = env.capture();
        assert_eq!(snap1.len(), 40);
        thread::sleep(Duration::from_millis(30));

        env.write("src/app.rs", "fn main() { println!(\"v2-broken\"); }\n");
        env.rm("keep_me.txt");
        env.write("generated/extra.txt", "unwanted file\n");

        let outcome = env.revert(&snap1).unwrap();
        assert_eq!(outcome.target_tree_oid, snap1);
        assert_ne!(outcome.redo_tree_oid, snap1);
        assert!(outcome.reverted_files.contains(&"src/app.rs".into()));
        assert!(outcome.reverted_files.contains(&"keep_me.txt".into()));
        assert!(outcome
            .reverted_files
            .contains(&"generated/extra.txt".into()));
        assert!(!outcome.reverted_files.contains(&"untouched.txt".into()));

        assert_eq!(env.read("src/app.rs"), "fn main() { println!(\"v1\"); }\n");
        assert_eq!(env.read("keep_me.txt"), "important data\n");
        assert!(!env.path("generated").exists());
        assert_eq!(
            mtime_before,
            fs::metadata(env.path("untouched.txt"))
                .unwrap()
                .modified()
                .unwrap()
        );

        thread::sleep(Duration::from_millis(30));
        assert_eq!(
            env.redo(&outcome).unwrap().len(),
            outcome.reverted_files.len()
        );
        assert_eq!(
            env.read("src/app.rs"),
            "fn main() { println!(\"v2-broken\"); }\n"
        );
        assert!(!env.path("keep_me.txt").exists());
        assert_eq!(env.read("generated/extra.txt"), "unwanted file\n");
        assert_eq!(
            mtime_before,
            fs::metadata(env.path("untouched.txt"))
                .unwrap()
                .modified()
                .unwrap()
        );
    }

    #[test]
    fn non_git_directory_works_via_shadow_gitdir_without_creating_project_dot_git() {
        let env = TestEnv::new("nongit", false);
        env.write("notes.md", "version 1\n");
        let oid = env.capture();
        assert_eq!(oid.len(), 40);
        assert!(!env.path(".git").exists());
        assert!(shadow_git_dir_for_project(&env.project)
            .join("HEAD")
            .exists());

        env.write("notes.md", "version 2\n");
        assert_eq!(
            env.revert(&oid).unwrap().reverted_files,
            vec!["notes.md".to_string()]
        );
        assert_eq!(env.read("notes.md"), "version 1\n");
        assert!(!env.path(".git").exists());
    }

    #[test]
    fn empty_diff_revert_touches_zero_files() {
        let env = TestEnv::new("noop", false);
        env.write("a.txt", "same\n");
        let mtime_before = fs::metadata(env.path("a.txt")).unwrap().modified().unwrap();
        let oid = env.capture();
        thread::sleep(Duration::from_millis(25));
        assert!(env.revert(&oid).unwrap().reverted_files.is_empty());
        assert_eq!(
            mtime_before,
            fs::metadata(env.path("a.txt")).unwrap().modified().unwrap()
        );
    }

    #[test]
    fn revert_and_redo_preserve_sibling_ignored_file_inside_shared_directory() {
        let env = TestEnv::new("sib-ign", true);
        env.write(".gitignore", "*.ignored\n");
        env.write("shape/keep.txt", "v1");
        env.write("shape/local.ignored", "stay safe");
        fs::create_dir(env.path("shape/local-empty")).unwrap();
        let snap1 = env.capture();

        env.write("shape/keep.txt", "v2");
        env.write("shape/added.txt", "extra");
        let outcome = env.revert(&snap1).unwrap();
        assert_eq!(env.read("shape/keep.txt"), "v1");
        assert!(!env.path("shape/added.txt").exists());
        assert_eq!(env.read("shape/local.ignored"), "stay safe");
        assert!(env.path("shape/local-empty").is_dir());

        env.redo(&outcome).unwrap();
        assert_eq!(env.read("shape/keep.txt"), "v2");
        assert_eq!(env.read("shape/added.txt"), "extra");
        assert_eq!(env.read("shape/local.ignored"), "stay safe");
        assert!(env.path("shape/local-empty").is_dir());
    }

    #[test]
    fn revert_fails_safely_when_ignored_file_blocks_ancestor_or_exact_path() {
        let env = TestEnv::new("rev-anc-ign", true);
        env.write("aaa.txt", "before");
        env.write("shape/visible.txt", "v1");
        let snap1 = env.capture();
        env.rm("shape");
        let _snap2 = env.capture();
        env.write(".gitignore", "shape\n");
        env.write("aaa.txt", "after");
        env.write("shape", "ignored file blocking dir");
        assert!(env
            .revert(&snap1)
            .unwrap_err()
            .contains("preflight collision"));
        assert_eq!(env.read("aaa.txt"), "after");
        assert_eq!(env.read("shape"), "ignored file blocking dir");
        drop(env);

        let env2 = TestEnv::new("rev-exact-ign", true);
        env2.write("aaa.txt", "before");
        env2.write("secret.env", "tracked-v1");
        let s1 = env2.capture();
        env2.rm("secret.env");
        let _s2 = env2.capture();
        env2.write(".gitignore", "secret.env\n");
        env2.write("aaa.txt", "after");
        env2.write("secret.env", "local-secret-do-not-overwrite");
        assert!(env2
            .revert(&s1)
            .unwrap_err()
            .contains("preflight collision"));
        assert_eq!(env2.read("aaa.txt"), "after");
        assert_eq!(env2.read("secret.env"), "local-secret-do-not-overwrite");
        drop(env2);

        // Previously indexed file added to .gitignore and edited in place.
        let env3 = TestEnv::new("rev-reign", true);
        env3.write("aaa.txt", "before");
        env3.write("secret.env", "tracked-v1");
        let s3 = env3.capture();
        env3.write(".gitignore", "secret.env\n");
        env3.write("aaa.txt", "after");
        env3.write("secret.env", "local-secret-edited");
        assert!(env3
            .revert(&s3)
            .unwrap_err()
            .contains("preflight collision"));
        assert_eq!(env3.read("aaa.txt"), "after");
        assert_eq!(env3.read("secret.env"), "local-secret-edited");
    }

    #[test]
    fn revert_fails_safely_without_losing_nested_ignored_file_when_reverting_dir_to_file() {
        let env = TestEnv::new("rev-nested-ign", true);
        env.write(".gitignore", "*.ignored\n");
        env.write("aaa.txt", "before");
        env.write("shape", "original file");
        let snap1 = env.capture();

        env.write("aaa.txt", "after");
        env.rm("shape");
        env.write("shape/visible.txt", "current file");
        env.write("shape/local.ignored", "keep local ignored");
        env.write("shape/nested/deep.ignored", "keep deep ignored");

        assert!(env
            .revert(&snap1)
            .unwrap_err()
            .contains("preflight collision"));
        assert_eq!(env.read("aaa.txt"), "after");
        assert!(env.path("shape").is_dir());
        assert_eq!(env.read("shape/visible.txt"), "current file");
        assert_eq!(env.read("shape/local.ignored"), "keep local ignored");
        assert_eq!(env.read("shape/nested/deep.ignored"), "keep deep ignored");
    }

    #[test]
    fn revert_and_redo_succeed_for_dir_to_file_transition_without_ignored_files() {
        let env = TestEnv::new("shape-ok", true);
        env.write("aaa.txt", "before");
        env.write("shape", "original file");
        let snap1 = env.capture();
        env.write("aaa.txt", "after");
        env.rm("shape");
        env.write("shape/visible.txt", "dir file");

        let outcome = env.revert(&snap1).unwrap();
        assert_eq!(env.read("aaa.txt"), "before");
        assert_eq!(env.read("shape"), "original file");

        env.redo(&outcome).unwrap();
        assert_eq!(env.read("aaa.txt"), "after");
        assert_eq!(env.read("shape/visible.txt"), "dir file");
    }

    #[test]
    fn redo_fails_safely_without_losing_ignored_or_unrelated_files_on_collision() {
        let env = TestEnv::new("redo-coll", true);
        env.write(".gitignore", "*.ignored\n");
        env.write("aaa.txt", "before");
        env.write("shape/visible.txt", "original dir file");
        let snap1 = env.capture();
        env.write("aaa.txt", "after");
        env.rm("shape");
        env.write("shape", "current file");

        let outcome = env.revert(&snap1).unwrap();
        env.write("shape/local.ignored", "keep ignored");
        env.write("shape/unrelated.txt", "keep unrelated");

        assert!(env
            .redo(&outcome)
            .unwrap_err()
            .contains("preflight collision"));
        assert_eq!(env.read("aaa.txt"), "before");
        assert_eq!(env.read("shape/visible.txt"), "original dir file");
        assert_eq!(env.read("shape/local.ignored"), "keep ignored");
        assert_eq!(env.read("shape/unrelated.txt"), "keep unrelated");
    }

    #[test]
    fn redo_fails_safely_without_deleting_ignored_file_at_removal_path() {
        let env = TestEnv::new("redo-ign-rm", true);
        env.write("aaa.txt", "before");
        env.write("temp.dat", "tracked-v1");
        let snap1 = env.capture();
        env.write("aaa.txt", "after");
        env.rm("temp.dat");

        let outcome = env.revert(&snap1).unwrap();
        env.write(".gitignore", "temp.dat\n");
        env.write("temp.dat", "local-ignored-keep");

        assert!(env
            .redo(&outcome)
            .unwrap_err()
            .contains("preflight collision"));
        assert_eq!(env.read("aaa.txt"), "before");
        assert_eq!(env.read("temp.dat"), "local-ignored-keep");
    }

    #[test]
    fn redo_last_revert_enforces_session_ownership_and_refuses_stale_affected_paths() {
        let env = TestEnv::new("redo-stale", false);
        env.write("affected.txt", "v1");
        env.write("unrelated.txt", "u1");
        let snap1 = env.capture();
        env.write("affected.txt", "v2");
        let outcome = env.revert(&snap1).unwrap();
        save_last_redo(
            &env.project,
            outcome.redo_tree_oid.clone(),
            outcome.reverted_files.clone(),
            outcome.target_tree_oid.clone(),
            "sess-a",
        )
        .unwrap();

        for caller in [None, Some(""), Some("default-session"), Some("sess-b")] {
            assert!(redo_last_revert(&env.project, caller)
                .unwrap_err()
                .contains("refusing redo"));
        }

        env.write("affected.txt", "v3-later");
        assert!(redo_last_revert(&env.project, Some("sess-a"))
            .unwrap_err()
            .contains("stale redo"));
        assert_eq!(env.read("affected.txt"), "v3-later");
        assert!(load_checkpoint_store(&env.project)
            .unwrap()
            .last_redo
            .is_some());

        env.write("affected.txt", "v1");
        env.write("unrelated.txt", "u2-unrelated");
        assert_eq!(
            redo_last_revert(&env.project, Some("sess-a")).unwrap(),
            vec!["affected.txt".to_string()]
        );
        assert_eq!(env.read("affected.txt"), "v2");
        assert_eq!(env.read("unrelated.txt"), "u2-unrelated");
        assert!(load_checkpoint_store(&env.project)
            .unwrap()
            .last_redo
            .is_none());
    }

    #[test]
    fn revert_refuses_a_directory_to_file_transition_with_an_empty_subdirectory() {
        let env = TestEnv::new("shape-empty-sub", true);
        env.write("aaa.txt", "before");
        env.write("shape", "original file");
        let snap1 = env.capture();

        env.write("aaa.txt", "after");
        env.rm("shape");
        env.write("shape/visible.txt", "dir file");
        fs::create_dir_all(env.path("shape/empty_sub")).unwrap();

        assert!(env.revert(&snap1).unwrap_err().contains("empty directory"));
        assert_eq!(env.read("aaa.txt"), "after");
        assert_eq!(env.read("shape/visible.txt"), "dir file");
        assert!(env.path("shape/empty_sub").is_dir());
    }

    #[test]
    fn redo_refuses_a_directory_to_file_transition_with_an_empty_subdirectory() {
        let env = TestEnv::new("redo-shape-empty-sub", false);
        env.write("aaa.txt", "before");
        env.write("shape/visible.txt", "dir file");
        let snap1 = env.capture();
        env.write("aaa.txt", "after");
        env.rm("shape");
        env.write("shape", "replacement file");
        let outcome = env.revert(&snap1).unwrap();
        save_last_redo(
            &env.project,
            outcome.redo_tree_oid,
            outcome.reverted_files,
            outcome.target_tree_oid,
            "session-a",
        )
        .unwrap();
        fs::create_dir_all(env.path("shape/nested/empty_sub")).unwrap();

        assert!(redo_last_revert(&env.project, Some("session-a"))
            .unwrap_err()
            .contains("empty directory"));
        assert_eq!(env.read("aaa.txt"), "before");
        assert_eq!(env.read("shape/visible.txt"), "dir file");
        assert!(env.path("shape/nested/empty_sub").is_dir());
        fs::remove_dir(env.path("shape/nested/empty_sub")).unwrap();
        fs::remove_dir(env.path("shape/nested")).unwrap();
        redo_last_revert(&env.project, Some("session-a")).unwrap();
        assert_eq!(env.read("aaa.txt"), "after");
        assert_eq!(env.read("shape"), "replacement file");
    }

    #[test]
    fn clean_git_command_disables_terminal_prompts() {
        let cmd = clean_git_command();
        assert!(cmd
            .get_envs()
            .any(|(k, v)| k == "GIT_TERMINAL_PROMPT" && v == Some(std::ffi::OsStr::new("0"))));
    }

    #[test]
    fn revert_with_code_rejects_malformed_checkpoints_and_accepts_missing_checkpoints() {
        use crate::pi_ipc::PiAppState;
        use crate::pi_session::{EventSink, PiSessionConfig};
        use std::sync::Arc;

        let env = TestEnv::new("revert-checkpoints", false);
        let path = checkpoints_path_for_project(&env.project);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let corrupt = b"{malformed checkpoints";
        fs::write(&path, corrupt).unwrap();

        let script = r#"
const replies = {
  get_state: { id: "original-chat" },
  get_fork_messages: { messages: [{ entryId: "u-1", role: "user", preview: "Hello" }] },
  fork: { id: "forked-chat", messages: [] },
};
require("node:readline").createInterface({ input: process.stdin }).on("line", (line) => {
  const { id, type } = JSON.parse(line);
  console.log(JSON.stringify({ id, type: "response", command: type, success: true, data: replies[type] }));
});
"#;
        let state = PiAppState::with_config(
            env.project.clone(),
            env.root.join("providers.json"),
            PiSessionConfig {
                program: "node".into(),
                args: vec!["-e".into(), script.into()],
                cwd: env.project.clone(),
                env: Vec::new(),
                command_timeout: Duration::from_secs(5),
                no_session: false,
            },
        );
        let sink: EventSink = Arc::new(|_| {});
        let revert =
            || state.revert_turn_with_sink(Arc::clone(&sink), "u-1".into(), true, None, None);

        let error = revert().unwrap_err();
        assert!(
            error.contains("failed to parse checkpoints file"),
            "{error}"
        );
        assert_eq!(fs::read(&path).unwrap(), corrupt);

        fs::remove_file(&path).unwrap();
        let result = revert().unwrap();
        assert_eq!(result.session.id, "forked-chat");
        assert!(!result.code_reverted);
        assert_eq!(
            result.code_revert_note.as_deref(),
            Some("No code snapshot was recorded for this turn.")
        );
        state.shutdown();
    }

    #[test]
    fn mutating_checkpoint_ops_propagate_corrupt_store_without_overwriting() {
        let env = TestEnv::new("corrupt-store", false);
        env.write("a.txt", "v1");
        let oid = env.capture();
        let cp_path = checkpoints_path_for_project(&env.project);
        fs::create_dir_all(cp_path.parent().unwrap()).unwrap();
        fs::write(&cp_path, "{not valid json").unwrap();

        assert!(save_checkpoint_store(&env.project, &CheckpointStore::default()).is_err());
        assert!(record_turn_checkpoint(
            &env.project,
            "sess-1".into(),
            "e-1".into(),
            Some(0),
            "prompt".into(),
            oid.clone(),
        )
        .is_err());
        assert!(save_last_redo(&env.project, oid.clone(), vec![], oid, "sess-1").is_err());
        assert!(redo_last_revert(&env.project, Some("sess-1")).is_err());
        assert_eq!(fs::read_to_string(&cp_path).unwrap(), "{not valid json");
    }

    #[test]
    fn empty_files_redo_still_verifies_tree_oid_exists() {
        let env = TestEnv::new("empty-redo-check", false);
        env.write("a.txt", "v1");
        let _ = env.capture();
        let missing_oid = "a".repeat(40);
        assert!(redo_targeted_revert_checked(&env.project, &missing_oid, &[], None).is_err());
    }
}
