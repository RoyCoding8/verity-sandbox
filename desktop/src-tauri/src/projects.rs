pub use crate::fs_util::default_verity_home;
use crate::fs_util::{
    atomic_write_bytes, read_json_or_default, read_json_or_default_typed, JsonReadError,
};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::env;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};
use verity_core::json::{parse_json, JsonValue};

static PROJECTS_WRITE_LOCK: Mutex<()> = Mutex::new(());
static SESSION_META_WRITE_LOCK: Mutex<()> = Mutex::new(());
static DEGRADED_PROJECT_STORES: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PiProject {
    pub id: String,
    pub name: String,
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PiSessionSummary {
    pub id: String,
    pub project_id: String,
    pub name: String,
    pub path: String,
    pub updated_at: String,
    pub message_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_session_id: Option<String>,
    #[serde(default)]
    pub archived: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionMetaStore {
    #[serde(default)]
    pub archived_session_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectRegistry {
    #[serde(default)]
    pub projects: Vec<PiProject>,
    #[serde(default)]
    pub active_project_path: Option<String>,
}

fn non_empty_env(var: &str) -> Option<String> {
    env::var(var)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn store_keys(path: &Path) -> Vec<PathBuf> {
    let raw_abs = if path.is_relative() {
        env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    } else {
        path.to_path_buf()
    };
    let mut keys = vec![raw_abs.clone()];
    if let (Some(parent), Some(name)) = (
        raw_abs.parent().filter(|p| !p.as_os_str().is_empty()),
        raw_abs.file_name(),
    ) {
        if let Ok(canon_parent) = fs::canonicalize(parent) {
            let joined = canon_parent.join(name);
            if !keys.contains(&joined) {
                keys.push(joined);
            }
        }
    }
    if let Ok(canon) = fs::canonicalize(&raw_abs) {
        if !keys.contains(&canon) {
            keys.push(canon);
        }
    }
    keys
}

fn degraded_stores() -> &'static Mutex<HashSet<PathBuf>> {
    DEGRADED_PROJECT_STORES.get_or_init(|| Mutex::new(HashSet::new()))
}

fn set_store_degraded(store_path: &Path, degraded: bool) {
    let mut set = degraded_stores().lock().unwrap_or_else(|p| p.into_inner());
    for key in store_keys(store_path) {
        if degraded {
            set.insert(key);
        } else {
            set.remove(&key);
        }
    }
}

fn is_store_degraded(store_path: &Path) -> bool {
    let set = degraded_stores().lock().unwrap_or_else(|p| p.into_inner());
    store_keys(store_path).iter().any(|k| set.contains(k))
}

/// Default path for the persistent project registry (`~/.verity/projects.json` or `$VERITY_HOME/projects.json`).
pub fn default_projects_store_path() -> PathBuf {
    default_verity_home().join("projects.json")
}

/// Default path for persistent session archive metadata (`~/.verity/session-meta.json` or `$VERITY_HOME/session-meta.json`).
pub fn default_session_meta_path() -> PathBuf {
    default_verity_home().join("session-meta.json")
}

/// Loads archived session IDs from an explicit `session-meta.json` path.
pub fn load_archived_session_ids_from(meta_path: &Path) -> HashSet<String> {
    try_load_archived_session_ids_from(meta_path).unwrap_or_else(|err| {
        eprintln!("{err}");
        HashSet::new()
    })
}

pub(crate) fn try_load_archived_session_ids_from(
    meta_path: &Path,
) -> Result<HashSet<String>, String> {
    let _guard = SESSION_META_WRITE_LOCK
        .lock()
        .expect("session meta write lock poisoned");
    load_archived_session_ids_unlocked(meta_path)
}

fn load_archived_session_ids_unlocked(meta_path: &Path) -> Result<HashSet<String>, String> {
    let store: SessionMetaStore = match read_json_or_default_typed(meta_path) {
        Ok(store) => store,
        Err(err @ JsonReadError::Io(_)) => return Err(err.format(meta_path, "session meta")),
        Err(err @ JsonReadError::Parse(_)) => {
            let error = err.format(meta_path, "session meta");
            let backup = quarantine_store(meta_path)
                .map_err(|err| format!("{error}. Could not preserve session meta: {err}"))?;
            eprintln!(
                "Warning: {error}. Preserved session meta at {}.",
                backup.display()
            );
            return Ok(HashSet::new());
        }
    };
    Ok(store
        .archived_session_ids
        .into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect())
}

/// Atomically updates the archived flag for `session_id` at an explicit `session-meta.json` path.
pub fn set_session_archived_at(
    meta_path: &Path,
    session_id: &str,
    archived: bool,
) -> Result<HashSet<String>, String> {
    let sid = session_id.trim();
    if sid.is_empty() {
        return Err("sessionId must not be empty".to_string());
    }
    let _guard = SESSION_META_WRITE_LOCK
        .lock()
        .expect("session meta write lock poisoned");

    let mut set = load_archived_session_ids_unlocked(meta_path)?;
    if archived {
        set.insert(sid.to_string());
    } else {
        set.remove(sid);
    }

    let mut sorted: Vec<String> = set.iter().cloned().collect();
    sorted.sort();
    let store = SessionMetaStore {
        archived_session_ids: sorted,
    };

    let json = serde_json::to_string_pretty(&store)
        .map_err(|e| format!("failed to serialize session meta: {}", e))?;
    atomic_write_bytes(meta_path, json.as_bytes(), false)
        .map_err(|e| format!("failed to persist session meta: {}", e))?;
    Ok(set)
}

fn project_local_pi_sessions_owner(canon_parent: &Path) -> Option<&Path> {
    let dot_pi = canon_parent.parent()?;
    let project_dir = dot_pi.parent()?;
    if canon_parent.file_name().and_then(|n| n.to_str()) == Some("sessions")
        && dot_pi.file_name().and_then(|n| n.to_str()) == Some(".pi")
    {
        Some(project_dir)
    } else {
        None
    }
}

/// Safely deletes a Pi `.jsonl` session file after verifying it resides inside Pi's sessions
/// directory or a registered project's `.pi/sessions/` directory. Symlinks are unlinked
/// directly without following or deleting their targets. Returns `Ok(true)` if deleted,
/// `Ok(false)` if the file did not exist or `session_path` was empty.
pub fn delete_session_file_with_root(
    session_path: &str,
    pi_sessions_root: Option<&Path>,
    registry: Option<&ProjectRegistry>,
) -> Result<bool, String> {
    let trimmed = session_path.trim();
    if trimmed.is_empty() {
        return Ok(false);
    }
    let path = Path::new(trimmed);
    let is_jsonl = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("jsonl"));
    if !is_jsonl {
        return Err(format!(
            "refusing to delete non-jsonl session file: {}",
            trimmed
        ));
    }
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(format!("failed to inspect session file path: {}", e)),
    };
    let is_symlink = meta.file_type().is_symlink();
    if !is_symlink && !meta.is_file() {
        return Err(format!("session path is not a regular file: {}", trimmed));
    }
    let file_name = path
        .file_name()
        .ok_or_else(|| format!("session path has no filename: {}", trimmed))?;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let canon_parent = fs::canonicalize(parent)
        .map_err(|e| format!("failed to canonicalize session parent directory: {}", e))?;
    let target = canon_parent.join(file_name);

    let in_global_root = pi_sessions_root
        .and_then(|root| fs::canonicalize(root).ok())
        .is_some_and(|canon_root| canon_parent.starts_with(&canon_root));
    let in_project_local =
        project_local_pi_sessions_owner(&canon_parent).is_some_and(|owner| match registry {
            Some(reg) => reg
                .projects
                .iter()
                .any(|p| normalize_project_path(Path::new(&p.path)) == owner),
            None => true,
        });

    if !in_global_root && !in_project_local {
        return Err(format!(
            "refusing to delete file outside Pi sessions directory: {}",
            target.display()
        ));
    }

    fs::remove_file(&target).map_err(|e| format!("failed to delete session file: {}", e))?;
    Ok(true)
}

/// Canonicalizes a path if possible, falling back to the original path if it cannot be canonicalized.
pub fn normalize_project_path(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Validates that `path` exists and is a directory, returning its canonicalized `PathBuf`.
pub fn validate_project_dir(path: &Path) -> Result<PathBuf, String> {
    let raw = path.to_string_lossy();
    if raw.trim().is_empty() {
        return Err("project path must not be empty".to_string());
    }
    if !path.exists() {
        return Err(format!("project directory does not exist: {}", raw));
    }
    if !path.is_dir() {
        return Err(format!("project path is not a directory: {}", raw));
    }
    fs::canonicalize(path).map_err(|e| format!("failed to canonicalize project path: {}", e))
}

/// Computes a deterministic 64-bit FNV-1a hash of the canonical path string.
fn fnv1a_64(input: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for &b in input {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

/// Derives a deterministic, collision-resistant project ID from a canonicalized path.
pub fn derive_project_id(canonical_path: &Path) -> String {
    let path_str = canonical_path.to_string_lossy();
    let name = canonical_path
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("workspace");
    let slug: String = name
        .bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() {
                (b as char).to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let hash = fnv1a_64(path_str.as_bytes());
    format!("proj-{}-{:08x}", slug.trim_matches('-'), hash & 0xffff_ffff)
}

/// Builds a `PiProject` record from a directory path (canonicalizing when possible).
pub fn project_from_path(path: &Path) -> PiProject {
    let canonical = normalize_project_path(path);
    let name = canonical
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("workspace")
        .to_string();
    PiProject {
        id: derive_project_id(&canonical),
        name,
        path: canonical.to_string_lossy().to_string(),
    }
}

impl ProjectRegistry {
    /// Loads a `ProjectRegistry` from disk, returning default empty registry if file does not exist.
    pub fn load(store_path: &Path) -> Result<Self, String> {
        read_json_or_default(store_path, "projects store")
    }

    /// Atomically persists the project registry to disk.
    pub fn save_atomic(&self, store_path: &Path) -> Result<(), String> {
        let _guard = PROJECTS_WRITE_LOCK
            .lock()
            .expect("projects write lock poisoned");
        if is_store_degraded(store_path) && fs::symlink_metadata(store_path).is_ok() {
            return Err(format!(
                "refusing to overwrite projects store {} after a degraded startup read",
                store_path.display()
            ));
        }
        Self::load(store_path)?;
        self.save_atomic_unlocked(store_path)?;
        set_store_degraded(store_path, false);
        Ok(())
    }

    fn save_atomic_unlocked(&self, store_path: &Path) -> Result<(), String> {
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| format!("failed to serialize projects store: {}", e))?;
        atomic_write_bytes(store_path, json.as_bytes(), false)
            .map_err(|e| format!("failed to persist projects store: {}", e))
    }

    /// Returns the currently active `PiProject`, if any.
    pub fn active_project(&self) -> Option<&PiProject> {
        if let Some(active_path) = self.active_project_path.as_deref() {
            if let Some(found) = self.projects.iter().find(|p| p.path == active_path) {
                return Some(found);
            }
        }
        self.projects.first()
    }

    /// Validates, deduplicates, and adds a project directory, marking it active.
    pub fn add_project(&mut self, path: &Path) -> Result<PiProject, String> {
        let canonical = validate_project_dir(path)?;
        let canonical_str = canonical.to_string_lossy().to_string();

        if let Some(existing) = self.projects.iter().find(|p| {
            p.path == canonical_str || normalize_project_path(Path::new(&p.path)) == canonical
        }) {
            let project = existing.clone();
            self.active_project_path = Some(project.path.clone());
            return Ok(project);
        }

        let project = project_from_path(&canonical);
        self.active_project_path = Some(project.path.clone());
        self.projects.push(project.clone());
        Ok(project)
    }

    /// Removes a project matching `path`. If it was active and another project remains,
    /// switches `active_project_path` to the next available project.
    /// Returns `(removed, active_changed, new_active_project)`.
    pub fn remove_project(
        &mut self,
        path: &Path,
    ) -> Result<(bool, bool, Option<PiProject>), String> {
        let raw_str = path.to_string_lossy().to_string();
        if raw_str.trim().is_empty() {
            return Err("project path must not be empty".to_string());
        }
        let target_canonical = normalize_project_path(path);
        let target_str = target_canonical.to_string_lossy().to_string();

        let prev_active = self.active_project_path.clone();
        let before_len = self.projects.len();
        self.projects.retain(|p| {
            p.path != raw_str
                && p.path != target_str
                && normalize_project_path(Path::new(&p.path)) != target_canonical
        });
        let removed = self.projects.len() < before_len;

        let active_was_removed = prev_active.as_deref().is_some_and(|active| {
            active == raw_str
                || active == target_str
                || normalize_project_path(Path::new(active)) == target_canonical
        });

        if active_was_removed {
            self.active_project_path = self.projects.first().map(|p| p.path.clone());
        } else if self.active_project_path.is_none() {
            self.active_project_path = self.projects.first().map(|p| p.path.clone());
        }

        let new_active = self.active_project().cloned();
        Ok((removed, active_was_removed, new_active))
    }

    /// Sets the active project to `path` (validating that the directory exists).
    /// If the directory is already registered, activates it; otherwise registers and activates it.
    pub fn set_active_project(&mut self, path: &Path) -> Result<PiProject, String> {
        self.add_project(path)
    }
}

fn quarantine_store(store_path: &Path) -> io::Result<PathBuf> {
    let file_type = fs::symlink_metadata(store_path)?.file_type();
    if !file_type.is_file() && !file_type.is_symlink() {
        return Err(io::Error::other("store path is not a file"));
    }
    let mut timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    loop {
        let mut name = store_path.as_os_str().to_os_string();
        name.push(format!(".corrupt-{timestamp}"));
        let backup = PathBuf::from(name);
        match fs::symlink_metadata(&backup) {
            Ok(_) => timestamp += 1,
            Err(err) if err.kind() == ErrorKind::NotFound => {
                fs::rename(store_path, &backup)?;
                return Ok(backup);
            }
            Err(err) => return Err(err),
        }
    }
}

/// Loads the project registry, using `default_cwd` when no projects can be loaded.
pub fn load_or_init_projects(store_path: &Path, default_cwd: &Path) -> ProjectRegistry {
    let _guard = PROJECTS_WRITE_LOCK
        .lock()
        .expect("projects write lock poisoned");
    let (mut registry, can_save) = match read_json_or_default_typed::<ProjectRegistry>(store_path) {
        Ok(registry) => {
            set_store_degraded(store_path, false);
            (registry, true)
        }
        Err(err @ JsonReadError::Parse(_)) => {
            let msg = err.format(store_path, "projects store");
            let can_save = match quarantine_store(store_path) {
                Ok(backup) => {
                    eprintln!(
                        "Warning: {msg}. Preserved the projects store at {}.",
                        backup.display()
                    );
                    true
                }
                Err(backup_err) => {
                    eprintln!(
                        "Warning: {msg}. Could not preserve the projects store: {backup_err}"
                    );
                    false
                }
            };
            set_store_degraded(store_path, !can_save);
            (ProjectRegistry::default(), can_save)
        }
        Err(err @ JsonReadError::Io(_)) => {
            let msg = err.format(store_path, "projects store");
            eprintln!("Warning: {msg}. Keeping existing projects store untouched.");
            set_store_degraded(store_path, true);
            (ProjectRegistry::default(), false)
        }
    };

    // Deduplicate any stale duplicate entries while preserving order.
    let mut seen = HashSet::new();
    registry.projects.retain(|p| {
        let norm = normalize_project_path(Path::new(&p.path))
            .to_string_lossy()
            .to_string();
        seen.insert(norm)
    });

    if registry.projects.is_empty() {
        registry.projects.push(project_from_path(default_cwd));
        registry.active_project_path = None;
    }

    let has_valid_active = registry
        .active_project_path
        .as_deref()
        .is_some_and(|active| registry.projects.iter().any(|p| p.path == active));
    if !has_valid_active {
        registry.active_project_path = registry.projects.first().map(|p| p.path.clone());
        if can_save {
            if let Err(err) = registry.save_atomic_unlocked(store_path) {
                eprintln!("Warning: {err}");
            }
        }
    }

    registry
}

// ============================================================
// Pi Disk Session Scanner & Live Session Merging
// ============================================================

/// Encodes a project `cwd` path into Pi's `~/.pi/agent/sessions/<encoded-cwd>` directory name.
pub fn encode_pi_session_dir_name(cwd: &Path) -> String {
    let raw = cwd.to_string_lossy();
    let (path, prefix) = if let Some(path) = raw.strip_prefix(r"\\?\UNC\") {
        (path, "-")
    } else {
        let path = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
        (path.strip_prefix(['/', '\\']).unwrap_or(path), "")
    };
    let replaced: String = path
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' => '-',
            other => other,
        })
        .collect();
    format!("--{prefix}{replaced}--")
}

/// Resolves Pi's global sessions root (`$PI_CODING_AGENT_DIR/sessions` or `~/.pi/agent/sessions`).
pub fn default_pi_sessions_root() -> Option<PathBuf> {
    if let Some(agent_dir) = non_empty_env("PI_CODING_AGENT_DIR") {
        return Some(PathBuf::from(agent_dir).join("sessions"));
    }
    non_empty_env("HOME")
        .or_else(|| non_empty_env("USERPROFILE"))
        .map(|home| {
            PathBuf::from(home)
                .join(".pi")
                .join("agent")
                .join("sessions")
        })
}

/// Scans Pi `.jsonl` session files on disk for a specific project `cwd` with an explicit archived set.
pub fn scan_project_sessions_with_archived(
    project_id: &str,
    project_cwd: &Path,
    archived_ids: &HashSet<String>,
) -> Vec<PiSessionSummary> {
    let global_root = default_pi_sessions_root();
    scan_project_sessions_with_root_and_archived(
        project_id,
        project_cwd,
        global_root.as_deref(),
        archived_ids,
    )
}

fn scan_sessions_in_dir(
    dir: &Path,
    project_id: &str,
    canonical_cwd: &Path,
    require_cwd_match: bool,
    archived_ids: &HashSet<String>,
    seen_files: &mut HashSet<PathBuf>,
    sessions: &mut Vec<PiSessionSummary>,
) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let file_path = entry.path();
        if !file_path.is_file() {
            continue;
        }
        if file_path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
            continue;
        }
        let norm_file = normalize_project_path(&file_path);
        if !seen_files.insert(norm_file) {
            continue;
        }
        if let Some(mut summary) =
            parse_jsonl_session_file(&file_path, project_id, canonical_cwd, require_cwd_match)
        {
            summary.archived = archived_ids.contains(&summary.id);
            sessions.push(summary);
        }
    }
}

/// Scans Pi `.jsonl` session files with explicit global sessions root and archived session IDs.
pub fn scan_project_sessions_with_root_and_archived(
    project_id: &str,
    project_cwd: &Path,
    pi_sessions_root: Option<&Path>,
    archived_ids: &HashSet<String>,
) -> Vec<PiSessionSummary> {
    let canonical_cwd = normalize_project_path(project_cwd);
    let mut seen_dirs: HashSet<PathBuf> = HashSet::new();
    let mut seen_files: HashSet<PathBuf> = HashSet::new();
    let mut sessions = Vec::new();

    let project_local = canonical_cwd.join(".pi").join("sessions");
    if project_local.is_dir() && seen_dirs.insert(normalize_project_path(&project_local)) {
        scan_sessions_in_dir(
            &project_local,
            project_id,
            &canonical_cwd,
            false,
            archived_ids,
            &mut seen_files,
            &mut sessions,
        );
    }

    if let Some(root) = pi_sessions_root.filter(|r| r.is_dir()) {
        for cwd in [canonical_cwd.as_path(), project_cwd] {
            let encoded_dir = root.join(encode_pi_session_dir_name(cwd));
            if encoded_dir.is_dir() && seen_dirs.insert(normalize_project_path(&encoded_dir)) {
                scan_sessions_in_dir(
                    &encoded_dir,
                    project_id,
                    &canonical_cwd,
                    true,
                    archived_ids,
                    &mut seen_files,
                    &mut sessions,
                );
            }
        }
        if let Ok(entries) = fs::read_dir(root) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() && seen_dirs.insert(normalize_project_path(&path)) {
                    scan_sessions_in_dir(
                        &path,
                        project_id,
                        &canonical_cwd,
                        true,
                        archived_ids,
                        &mut seen_files,
                        &mut sessions,
                    );
                }
            }
        }
    }

    sessions.sort_by(|a, b| {
        updated_at_sort_key(&b.updated_at)
            .cmp(&updated_at_sort_key(&a.updated_at))
            .then_with(|| b.path.cmp(&a.path))
    });
    sessions
}

fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = (y - era * 400) as u64;
    let m = u64::from(month);
    let d = u64::from(day);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
}

fn parse_iso8601_epoch_ms(s: &str) -> Option<i128> {
    let bytes = s.as_bytes();
    if bytes.len() < 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    let year: i64 = s.get(0..4)?.parse().ok()?;
    let month: u32 = s.get(5..7)?.parse().ok()?;
    let day: u32 = s.get(8..10)?.parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let days = days_from_civil(year, month, day);
    let rest = s.get(10..)?;
    if rest.is_empty() {
        return Some(i128::from(days) * 86_400_000);
    }
    let sep = *rest.as_bytes().first()?;
    if sep != b'T' && sep != b't' && sep != b' ' {
        return None;
    }
    let time_part = &rest[1..];
    if time_part.len() < 8 || time_part.as_bytes()[2] != b':' || time_part.as_bytes()[5] != b':' {
        return None;
    }
    let hour: i64 = time_part.get(0..2)?.parse().ok()?;
    let minute: i64 = time_part.get(3..5)?.parse().ok()?;
    let second: i64 = time_part.get(6..8)?.parse().ok()?;
    if !(0..=23).contains(&hour) || !(0..=59).contains(&minute) || !(0..=60).contains(&second) {
        return None;
    }
    let mut tail = &time_part[8..];
    let mut millis: i64 = 0;
    if let Some(after_dot) = tail.strip_prefix('.') {
        let digits_len = after_dot.bytes().take_while(|b| b.is_ascii_digit()).count();
        if digits_len == 0 {
            return None;
        }
        let frac = &after_dot[..digits_len];
        let mut scale = 100i64;
        for b in frac.bytes().take(3) {
            millis += i64::from(b - b'0') * scale;
            scale /= 10;
        }
        tail = &after_dot[digits_len..];
    }
    let tz_offset_secs: i64 = if tail.is_empty() || tail == "Z" || tail == "z" {
        0
    } else if tail.starts_with('+') || tail.starts_with('-') {
        let sign: i64 = if tail.starts_with('-') { -1 } else { 1 };
        let tz = &tail[1..];
        let (tz_h, tz_m) = if tz.len() == 5 && tz.as_bytes()[2] == b':' {
            (
                tz.get(0..2)?.parse::<i64>().ok()?,
                tz.get(3..5)?.parse::<i64>().ok()?,
            )
        } else if tz.len() == 4 {
            (
                tz.get(0..2)?.parse::<i64>().ok()?,
                tz.get(2..4)?.parse::<i64>().ok()?,
            )
        } else {
            return None;
        };
        if !(0..=23).contains(&tz_h) || !(0..=59).contains(&tz_m) {
            return None;
        }
        sign * (tz_h * 3_600 + tz_m * 60)
    } else {
        return None;
    };
    let total_secs = i128::from(days) * 86_400
        + i128::from(hour) * 3_600
        + i128::from(minute) * 60
        + i128::from(second)
        - i128::from(tz_offset_secs);
    Some(total_secs * 1_000 + i128::from(millis))
}

fn updated_at_sort_key(raw: &str) -> (u8, i128, &str) {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("just now") {
        return (2, i128::MAX, trimmed);
    }
    if !trimmed.is_empty() && trimmed.bytes().all(|b| b.is_ascii_digit()) {
        if let Ok(val) = trimmed.parse::<i128>() {
            let epoch_ms = if val <= 99_999_999_999 {
                val * 1_000
            } else {
                val
            };
            return (1, epoch_ms, trimmed);
        }
    }
    if let Some(epoch_ms) = parse_iso8601_epoch_ms(trimmed) {
        return (1, epoch_ms, trimmed);
    }
    (0, 0, trimmed)
}

fn opt_json_str(val: &JsonValue, keys: &[&str]) -> Option<String> {
    keys.iter()
        .find_map(|k| val.get(k).and_then(JsonValue::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

fn file_mtime_string(path: &Path) -> String {
    fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs().to_string())
        .unwrap_or_else(|| "0".to_string())
}

/// Parses a Pi `.jsonl` session file header and scans lightweight metadata (latest session name,
/// message count, parent session) without loading full conversation content into memory.
pub fn parse_jsonl_session_file(
    file_path: &Path,
    project_id: &str,
    expected_cwd: &Path,
    require_cwd_match: bool,
) -> Option<PiSessionSummary> {
    let file = File::open(file_path).ok()?;
    let reader = BufReader::new(file);
    let mut lines = reader.lines();

    // Find first non-empty line (session header).
    let header_line = lines.find_map(|l| l.ok().filter(|s| !s.trim().is_empty()))?;
    let header = parse_json(&header_line).ok()?;

    match opt_json_str(&header, &["cwd"]) {
        Some(cwd) if normalize_project_path(Path::new(&cwd)) != expected_cwd => return None,
        None if require_cwd_match => return None,
        _ => {}
    }

    let file_stem = file_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("session")
        .to_string();

    let id = opt_json_str(&header, &["id", "sessionId", "session_id"])
        .unwrap_or_else(|| file_stem.clone());
    let mut name = opt_json_str(&header, &["name", "sessionName", "session_name", "title"]);
    let mut updated_at = opt_json_str(&header, &["timestamp", "updatedAt", "updated_at"])
        .unwrap_or_else(|| file_mtime_string(file_path));
    let parent_session_id = opt_json_str(
        &header,
        &["parentSession", "parentSessionId", "parent_session_id"],
    );

    let mut message_count: usize = 0;
    for line_res in lines {
        let Ok(line) = line_res else {
            break;
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(entry) = parse_json(trimmed) else {
            continue;
        };
        let entry_type = entry.get("type").and_then(JsonValue::as_str);
        match entry_type {
            Some("message") => {
                message_count += 1;
            }
            Some("session_info") => {
                if let Some(n) = opt_json_str(&entry, &["name", "sessionName", "title"]) {
                    name = Some(n);
                }
            }
            _ => {
                if entry.get("role").and_then(JsonValue::as_str).is_some() {
                    message_count += 1;
                }
            }
        }
        if let Some(ts) = opt_json_str(&entry, &["timestamp"]) {
            updated_at = ts;
        }
    }

    Some(PiSessionSummary {
        id,
        project_id: project_id.to_string(),
        name: name.unwrap_or(file_stem),
        path: file_path.to_string_lossy().to_string(),
        updated_at,
        message_count,
        parent_session_id,
        archived: false,
    })
}

/// Merges disk-scanned sessions with an active in-memory/live session summary so the live Pi
/// session always appears without creating duplicates.
pub fn merge_live_and_disk_sessions(
    disk_sessions: Vec<PiSessionSummary>,
    live_session: Option<PiSessionSummary>,
) -> Vec<PiSessionSummary> {
    let mut merged = Vec::new();
    if let Some(live) = live_session {
        let live_path_norm = if live.path.trim().is_empty() {
            None
        } else {
            Some(normalize_project_path(Path::new(&live.path)))
        };
        merged.push(live.clone());
        for s in disk_sessions {
            let same_id = !live.id.is_empty() && s.id == live.id;
            let same_path = live_path_norm.as_ref().is_some_and(|lp| {
                !s.path.trim().is_empty() && normalize_project_path(Path::new(&s.path)) == *lp
            });
            if !same_id && !same_path {
                merged.push(s);
            }
        }
    } else {
        merged = disk_sessions;
    }
    merged
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs_util::unique_temp_dir;

    #[test]
    fn startup_preserves_malformed_projects_and_initializes_missing_projects() {
        let root = unique_temp_dir("registry-recovery");
        let project = root.join("default-project");
        fs::create_dir_all(&project).unwrap();
        let store_path = root.join("projects.json");

        let missing = load_or_init_projects(&store_path, &project);
        assert_eq!(missing.projects.len(), 1);
        assert_eq!(missing.active_project().unwrap().name, "default-project");
        assert_eq!(ProjectRegistry::load(&store_path).unwrap(), missing);

        let corrupt = b"{malformed projects";
        fs::write(&store_path, corrupt).unwrap();
        let recovered = load_or_init_projects(&store_path, &project);
        assert_eq!(recovered, missing);
        assert_eq!(ProjectRegistry::load(&store_path).unwrap(), missing);

        let backups: Vec<_> = fs::read_dir(&root)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| {
                path.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .strip_prefix("projects.json.corrupt-")
                    .is_some_and(|suffix| suffix.parse::<u128>().is_ok())
            })
            .collect();
        assert_eq!(backups.len(), 1);
        assert_eq!(fs::read(&backups[0]).unwrap(), corrupt);

        fs::write(&store_path, corrupt).unwrap();
        assert!(recovered.save_atomic(&store_path).is_err());
        assert_eq!(fs::read(&store_path).unwrap(), corrupt);

        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn startup_io_error_does_not_quarantine_and_refuses_degraded_overwrite() {
        use std::os::unix::fs::PermissionsExt;

        let root = unique_temp_dir("io-error-degraded");
        let proj_a = root.join("alpha");
        let proj_b = root.join("beta");
        let default_proj = root.join("fallback");
        fs::create_dir_all(&proj_a).unwrap();
        fs::create_dir_all(&proj_b).unwrap();
        fs::create_dir_all(&default_proj).unwrap();
        let store_path = root.join("projects.json");

        let mut initial = load_or_init_projects(&store_path, &proj_a);
        initial.add_project(&proj_b).unwrap();
        initial.save_atomic(&store_path).unwrap();
        let saved_bytes = fs::read(&store_path).unwrap();

        // Simulate transient PermissionDenied at startup (only effective for non-root).
        fs::set_permissions(&store_path, fs::Permissions::from_mode(0o000)).unwrap();
        if fs::read(&store_path).is_err() {
            let mut degraded = load_or_init_projects(&store_path, &default_proj);
            assert_eq!(degraded.projects.len(), 1);
            assert_eq!(degraded.projects[0].name, "fallback");

            // Must NOT quarantine on I/O error.
            let backups: Vec<_> = fs::read_dir(&root)
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .filter(|name| name.starts_with("projects.json.corrupt-"))
                .collect();
            assert!(backups.is_empty(), "must not quarantine on I/O error");

            // Restore read permissions; degraded registry must still refuse to clobber disk.
            fs::set_permissions(&store_path, fs::Permissions::from_mode(0o644)).unwrap();
            let err = degraded.save_atomic(&store_path).unwrap_err();
            assert!(err.contains("degraded startup read"), "{err}");
            assert_eq!(fs::read(&store_path).unwrap(), saved_bytes);

            // Deleting a degraded store and recreating via save_atomic clears the degraded flag.
            fs::remove_file(&store_path).unwrap();
            degraded.save_atomic(&store_path).unwrap();
            degraded.save_atomic(&store_path).unwrap();

            // Restore original store bytes and verify a clean reload recovers both projects.
            fs::write(&store_path, &saved_bytes).unwrap();
            let reloaded = load_or_init_projects(&store_path, &default_proj);
            assert_eq!(reloaded.projects.len(), 2);
            degraded.projects = reloaded.projects.clone();
            reloaded.save_atomic(&store_path).unwrap();
        } else {
            fs::set_permissions(&store_path, fs::Permissions::from_mode(0o644)).unwrap();
        }

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn archive_update_quarantines_malformed_session_metadata() {
        let root = unique_temp_dir("corrupt-session-meta");
        let meta_path = root.join("session-meta.json");
        let corrupt = b"{malformed session meta";
        fs::write(&meta_path, corrupt).unwrap();

        set_session_archived_at(&meta_path, "session-a", true).unwrap();
        let metadata: serde_json::Value =
            serde_json::from_slice(&fs::read(&meta_path).unwrap()).unwrap();
        assert_eq!(
            metadata,
            serde_json::json!({"archivedSessionIds": ["session-a"]})
        );

        let backups: Vec<_> = fs::read_dir(&root)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .filter(|name| {
                name.to_string_lossy()
                    .strip_prefix("session-meta.json.corrupt-")
                    .is_some_and(|suffix| suffix.parse::<u128>().is_ok())
            })
            .collect();
        assert_eq!(backups.len(), 1);
        assert_eq!(fs::read(root.join(&backups[0])).unwrap(), corrupt);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn archive_update_refuses_to_write_when_session_metadata_cannot_be_quarantined() {
        let root = unique_temp_dir("blocked-session-meta-backup");
        // The original name fits within 255 characters, but the quarantine suffix exceeds it.
        let meta_path = root.join(format!("{}-session-meta.json", "a".repeat(222)));
        let corrupt = b"{malformed session meta";
        fs::write(&meta_path, corrupt).unwrap();

        let error = set_session_archived_at(&meta_path, "session-a", true).unwrap_err();
        assert!(error.contains("failed to parse session meta"), "{error}");
        assert!(error.contains("Could not preserve session meta"), "{error}");
        assert_eq!(fs::read(&meta_path).unwrap(), corrupt);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn persists_deduplicates_switches_and_removes_projects() {
        let root = unique_temp_dir("registry");
        let store_path = root.join("projects.json");
        let proj_a = root.join("alpha");
        let proj_b = root.join("beta");
        fs::create_dir_all(&proj_a).unwrap();
        fs::create_dir_all(&proj_b).unwrap();

        let mut reg = load_or_init_projects(&store_path, &proj_a);
        assert_eq!(reg.projects.len(), 1);
        assert_eq!(reg.projects[0].name, "alpha");
        assert!(store_path.is_file());

        // Adding the same project again (even via non-canonical path) deduplicates.
        let non_canonical_a = proj_a.join(".").join("../alpha");
        let added_a = reg.add_project(&non_canonical_a).unwrap();
        reg.save_atomic(&store_path).unwrap();
        assert_eq!(reg.projects.len(), 1);
        assert_eq!(added_a.id, reg.projects[0].id);

        // Adding a second project persists both and activates beta.
        let added_b = reg.add_project(&proj_b).unwrap();
        reg.save_atomic(&store_path).unwrap();
        assert_eq!(reg.projects.len(), 2);
        assert_eq!(
            reg.active_project_path.as_deref(),
            Some(added_b.path.as_str())
        );

        // Non-existent directory is rejected.
        assert!(reg.add_project(&root.join("does-not-exist")).is_err());

        // Switching active project persists across reload.
        let switched = reg.set_active_project(&proj_a).unwrap();
        reg.save_atomic(&store_path).unwrap();
        assert_eq!(switched.id, added_a.id);
        assert_eq!(
            reg.active_project_path.as_deref(),
            Some(added_a.path.as_str())
        );
        let mut reloaded = ProjectRegistry::load(&store_path).unwrap();
        assert_eq!(
            reloaded.active_project_path.as_deref(),
            Some(added_a.path.as_str())
        );

        // Removing the active project switches active to the remaining project (beta).
        let (_, _, next_active) = reloaded.remove_project(&proj_a).unwrap();
        reloaded.save_atomic(&store_path).unwrap();
        assert_eq!(reloaded.projects.len(), 1);
        assert_eq!(
            next_active.as_ref().map(|p| p.id.as_str()),
            Some(added_b.id.as_str())
        );
        assert_eq!(
            reloaded.active_project_path.as_deref(),
            Some(added_b.path.as_str())
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn derives_distinct_deterministic_ids_for_same_basename_paths() {
        let root = unique_temp_dir("ids");
        let a = root.join("one").join("app");
        let b = root.join("two").join("app");
        fs::create_dir_all(&a).unwrap();
        fs::create_dir_all(&b).unwrap();

        let id_a1 = derive_project_id(&fs::canonicalize(&a).unwrap());
        let id_a2 = derive_project_id(&fs::canonicalize(&a).unwrap());
        let id_b = derive_project_id(&fs::canonicalize(&b).unwrap());

        assert_eq!(id_a1, id_a2);
        assert_ne!(id_a1, id_b);
        assert!(id_a1.starts_with("proj-app-"));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn scans_pi_disk_sessions_from_encoded_and_local_dirs_and_merges_live() {
        let root = unique_temp_dir("scanner");
        let proj = root.join("my-repo");
        let other_proj = root.join("my").join("repo");
        let pi_sessions_root = root.join("pi-sessions");
        fs::create_dir_all(&proj).unwrap();
        fs::create_dir_all(&other_proj).unwrap();

        let canon_proj = fs::canonicalize(&proj).unwrap();
        let canon_other = fs::canonicalize(&other_proj).unwrap();

        // 1. Encoded Pi agent sessions subdir
        let encoded_dir = pi_sessions_root.join(encode_pi_session_dir_name(&canon_proj));
        fs::create_dir_all(&encoded_dir).unwrap();
        let s1_path = encoded_dir.join("2026-11-20_sess-1.jsonl");
        fs::write(
            &s1_path,
            format!(
                concat!(
                    r#"{{"type":"session","version":3,"id":"sess-1","timestamp":"2026-11-20T10:00:00Z","cwd":{}}}"#,
                    "\n",
                    r#"{{"type":"message","id":"m1","timestamp":"2026-11-20T10:01:00Z","message":{{"role":"user","content":"hi"}}}}"#,
                    "\n",
                    r#"{{"type":"session_info","name":"Auth Refactor","timestamp":"2026-11-20T10:02:00Z"}}"#,
                    "\n"
                ),
                verity_core::json::escape_json_string(&canon_proj.to_string_lossy())
            ),
        )
        .unwrap();

        // 2. Project-local .pi/sessions/
        let local_sessions = canon_proj.join(".pi").join("sessions");
        fs::create_dir_all(&local_sessions).unwrap();
        let s2_path = local_sessions.join("local-2.jsonl");
        fs::write(
            &s2_path,
            format!(
                r#"{{"type":"session","id":"sess-2","name":"Local Scratch","timestamp":"2026-11-21T12:00:00Z","cwd":{}}}"#,
                verity_core::json::escape_json_string(&canon_proj.to_string_lossy())
            ),
        )
        .unwrap();

        // 3. Another project's session in pi_sessions_root must NOT be included
        let other_encoded = pi_sessions_root.join(encode_pi_session_dir_name(&canon_other));
        assert_eq!(other_encoded, encoded_dir);
        fs::write(
            other_encoded.join("other.jsonl"),
            format!(
                r#"{{"type":"session","id":"sess-other","name":"Other","timestamp":"2026-11-22T00:00:00Z","cwd":{}}}"#,
                verity_core::json::escape_json_string(&canon_other.to_string_lossy())
            ),
        )
        .unwrap();

        // 4. Sibling dir (e.g. symlink alias) must still be scanned even when encoded_dir has sessions.
        let alias_dir = pi_sessions_root.join("--alias-my-repo--");
        fs::create_dir_all(&alias_dir).unwrap();
        fs::write(
            alias_dir.join("alias-3.jsonl"),
            format!(
                r#"{{"type":"session","id":"sess-alias","name":"Alias Session","timestamp":"2026-11-19T08:00:00Z","cwd":{}}}"#,
                verity_core::json::escape_json_string(&canon_proj.to_string_lossy())
            ),
        )
        .unwrap();

        let scanned = scan_project_sessions_with_root_and_archived(
            "proj-1",
            &canon_proj,
            Some(&pi_sessions_root),
            &HashSet::new(),
        );
        assert_eq!(scanned.len(), 3);
        assert_eq!(scanned[0].id, "sess-2");
        assert_eq!(scanned[0].name, "Local Scratch");
        assert_eq!(scanned[1].id, "sess-1");
        assert_eq!(scanned[1].name, "Auth Refactor");
        assert_eq!(scanned[1].message_count, 1);
        assert_eq!(scanned[2].id, "sess-alias");

        // Merging live session deduplicates by ID/path and puts live session first.
        let live = PiSessionSummary {
            id: "sess-1".to_string(),
            project_id: "proj-1".to_string(),
            name: "Auth Refactor (Live)".to_string(),
            path: s1_path.to_string_lossy().to_string(),
            updated_at: "Just now".to_string(),
            message_count: 3,
            parent_session_id: None,
            archived: false,
        };
        let merged = merge_live_and_disk_sessions(scanned, Some(live));
        assert_eq!(merged.len(), 3);
        assert_eq!(merged[0].id, "sess-1");
        assert_eq!(merged[0].name, "Auth Refactor (Live)");
        assert_eq!(merged[1].id, "sess-2");
        assert_eq!(merged[2].id, "sess-alias");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn persists_archived_session_ids_and_tags_scanned_sessions() {
        let root = unique_temp_dir("archive-meta");
        let meta_path = root.join("session-meta.json");
        let proj = root.join("repo");
        let local_sessions = proj.join(".pi").join("sessions");
        fs::create_dir_all(&local_sessions).unwrap();

        let canon_proj = fs::canonicalize(&proj).unwrap();
        let s1 = local_sessions.join("s1.jsonl");
        let s2 = local_sessions.join("s2.jsonl");
        fs::write(
            &s1,
            format!(
                r#"{{"type":"session","id":"sess-a","name":"Alpha","timestamp":"2026-11-20T10:00:00Z","cwd":{}}}"#,
                verity_core::json::escape_json_string(&canon_proj.to_string_lossy())
            ),
        )
        .unwrap();
        fs::write(
            &s2,
            format!(
                r#"{{"type":"session","id":"sess-b","name":"Beta","timestamp":"2026-11-21T12:00:00Z","cwd":{}}}"#,
                verity_core::json::escape_json_string(&canon_proj.to_string_lossy())
            ),
        )
        .unwrap();

        assert!(load_archived_session_ids_from(&meta_path).is_empty());

        let archived = set_session_archived_at(&meta_path, "sess-a", true).unwrap();
        assert!(archived.contains("sess-a"));
        assert!(meta_path.is_file());

        // Reload from disk and verify scanned sessions get tagged properly.
        let reloaded = load_archived_session_ids_from(&meta_path);
        assert!(reloaded.contains("sess-a"));
        assert!(!reloaded.contains("sess-b"));

        let scanned =
            scan_project_sessions_with_root_and_archived("proj-x", &canon_proj, None, &reloaded);
        assert_eq!(scanned.len(), 2);
        let a = scanned.iter().find(|s| s.id == "sess-a").unwrap();
        let b = scanned.iter().find(|s| s.id == "sess-b").unwrap();
        assert_eq!(a.project_id, "proj-x");
        assert!(a.archived);
        assert_eq!(b.project_id, "proj-x");
        assert!(!b.archived);

        // Unarchive persists cleanly.
        let unarchived = set_session_archived_at(&meta_path, "sess-a", false).unwrap();
        assert!(!unarchived.contains("sess-a"));
        assert!(load_archived_session_ids_from(&meta_path).is_empty());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn safely_deletes_only_jsonl_files_inside_pi_sessions_directories() {
        let root = unique_temp_dir("safe-delete");
        let pi_root = root.join("pi-sessions");
        let proj = root.join("my-app");
        let global_dir = pi_root.join("--my-app--");
        let local_dir = proj.join(".pi").join("sessions");
        fs::create_dir_all(&global_dir).unwrap();
        fs::create_dir_all(&local_dir).unwrap();

        let global_sess = global_dir.join("g1.jsonl");
        let local_sess = local_dir.join("l1.jsonl");
        let outside_jsonl = proj.join("important.jsonl");
        let non_jsonl = local_dir.join("notes.txt");
        fs::write(&global_sess, "{}\n").unwrap();
        fs::write(&local_sess, "{}\n").unwrap();
        fs::write(&outside_jsonl, "{}\n").unwrap();
        fs::write(&non_jsonl, "keep\n").unwrap();

        let empty_registry = ProjectRegistry::default();
        let mut registered = ProjectRegistry::default();
        registered.add_project(&proj).unwrap();

        // Rejects non-jsonl files even inside .pi/sessions/
        assert!(delete_session_file_with_root(
            &non_jsonl.to_string_lossy(),
            Some(&pi_root),
            Some(&registered),
        )
        .is_err());
        assert!(non_jsonl.exists());

        // Rejects .jsonl files outside Pi sessions directories
        assert!(delete_session_file_with_root(
            &outside_jsonl.to_string_lossy(),
            Some(&pi_root),
            Some(&registered),
        )
        .is_err());
        assert!(outside_jsonl.exists());

        // Rejects project-local .pi/sessions/*.jsonl when project is not registered
        assert!(delete_session_file_with_root(
            &local_sess.to_string_lossy(),
            Some(&pi_root),
            Some(&empty_registry),
        )
        .is_err());
        assert!(local_sess.exists());

        // Allows deleting .jsonl inside global Pi sessions root
        assert!(delete_session_file_with_root(
            &global_sess.to_string_lossy(),
            Some(&pi_root),
            Some(&registered),
        )
        .unwrap());
        assert!(!global_sess.exists());

        // Allows deleting .jsonl inside registered project-local .pi/sessions/
        assert!(delete_session_file_with_root(
            &local_sess.to_string_lossy(),
            Some(&pi_root),
            Some(&registered),
        )
        .unwrap());
        assert!(!local_sess.exists());

        // Deleting an already-deleted file is idempotent Ok(false)
        assert!(!delete_session_file_with_root(
            &local_sess.to_string_lossy(),
            Some(&pi_root),
            Some(&registered),
        )
        .unwrap());

        // Symlink inside sessions dir is unlinked directly without deleting its target
        #[cfg(unix)]
        {
            let link_path = local_dir.join("linked.jsonl");
            std::os::unix::fs::symlink(&outside_jsonl, &link_path).unwrap();
            assert!(delete_session_file_with_root(
                &link_path.to_string_lossy(),
                Some(&pi_root),
                Some(&registered),
            )
            .unwrap());
            assert!(fs::symlink_metadata(&link_path).is_err());
            assert!(outside_jsonl.exists(), "symlink target must not be deleted");
        }

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn updated_at_sort_key_orders_just_now_iso8601_and_epoch_chronologically() {
        let mut samples = vec![
            ("epoch-2001", "999999999"),
            ("iso-utc-older", "2024-01-01T00:00:00Z"),
            ("epoch-2023", "1700000000"),
            ("iso-offset-earlier", "2026-01-01T01:00:00+02:00"),
            ("iso-utc-later", "2026-01-01T00:30:00Z"),
            ("just-now", "Just now"),
        ];
        samples.sort_by(|a, b| updated_at_sort_key(b.1).cmp(&updated_at_sort_key(a.1)));
        let ordered: Vec<&str> = samples.into_iter().map(|(label, _)| label).collect();
        assert_eq!(
            ordered,
            vec![
                "just-now",
                "iso-utc-later",
                "iso-offset-earlier",
                "iso-utc-older",
                "epoch-2023",
                "epoch-2001",
            ]
        );
    }
}
