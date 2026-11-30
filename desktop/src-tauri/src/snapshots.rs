use crate::fs_util::{
    atomic_write_bytes, atomic_write_bytes_with_tmp, default_verity_home, read_json_or_default,
};
use crate::projects::normalize_project_path;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsString;
use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};
use verity_core::restore_policy::{
    classify_restore_entry, collect_ancestors as collect_ancestor_strings, is_legacy_checkpoint,
    paths_overlap, resolved_session_id, select_checkpoint_index, CheckpointCandidate,
    CheckpointMatch, RestoreDiffStatus, RestoreEntryAction,
};
use verity_core::types::{sha256_bytes, CommitOid, RelPath, TypeError};

static SNAPSHOT_GIT_LOCK: Mutex<()> = Mutex::new(());
static CHECKPOINT_TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

const SHADOW_GIT_EXCLUDE: &str = ".git/\ntarget/\nnode_modules/\n.worktrees/\ndist/\n";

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
    if cfg!(windows) {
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

fn git_output(
    shadow_git_dir: Option<&Path>,
    work_tree: Option<&Path>,
    args: &[&str],
) -> Result<Output, String> {
    let mut cmd = clean_git_command();
    if let Some(d) = shadow_git_dir {
        cmd.arg("--git-dir").arg(d);
    }
    if let Some(w) = work_tree {
        cmd.arg("--work-tree").arg(w);
    }
    cmd.args(args)
        .output()
        .map_err(|e| format!("failed to execute git {}: {e}", args.join(" ")))
}

fn run_git(
    shadow_git_dir: Option<&Path>,
    work_tree: Option<&Path>,
    args: &[&str],
) -> Result<Vec<u8>, String> {
    let out = git_output(shadow_git_dir, work_tree, args)?;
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
        let out = clean_git_command()
            .args(["init", "--bare"])
            .arg(&shadow)
            .output()
            .map_err(|e| format!("failed to execute git init --bare: {e}"))?;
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

#[derive(Serialize, Deserialize)]
enum FrozenIgnore {
    V1(FrozenIgnoreV1),
}

fn read_frozen_ignore<'de, D: serde::Deserializer<'de>>(
    input: D,
) -> Result<FrozenIgnore, D::Error> {
    FrozenIgnore::deserialize(input).map_err(|error| {
        serde::de::Error::custom(format!(
            "expected versioned Git ignore witnesses (V1): {error}"
        ))
    })
}

#[derive(Serialize, Deserialize)]
struct FrozenIgnoreV1 {
    settings: IgnoreSettings,
    probes: Vec<IgnoreProbe>,
}

#[derive(PartialEq, Eq, Serialize, Deserialize)]
struct IgnoreSettings {
    global: GlobalIgnoreSetting,
    ignore_case: Option<String>,
}

#[derive(PartialEq, Eq, Serialize, Deserialize)]
enum GlobalIgnoreSetting {
    Configured(OsString),
    Default(OsString),
}

impl IgnoreSettings {
    fn read(shadow: &Path, project: &Path) -> Result<Self, String> {
        let config = |args: &[&str]| {
            let out = git_output(Some(shadow), Some(project), args)?;
            match out.status.code() {
                Some(0) => String::from_utf8(out.stdout)
                    .map(|value| Some(value.trim_end_matches('\0').to_owned()))
                    .map_err(|e| format!("read Git ignore configuration: {e}")),
                Some(1) => Ok(None),
                _ => Err(format!(
                    "read Git ignore configuration: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                )),
            }
        };
        let global = match config(&["config", "--null", "--path", "--get", "core.excludesFile"])? {
            Some(value) => GlobalIgnoreSetting::Configured(value.into()),
            None => GlobalIgnoreSetting::Default(
                match std::env::var_os("XDG_CONFIG_HOME").filter(|dir| !dir.is_empty()) {
                    Some(dir) => PathBuf::from(dir).join("git/ignore").into_os_string(),
                    None => OsString::from(
                        config(&[
                            "-c",
                            "verity.defaultExclude=~/.config/git/ignore",
                            "config",
                            "--null",
                            "--path",
                            "--get",
                            "verity.defaultExclude",
                        ])?
                        .ok_or("missing default Git ignore path")?,
                    ),
                },
            ),
        };
        Ok(Self {
            global,
            ignore_case: config(&["config", "--null", "--bool", "--get", "core.ignoreCase"])?,
        })
    }
}

#[derive(Serialize, Deserialize)]
struct IgnoreProbe {
    path: OsString,
    expected: IgnoreObservation,
}

#[derive(Serialize, Deserialize)]
enum IgnoreObservation {
    Owned(String),
    Absent,
    Directory,
    Blocker,
    Redirect(OsString),
    RulesDigest(String),
}

// Each probe uses the route after expanding the links seen at preflight.
// In particular, a replacement link in an owned parent cannot redirect a probe.
fn ignore_entry(path: &Path) -> Result<Option<fs::Metadata>, String> {
    let parents: Vec<_> = path.ancestors().skip(1).collect();
    for parent in parents.into_iter().rev() {
        if !meta_opt(parent, "inspect Git ignore ancestor")?.is_some_and(|m| is_real_dir(&m)) {
            return Ok(None);
        }
    }
    meta_opt(path, "inspect Git ignore entry")
}

fn ignore_redirect(path: &Path) -> Result<OsString, String> {
    fs::read_link(path)
        .map(PathBuf::into_os_string)
        .map_err(|e| format!("read Git ignore redirect '{}': {e}", path.display()))
}

fn ignore_digest(path: &Path) -> Result<String, String> {
    let bytes =
        fs::read(path).map_err(|e| format!("read Git ignore file '{}': {e}", path.display()))?;
    Ok(sha256_hex(&bytes))
}

fn ignore_named_entry(path: &Path) -> Result<PathBuf, String> {
    #[cfg(windows)]
    let named = windows_restore::named_entry(path);
    #[cfg(not(windows))]
    let named = fs::canonicalize(path.parent().unwrap())
        .map(|parent| parent.join(path.file_name().unwrap()));
    named.map_err(|e| format!("identify Git ignore entry '{}': {e}", path.display()))
}

fn ignore_owned_entries<'a>(
    project: &Path,
    identities: impl Iterator<Item = (&'a String, &'a RestoreIdentity)>,
) -> Result<HashMap<PathBuf, &'a str>, String> {
    identities
        .filter(|(_, identity)| **identity != RestoreIdentity::Missing)
        .map(|(key, _)| {
            let path = project.join(validate_rel_path(key)?);
            Ok((ignore_named_entry(&path)?, key.as_str()))
        })
        .collect()
}

struct IgnoreCapture<'a> {
    project: &'a Path,
    planned_dirs: HashSet<String>,
    owned: HashMap<PathBuf, &'a str>,
    probes: Vec<IgnoreProbe>,
}

impl IgnoreCapture<'_> {
    fn walk(
        &mut self,
        mut at: PathBuf,
        path: &Path,
        terminal: bool,
        links_left: &mut u8,
    ) -> Result<Option<PathBuf>, String> {
        let mut components = path.components();
        while let Some(component) = components.next() {
            match component {
                Component::ParentDir => {
                    at.pop();
                }
                Component::Normal(name) => {
                    at.push(name);
                    let entry = ignore_entry(&at)?;
                    let remaining = components.as_path();
                    let last = terminal && remaining.as_os_str().is_empty();
                    let redirect = match &entry {
                        Some(meta) if meta.is_symlink() => Some(ignore_redirect(&at)?),
                        _ => None,
                    };
                    let owned = match &entry {
                        Some(_) => self.owned.get(&ignore_named_entry(&at)?).copied(),
                        None => None,
                    };
                    let expected = match (&entry, owned, &redirect) {
                        (_, Some(key), _) => IgnoreObservation::Owned(key.into()),
                        (_, _, Some(target)) => IgnoreObservation::Redirect(target.clone()),
                        (None, _, _) => IgnoreObservation::Absent,
                        (Some(meta), _, _) if is_real_dir(meta) => IgnoreObservation::Directory,
                        (Some(meta), _, _) if last && meta.is_file() => {
                            IgnoreObservation::RulesDigest(ignore_digest(&at)?)
                        }
                        (Some(_), _, _) if last => {
                            return Err(format!(
                                "unsupported Git ignore file type at '{}'",
                                at.display()
                            ))
                        }
                        _ => IgnoreObservation::Blocker,
                    };
                    self.probes.push(IgnoreProbe {
                        path: at.clone().into_os_string(),
                        expected,
                    });
                    let planned_dir = owned.is_some_and(|key| self.planned_dirs.contains(key));
                    if let Some(target) = redirect {
                        if planned_dir && !remaining.as_os_str().is_empty() {
                            // This route is dormant until the plan replaces the link with a directory.
                            let mut remaining_links = *links_left;
                            self.walk(at.clone(), remaining, terminal, &mut remaining_links)?;
                        }
                        *links_left = links_left
                            .checked_sub(1)
                            .ok_or("too many Git ignore redirects")?;
                        at.pop();
                        let Some(target) = self.walk(at, Path::new(&target), last, links_left)?
                        else {
                            return Ok(None);
                        };
                        at = target;
                    } else if !entry.as_ref().is_some_and(is_real_dir)
                        && !planned_dir
                        && !(entry.is_none() && self.may_create_missing_dir(&at))
                    {
                        return Ok(None);
                    }
                }
                _ => at.push(component.as_os_str()),
            }
        }
        Ok(Some(at))
    }

    fn may_create_missing_dir(&self, path: &Path) -> bool {
        if cfg!(windows) {
            // A missing Windows name cannot yet be bound to a differently spelled plan path.
            return !self.planned_dirs.is_empty();
        }
        path.strip_prefix(self.project)
            .ok()
            .and_then(Path::to_str)
            .is_some_and(|key| self.planned_dirs.contains(key))
    }
}

fn global_ignore_path(project: &Path, configured: &Path) -> Result<PathBuf, String> {
    // check-ignore sets its working directory to the Git worktree.
    #[cfg(windows)]
    let configured = {
        use std::path::Prefix::{Disk, VerbatimDisk};
        let mut parts = configured.components();
        match (parts.next(), project.components().next()) {
            (Some(Component::Prefix(input)), Some(Component::Prefix(cwd)))
                if !configured.has_root()
                    && matches!((input.kind(), cwd.kind()),
                        (Disk(a), Disk(b) | VerbatimDisk(b)) if a.eq_ignore_ascii_case(&b)) =>
            {
                parts.as_path()
            }
            _ => configured,
        }
    };
    std::path::absolute(project.join(configured))
        .map_err(|e| format!("anchor Git ignore path: {e}"))
}

impl FrozenIgnoreV1 {
    fn capture(
        shadow: &Path,
        project: &Path,
        identities: &BTreeMap<String, RestoreIdentity>,
        edits: &[RestoreEdit],
    ) -> Result<Self, String> {
        let settings = IgnoreSettings::read(shadow, project)?;
        let (GlobalIgnoreSetting::Configured(global) | GlobalIgnoreSetting::Default(global)) =
            &settings.global;
        let mut capture = IgnoreCapture {
            project,
            planned_dirs: edits
                .iter()
                .filter_map(|edit| match edit {
                    RestoreEdit::MakeDir(path) => Some(fs_key(path)),
                    _ => None,
                })
                .collect(),
            owned: ignore_owned_entries(project, identities.iter())?,
            probes: Vec::new(),
        };
        let exclude = std::path::absolute(shadow.join("info/exclude"))
            .map_err(|e| format!("anchor shadow Git ignore path: {e}"))?;
        capture.walk(PathBuf::new(), &exclude, true, &mut 40)?;
        if !global.is_empty() {
            let global = global_ignore_path(project, Path::new(global))?;
            capture.walk(PathBuf::new(), &global, true, &mut 40)?;
        }
        Ok(Self {
            settings,
            probes: capture.probes,
        })
    }

    fn verify<'a>(
        &self,
        shadow: &Path,
        project: &Path,
        identities: impl Iterator<Item = (&'a String, &'a RestoreIdentity)>,
    ) -> Result<(), String> {
        let conflict =
            || "interrupted restore conflicts with changes to Git ignore configuration".to_owned();
        if self.settings != IgnoreSettings::read(shadow, project)? {
            return Err(conflict());
        }
        let owned = ignore_owned_entries(project, identities)?;
        for IgnoreProbe { path, expected } in &self.probes {
            use IgnoreObservation::*;
            let path = Path::new(path);
            let entry = ignore_entry(path)?;
            let matches = match (expected, entry) {
                (Owned(key), Some(_)) => {
                    owned.get(&ignore_named_entry(path)?) == Some(&key.as_str())
                }
                (Owned(key), None) => !owned.values().any(|live| *live == key),
                (Absent, Some(_)) => owned.contains_key(&ignore_named_entry(path)?),
                (Absent, None) => true,
                (Directory, Some(meta)) => is_real_dir(&meta),
                (Blocker, Some(meta)) => !meta.is_dir() && !meta.is_symlink(),
                (Redirect(target), Some(meta)) if meta.is_symlink() => {
                    ignore_redirect(path)? == *target
                }
                (RulesDigest(digest), Some(meta)) if meta.is_file() && !meta.is_symlink() => {
                    ignore_digest(path)? == *digest
                }
                _ => false,
            };
            if !matches {
                return Err(conflict());
            }
        }
        Ok(())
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

    let mut edits = Vec::new();
    for (rel, buf) in &plan.removals {
        let keep_dir = plan.restores_ancestors.contains(&fs_key(rel));
        edits.push(RestoreEdit::Remove {
            path: rel.clone(),
            keep_dir,
        });
        if meta_opt(&project.join(buf), "inspect restore removal")?
            .is_some_and(|meta| !keep_dir || !is_real_dir(&meta))
        {
            for (ancestor, _) in collect_ancestors(rel).into_iter().rev() {
                edits.push(RestoreEdit::Prune {
                    path: ancestor,
                    required: false,
                });
            }
        }
    }
    for (rel, _, _) in &plan.restores {
        for (ancestor, _) in collect_ancestors(rel) {
            edits.push(RestoreEdit::MakeDir(ancestor));
        }
        edits.push(RestoreEdit::Prune {
            path: rel.clone(),
            required: true,
        });
        edits.push(RestoreEdit::Checkout(rel.clone()));
    }
    if !edits.is_empty() {
        RestoreJournal::start(project, shadow, plan.tree_oid, edits)?;
    }
    Ok(plan.ordered_files)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
enum RestoreIdentity {
    Missing,
    Directory {
        created: Option<i128>,
        #[cfg(unix)]
        inode: (u64, u64),
    },
    File {
        digest: String,
        modified: i128,
        mode: u32,
    },
    Link {
        target: PathBuf,
        modified: i128,
    },
}

impl RestoreIdentity {
    fn read(root: &Path, relative: &str) -> Result<Self, String> {
        let path = root.join(validate_rel_path(relative)?);
        for (_, ancestor) in collect_ancestors(relative) {
            if !meta_opt(&root.join(ancestor), "inspect restore ancestor")?
                .is_some_and(|m| is_real_dir(&m))
            {
                return Ok(Self::Missing);
            }
        }
        Self::inspect(&path)
    }

    fn is_dir(&self) -> bool {
        matches!(self, Self::Directory { .. })
    }

    fn timestamp(time: SystemTime) -> i128 {
        match time.duration_since(UNIX_EPOCH) {
            Ok(duration) => duration.as_nanos() as i128,
            Err(before_epoch) => -(before_epoch.duration().as_nanos() as i128),
        }
    }

    fn inspect(path: &Path) -> Result<Self, String> {
        let context = format!("inspect restore path {}", path.display());
        let Some(meta) = meta_opt(path, &context)? else {
            return Ok(Self::Missing);
        };
        if is_real_dir(&meta) {
            return Ok(Self::Directory {
                created: meta.created().ok().map(Self::timestamp),
                #[cfg(unix)]
                inode: {
                    use std::os::unix::fs::MetadataExt;
                    (meta.dev(), meta.ino())
                },
            });
        }
        let modified = Self::timestamp(meta.modified().map_err(|e| format!("{context}: {e}"))?);
        if meta.file_type().is_symlink() {
            let target = fs::read_link(path).map_err(|e| format!("{context}: {e}"))?;
            return Ok(Self::Link { target, modified });
        }
        if !meta.is_file() {
            return Err(format!("{context}: unsupported file type"));
        }
        #[cfg(unix)]
        let mode = {
            use std::os::unix::fs::PermissionsExt;
            meta.permissions().mode()
        };
        #[cfg(not(unix))]
        let mode = u32::from(meta.permissions().readonly());
        let bytes = fs::read(path).map_err(|e| format!("{context}: {e}"))?;
        Ok(Self::File {
            digest: sha256_hex(&bytes),
            modified,
            mode,
        })
    }
}

#[derive(Debug, Serialize, Deserialize)]
enum RestoreEdit {
    Remove { path: String, keep_dir: bool },
    Prune { path: String, required: bool },
    MakeDir(String),
    Checkout(String),
}

impl RestoreEdit {
    fn path(&self) -> &str {
        match self {
            Self::Remove { path, .. }
            | Self::Prune { path, .. }
            | Self::MakeDir(path)
            | Self::Checkout(path) => path,
        }
    }

    fn affects_file(&self) -> bool {
        matches!(self, Self::Remove { .. } | Self::Checkout(_))
    }
}

#[derive(Serialize, Deserialize)]
struct RestoreJournal {
    project: PathBuf,
    tree: String,
    nonce: String,
    edits: Vec<RestoreEdit>,
    expected: BTreeMap<String, RestoreIdentity>,
    #[serde(deserialize_with = "read_frozen_ignore")]
    ignore_inputs: FrozenIgnore,
    next: usize,
    // The atomic change at next can be on either side of the persisted prefix.
    pending: Option<RestoreIdentity>,
}

impl RestoreJournal {
    fn path(shadow: &Path) -> PathBuf {
        shadow.with_file_name("restore.journal")
    }

    fn start(
        project: &Path,
        shadow: &Path,
        tree: String,
        edits: Vec<RestoreEdit>,
    ) -> Result<(), String> {
        let mut expected = BTreeMap::new();
        for edit in &edits {
            let path = edit.path();
            let ancestors = collect_ancestor_strings(path);
            let ignores = edit.affects_file().then(|| {
                [".gitignore".to_owned()].into_iter().chain(
                    ancestors
                        .iter()
                        .map(|ancestor| format!("{ancestor}/.gitignore")),
                )
            });
            for name in ancestors
                .iter()
                .cloned()
                .chain([path.to_owned()])
                .chain(ignores.into_iter().flatten())
            {
                if let std::collections::btree_map::Entry::Vacant(entry) =
                    expected.entry(fs_key(&name))
                {
                    entry.insert(RestoreIdentity::read(project, &name)?);
                }
            }
        }
        let nonce = format!(
            "{:x}{:x}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_err(|e| e.to_string())?
                .as_nanos()
        );
        let ignore_inputs =
            FrozenIgnore::V1(FrozenIgnoreV1::capture(shadow, project, &expected, &edits)?);
        let journal = Self {
            project: project.to_path_buf(),
            tree,
            nonce,
            edits,
            expected,
            ignore_inputs,
            next: 0,
            pending: None,
        };
        journal.persist(shadow)?;
        #[cfg(test)]
        tests::restore_boundary("prepared");
        journal.run(shadow)
    }

    fn persist(&self, shadow: &Path) -> Result<(), String> {
        let payload =
            serde_json::to_vec(self).map_err(|e| format!("serialize restore journal: {e}"))?;
        let mut record = sha256_hex(&payload).into_bytes();
        record.push(b'\n');
        record.extend(payload);
        atomic_write_bytes(&Self::path(shadow), &record, true)
            .map_err(|e| format!("persist restore journal: {e}"))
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
        let mut journal: Self =
            serde_json::from_slice(payload).map_err(|e| format!("invalid restore journal: {e}"))?;
        let active = journal
            .edits
            .get(journal.next)
            .ok_or("invalid restore journal cursor")?;
        if journal.project != project
            || journal.nonce.is_empty()
            || !journal.nonce.bytes().all(|ch| ch.is_ascii_hexdigit())
        {
            return Err("invalid restore journal project or nonce".into());
        }
        verify_tree_exists(shadow, &validate_tree_oid(&journal.tree)?)?;
        for edit in &journal.edits {
            let path = edit.path();
            validate_rel_path(path)?;
            if !journal.expected.contains_key(&fs_key(path)) {
                return Err("restore journal is missing an affected path".into());
            }
        }
        let active_key = fs_key(active.path());
        let mut applied = false;
        for (path, expected) in &journal.expected {
            let actual = RestoreIdentity::read(project, path)?;
            if &actual != expected {
                if *path == active_key && journal.pending.as_ref() == Some(&actual) {
                    applied = true;
                } else {
                    return Err(format!(
                        "interrupted restore conflicts with changes at '{path}'"
                    ));
                }
            }
        }
        if let RestoreEdit::Checkout(path) = active {
            if journal.pending.as_ref() == journal.expected.get(&active_key) {
                let (stage, _) = journal.stage(path)?;
                applied = match meta_opt(&stage, "inspect restore staging directory")? {
                    Some(meta) if is_real_dir(&meta) => {
                        RestoreIdentity::read(&stage, path)? == RestoreIdentity::Missing
                    }
                    Some(_) => return Err("restore staging path is not a directory".into()),
                    None => true,
                };
            }
        }
        let FrozenIgnore::V1(inputs) = &journal.ignore_inputs;
        inputs.verify(
            shadow,
            project,
            journal.expected.iter().map(|(path, expected)| {
                let identity = if applied && *path == active_key {
                    journal.pending.as_ref().unwrap()
                } else {
                    expected
                };
                (path, identity)
            }),
        )?;
        let known = journal
            .edits
            .iter()
            .flat_map(|edit| {
                collect_ancestor_strings(edit.path())
                    .into_iter()
                    .chain([edit.path().to_owned()])
            })
            .map(|path| fs_key(&path))
            .collect();
        for (index, edit) in journal.edits.iter().enumerate().skip(journal.next) {
            if applied && index == journal.next {
                continue;
            }
            let path = edit.path();
            let key = fs_key(path);
            let current = if applied && key == active_key {
                journal.pending.as_ref().unwrap()
            } else {
                &journal.expected[&key]
            };
            if matches!(
                edit,
                RestoreEdit::Remove {
                    keep_dir: false,
                    ..
                } | RestoreEdit::Prune { required: true, .. }
            ) && current.is_dir()
            {
                check_dir_all_descendants_removable(
                    &project.join(validate_rel_path(edit.path())?),
                    edit.path(),
                    &known,
                    true,
                )?;
            }
        }
        if applied {
            journal.advance()?;
        }
        journal.run(shadow)
    }

    fn stage(&self, path: &str) -> Result<(PathBuf, PathBuf), String> {
        let relative = validate_rel_path(path)?;
        let parent = relative.parent().ok_or("restore path has no parent")?;
        let stage = self
            .project
            .join(parent)
            .join(format!(".verity-restore-{}-{}", self.nonce, self.next));
        let output = stage.join(relative);
        Ok((stage, output))
    }

    fn prepare(&self, shadow: &Path, edit: &RestoreEdit) -> Result<RestoreIdentity, String> {
        let path = edit.path();
        let (stage, _) = self.stage(path)?;
        match meta_opt(&stage, "inspect restore staging directory")? {
            Some(meta) if is_real_dir(&meta) => {}
            Some(_) => return Err("restore staging path is not a directory".into()),
            None => fs::create_dir(&stage)
                .map_err(|e| format!("create restore staging directory: {e}"))?,
        }
        if matches!(edit, RestoreEdit::MakeDir(_)) {
            if fs::read_dir(&stage)
                .map_err(|e| format!("inspect staged directory: {e}"))?
                .next()
                .is_some()
            {
                return Err("staged restore directory is not empty".into());
            }
            return RestoreIdentity::inspect(&stage);
        }

        check_ancestors_no_symlink(&stage, path)?;
        run_git(
            Some(shadow),
            Some(&self.project),
            &[
                "--literal-pathspecs",
                "restore",
                "--staged",
                "--source",
                &self.tree,
                "--",
                path,
            ],
        )?;
        let prefix = stage
            .strip_prefix(&self.project)
            .map_err(|e| e.to_string())?;
        let prefix = format!("--prefix={}/", prefix.to_string_lossy().replace('\\', "/"));
        // Git can outlive its caller. A later process must never install an
        // output file that an interrupted checkout may still be writing.
        let in_flight = stage.with_extension("git-running");
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&in_flight)
            .map_err(|e| format!("cannot establish exclusive restore staging for '{path}': {e}"))?;
        #[cfg(test)]
        tests::restore_boundary("staging");
        let checkout = run_git(
            Some(shadow),
            Some(&self.project),
            &[
                "--literal-pathspecs",
                "checkout-index",
                "--force",
                &prefix,
                "--",
                path,
            ],
        );
        fs::remove_file(&in_flight).map_err(|e| format!("retire checkout staging marker: {e}"))?;
        checkout?;
        let after = RestoreIdentity::read(&stage, path)?;
        if !matches!(
            after,
            RestoreIdentity::File { .. } | RestoreIdentity::Link { .. }
        ) {
            return Err(format!("checkout did not stage a file at '{path}'"));
        }
        Ok(after)
    }

    fn advance(&mut self) -> Result<(), String> {
        let edit = &self.edits[self.next];
        if let RestoreEdit::MakeDir(path) = edit {
            let (stage, _) = self.stage(path)?;
            if meta_opt(&stage, "inspect staged directory")?.is_some() {
                return Err(format!(
                    "unexpected staged directory at '{}'",
                    stage.display()
                ));
            }
        }
        if let RestoreEdit::Checkout(path) = edit {
            let (stage, output) = self.stage(path)?;
            if let Some(meta) = meta_opt(&stage, "inspect restore staging directory")? {
                if !is_real_dir(&meta) {
                    return Err("restore staging path is not a directory".into());
                }
                check_ancestors_no_symlink(&stage, path)?;
                if RestoreIdentity::read(&stage, path)? != RestoreIdentity::Missing {
                    return Err(format!("unexpected staged file at '{}'", output.display()));
                }
                let mut dir = output.parent().unwrap();
                loop {
                    if meta_opt(dir, "inspect restore staging directory")?.is_some() {
                        fs::remove_dir(dir)
                            .map_err(|e| format!("clean up restore staging directory: {e}"))?;
                    }
                    if dir == stage {
                        break;
                    }
                    dir = dir.parent().unwrap();
                }
            }
        }
        self.expected
            .insert(fs_key(edit.path()), self.pending.take().unwrap());
        self.next += 1;
        Ok(())
    }

    fn run(mut self, shadow: &Path) -> Result<(), String> {
        use RestoreIdentity::Missing;
        while let Some(edit) = self.edits.get(self.next) {
            let path = edit.path();
            let key = fs_key(path);
            let before = &self.expected[&key];
            let full = self.project.join(validate_rel_path(path)?);
            if RestoreIdentity::read(&self.project, path)? != *before {
                return Err(format!("restore path '{path}' changed during restore"));
            }
            check_ancestors_no_symlink(&self.project, path)?;
            if matches!(
                edit,
                RestoreEdit::Prune {
                    required: false,
                    ..
                }
            ) && before.is_dir()
                && fs::read_dir(&full)
                    .map_err(|e| format!("inspect restore directory '{path}': {e}"))?
                    .next()
                    .is_some()
            {
                self.pending = None;
                self.next += 1;
                continue;
            }
            if self.pending.is_none() {
                let after = match edit {
                    RestoreEdit::Remove { keep_dir: true, .. } if before.is_dir() => before.clone(),
                    RestoreEdit::Remove { .. } => Missing,
                    RestoreEdit::Prune { .. } if before.is_dir() => Missing,
                    RestoreEdit::Prune { .. } => before.clone(),
                    RestoreEdit::MakeDir(_) if before.is_dir() => before.clone(),
                    RestoreEdit::MakeDir(_) if *before != Missing => {
                        return Err(format!("restore directory path '{path}' is occupied"));
                    }
                    RestoreEdit::MakeDir(_) | RestoreEdit::Checkout(_) => {
                        self.prepare(shadow, edit)?
                    }
                };
                // Checkout always installs the prepared file, even if its identity matches.
                if after == *before && !matches!(edit, RestoreEdit::Checkout(_)) {
                    self.next += 1;
                    continue;
                }
                self.pending = Some(after);
                self.persist(shadow)?;
            }

            #[cfg(test)]
            tests::restore_boundary("before");
            match edit {
                RestoreEdit::Checkout(_) | RestoreEdit::MakeDir(_) => {
                    let (stage, output) = self.stage(path)?;
                    let (identity, source) = if matches!(edit, RestoreEdit::Checkout(_))
                        && meta_opt(&stage, "inspect restore staging directory")?
                            .is_some_and(|m| is_real_dir(&m))
                    {
                        (RestoreIdentity::read(&stage, path)?, output)
                    } else if matches!(edit, RestoreEdit::MakeDir(_)) {
                        let identity = RestoreIdentity::inspect(&stage)?;
                        if !identity.is_dir()
                            || fs::read_dir(&stage)
                                .map_err(|e| format!("inspect staged directory: {e}"))?
                                .next()
                                .is_some()
                        {
                            return Err("staged restore directory is not empty".into());
                        }
                        (identity, stage)
                    } else {
                        return Err(format!("restore staging directory changed for '{path}'"));
                    };
                    if Some(&identity) != self.pending.as_ref() {
                        return Err(format!("restore staging path changed for '{path}'"));
                    }
                    if RestoreIdentity::read(&self.project, path)? != *before {
                        return Err(format!("restore path '{path}' changed during checkout"));
                    }
                    check_ancestors_no_symlink(&self.project, path)?;
                    #[cfg(windows)]
                    if matches!(before, RestoreIdentity::File { mode: 1, .. }) {
                        windows_restore::replace_readonly(&source, &full)
                    } else {
                        fs::rename(source, &full)
                    }
                    #[cfg(not(windows))]
                    fs::rename(source, &full)
                }
                _ if before.is_dir() => fs::remove_dir(&full),
                #[cfg(windows)]
                _ if matches!(before, RestoreIdentity::File { mode: 1, .. }) => {
                    windows_restore::remove_readonly(&full)
                }
                _ => fs::remove_file(&full),
            }
            .map_err(|e| format!("apply restore at '{path}': {e}"))?;
            #[cfg(test)]
            tests::restore_boundary("after");
            self.advance()?;
        }
        fs::remove_file(Self::path(shadow)).map_err(|e| format!("remove restore journal: {e}"))
    }
}

#[cfg(windows)]
mod windows_restore {
    use std::ffi::{c_void, OsString};
    use std::fs::{File, OpenOptions};
    use std::io;
    use std::mem::{offset_of, size_of, size_of_val};
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::{AsRawHandle, RawHandle};
    use std::path::{Path, PathBuf};
    use std::ptr;

    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const DELETE: u32 = 0x0001_0000;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const FILE_DISPOSITION_INFO_EX: i32 = 21;
    const FILE_RENAME_INFO_EX: i32 = 22;
    const FILE_DISPOSITION_DELETE_POSIX_IGNORE_READONLY: u32 = 0x1 | 0x2 | 0x10;
    const FILE_RENAME_REPLACE_IGNORE_READONLY: u32 = 0x1 | 0x40;

    #[repr(C)]
    struct FileRenameInfo {
        flags: u32,
        root: RawHandle,
        name_len: u32,
        name: [u16; 0],
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetFinalPathNameByHandleW(file: RawHandle, path: *mut u16, size: u32, flags: u32)
            -> u32;
        fn SetFileInformationByHandle(
            file: RawHandle,
            class: i32,
            info: *const c_void,
            size: u32,
        ) -> i32;
    }

    pub(super) fn named_entry(path: &Path) -> io::Result<PathBuf> {
        let file = OpenOptions::new()
            .access_mode(0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)?;
        let mut name = vec![0u16; 256];
        loop {
            // SAFETY: The handle remains open and the writable buffer holds size UTF-16 units.
            let len = unsafe {
                GetFinalPathNameByHandleW(
                    file.as_raw_handle(),
                    name.as_mut_ptr(),
                    name.len() as u32,
                    0,
                )
            } as usize;
            if len == 0 {
                return Err(io::Error::last_os_error());
            }
            if len < name.len() {
                return Ok(PathBuf::from(OsString::from_wide(&name[..len])));
            }
            name.resize(len, 0);
        }
    }

    fn open_for_delete(path: &Path) -> io::Result<File> {
        OpenOptions::new()
            .access_mode(DELETE)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)
    }

    pub(super) fn remove_readonly(path: &Path) -> io::Result<()> {
        let file = open_for_delete(path)?;
        let flags = FILE_DISPOSITION_DELETE_POSIX_IGNORE_READONLY;
        // SAFETY: The live handle and DWORD match FILE_DISPOSITION_INFO_EX.
        let deleted = unsafe {
            SetFileInformationByHandle(
                file.as_raw_handle(),
                FILE_DISPOSITION_INFO_EX,
                ptr::from_ref(&flags).cast(),
                size_of_val(&flags) as u32,
            )
        };
        if deleted == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub(super) fn replace_readonly(source: &Path, destination: &Path) -> io::Result<()> {
        let file = open_for_delete(source)?;
        let name: Vec<u16> = destination.as_os_str().encode_wide().collect();
        let name_bytes = size_of_val(name.as_slice());
        let name_offset = offset_of!(FileRenameInfo, name);
        let size = name_offset + name_bytes + size_of::<u16>();
        let mut buffer = vec![0usize; size.div_ceil(size_of::<usize>())];
        let header = buffer.as_mut_ptr().cast::<FileRenameInfo>();
        // SAFETY: The buffer is aligned for the C header and includes the UTF-16 tail and NUL.
        let renamed = unsafe {
            ptr::addr_of_mut!((*header).flags).write(FILE_RENAME_REPLACE_IGNORE_READONLY);
            ptr::addr_of_mut!((*header).name_len).write(name_bytes as u32);
            ptr::copy_nonoverlapping(
                name.as_ptr(),
                header.cast::<u8>().add(name_offset).cast(),
                name.len(),
            );
            SetFileInformationByHandle(
                file.as_raw_handle(),
                FILE_RENAME_INFO_EX,
                header.cast(),
                size as u32,
            )
        };
        if renamed == 0 {
            return Err(io::Error::last_os_error());
        }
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
    let project = normalize_project_path(project_dir);
    RestoreJournal::recover(&project, &shadow_git_dir_for_project(&project))?;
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
    use std::thread;
    use std::time::Duration;

    pub(crate) static TEST_ENV_LOCK: Mutex<()> = Mutex::new(());
    static TEST_DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

    pub(crate) struct TestEnv {
        pub(crate) root: PathBuf,
        pub(crate) project: PathBuf,
        prev_vh: Option<String>,
        _lock: std::sync::MutexGuard<'static, ()>,
    }

    impl TestEnv {
        pub(crate) fn new(prefix: &str, init_git: bool) -> Self {
            let lock = TEST_ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
            let n = TEST_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
            let ts = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            let root = env::temp_dir().join(format!(
                "verity-snap-{prefix}-{}-{ts}-{n}",
                std::process::id()
            ));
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

    impl TestEnv {
        fn set_restore_exclude(&self, shadow: &Path, path: &str) {
            run_git(
                Some(shadow),
                Some(&self.project),
                &["config", "core.excludesFile", path],
            )
            .unwrap();
        }

        fn assert_ignore_refusal(&self, journal: &Path, record: &[u8]) {
            let error = load_checkpoint_store(&self.project).unwrap_err();
            assert!(error.contains("Git ignore configuration"), "{error}");
            assert_eq!(fs::read(journal).unwrap(), record);
            assert_eq!(self.read("z.txt"), "before");
            assert_eq!(self.read("sibling.txt"), "untouched");
        }
    }

    #[test]
    fn recovery_distinguishes_restored_ignore_rules_from_external_rules() {
        let env = TestEnv::new("restore-ignore-policy", false);
        env.write("sub/z.txt", "checkpoint");
        env.capture();
        env.write(".gitignore", "z.txt\n");
        let checkpoint = env.capture();
        env.write(".gitignore", "# z.txt is visible\n");
        env.write("sub/z.txt", "before");
        let exclude = env.root.join("global-ignore");
        let other_exclude = env.root.join("other-ignore");
        fs::write(&exclude, "").unwrap();
        fs::write(&other_exclude, "").unwrap();
        #[cfg(unix)]
        let configured = {
            let alias = env.root.join("ignore-link");
            std::os::unix::fs::symlink(&exclude, &alias).unwrap();
            alias
        };
        #[cfg(not(unix))]
        let configured = exclude.clone();
        let shadow = shadow_git_dir_for_project(&env.project);
        let set_exclude = |path: &Path| {
            run_git(
                Some(&shadow),
                Some(&env.project),
                &["config", "core.excludesFile", path.to_str().unwrap()],
            )
            .unwrap();
        };
        set_exclude(&configured);

        interrupt_restore(&env, "revert", &checkpoint, "after", 0);
        assert_eq!(env.read(".gitignore"), "z.txt\n");
        assert_eq!(env.read("sub/z.txt"), "before");
        env.write("sub/.gitignore", "z.txt\n");
        let error = recover_project_restore(&env.project).unwrap_err();
        assert!(error.contains("sub/.gitignore"), "{error}");
        assert_eq!(env.read("sub/z.txt"), "before");
        env.rm("sub/.gitignore");

        fs::write(&exclude, "z.txt\n").unwrap();
        let error = recover_project_restore(&env.project).unwrap_err();
        assert!(error.contains("Git ignore configuration"), "{error}");
        assert_eq!(env.read("sub/z.txt"), "before");
        fs::write(&exclude, "").unwrap();
        set_exclude(&other_exclude);
        let error = recover_project_restore(&env.project).unwrap_err();
        assert!(error.contains("Git ignore configuration"), "{error}");
        assert_eq!(env.read("sub/z.txt"), "before");
        set_exclude(&configured);
        #[cfg(unix)]
        {
            fs::remove_file(&configured).unwrap();
            std::os::unix::fs::symlink(&other_exclude, &configured).unwrap();
            let error = recover_project_restore(&env.project).unwrap_err();
            assert!(error.contains("Git ignore configuration"), "{error}");
            assert_eq!(env.read("sub/z.txt"), "before");
            fs::remove_file(&configured).unwrap();
            std::os::unix::fs::symlink(&exclude, &configured).unwrap();
        }
        recover_project_restore(&env.project).unwrap();
        recover_project_restore(&env.project).unwrap();
        assert_eq!(env.read("sub/z.txt"), "checkpoint");
    }

    #[test]
    fn recovery_accepts_a_tracked_git_exclude_file_restored_by_the_journal() {
        let env = TestEnv::new("restore-managed-exclude", false);
        env.write("z.txt", "checkpoint");
        env.capture();
        env.write("rules.txt", "z.txt\n");
        let shadow = shadow_git_dir_for_project(&env.project);
        let set_exclude = |path| {
            run_git(
                Some(&shadow),
                Some(&env.project),
                &["config", "core.excludesFile", path],
            )
            .unwrap();
        };
        set_exclude("rules.txt");
        let checkpoint = env.capture();
        env.write("rules.txt", "# allow z.txt\n");
        env.write("z.txt", "before");
        interrupt_restore(&env, "revert", &checkpoint, "after", 0);
        assert_eq!(env.read("rules.txt"), "z.txt\n");
        assert_eq!(env.read("z.txt"), "before");
        let journal = RestoreJournal::path(&shadow);
        let record = fs::read(&journal).unwrap();
        set_exclude("z.txt");
        let error = recover_project_restore(&env.project).unwrap_err();
        assert!(error.contains("Git ignore configuration"), "{error}");
        assert_eq!(fs::read(&journal).unwrap(), record);
        assert_eq!(env.read("z.txt"), "before");
        set_exclude("rules.txt");

        let rules = env.path("rules.txt");
        let modified = fs::metadata(&rules).unwrap().modified().unwrap();
        env.write("rules.txt", "external edit\n");
        let error = recover_project_restore(&env.project).unwrap_err();
        assert!(error.contains("changes at 'rules.txt'"), "{error}");
        assert_eq!(fs::read(&journal).unwrap(), record);
        assert_eq!(env.read("rules.txt"), "external edit\n");
        assert_eq!(env.read("z.txt"), "before");
        env.write("rules.txt", "z.txt\n");
        fs::File::options()
            .write(true)
            .open(rules)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        recover_project_restore(&env.project).unwrap();
        assert_eq!(env.read("z.txt"), "checkpoint");
    }

    #[test]
    fn recovery_keeps_nested_excludes_managed_across_mkdir_and_prune() {
        for create in [true, false] {
            for boundary in ["before", "after"] {
                for (level, dir) in if create {
                    [(0, "deep"), (1, "deep/rules")]
                } else {
                    [(1, "deep/rules"), (2, "deep")]
                } {
                    let env = TestEnv::new("restore-nested-exclude", false);
                    let rules = "deep/rules/exclude.txt";
                    let content = "# allow z.txt\n";
                    env.write("z.txt", "checkpoint");
                    if create {
                        env.write(rules, content);
                    }
                    let checkpoint = env.capture();
                    env.write("z.txt", "before");
                    if create {
                        env.rm("deep");
                    } else {
                        env.write(rules, content);
                    }
                    let configured = if create {
                        let absolute = env.path("hop/../");
                        fs::create_dir(env.path("hop")).unwrap();
                        absolute.join(if cfg!(windows) {
                            "deep/RULES/exclude.txt"
                        } else {
                            rules
                        })
                    } else if cfg!(unix) {
                        PathBuf::from("deep/rules/../../deep/rules/exclude.txt")
                    } else {
                        PathBuf::from(rules)
                    };
                    let shadow = shadow_git_dir_for_project(&env.project);
                    run_git(
                        Some(&shadow),
                        Some(&env.project),
                        &["config", "core.excludesFile", configured.to_str().unwrap()],
                    )
                    .unwrap();

                    interrupt_restore(&env, "revert", &checkpoint, boundary, level);
                    assert_eq!(env.path(dir).is_dir(), create == (boundary == "after"));
                    assert_eq!(env.read("z.txt"), "before");
                    for _ in 0..2 {
                        load_checkpoint_store(&env.project).unwrap();
                        assert!(!RestoreJournal::path(&shadow).exists());
                        assert_eq!(env.read("z.txt"), "checkpoint");
                        if create {
                            assert_eq!(env.read(rules), content);
                        } else {
                            assert!(!env.path("deep").exists());
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn recovery_accepts_an_exclude_path_switching_between_file_and_directory() {
        for (before, after, configured) in [
            ("rules", "rules/child", "rules"),
            ("rules", "rules/child", "rules/child"),
            ("rules/child", "rules", "rules/child"),
        ] {
            let env = TestEnv::new("restore-exclude-shape", false);
            env.write(after, "# checkpoint\n");
            env.write("z.txt", "checkpoint");
            let checkpoint = env.capture();
            env.rm("rules");
            env.write(before, "# before\n");
            env.write("z.txt", "before");
            let shadow = shadow_git_dir_for_project(&env.project);
            run_git(
                Some(&shadow),
                Some(&env.project),
                &["config", "core.excludesFile", configured],
            )
            .unwrap();

            interrupt_restore(&env, "revert", &checkpoint, "after", 1);
            assert_eq!(env.path("rules").is_dir(), after == "rules/child");
            assert_eq!(env.read("z.txt"), "before");
            load_checkpoint_store(&env.project).unwrap();
            load_checkpoint_store(&env.project).unwrap();
            assert_eq!(env.read(after), "# checkpoint\n");
            assert_eq!(env.read("z.txt"), "checkpoint");
            assert!(!RestoreJournal::path(&shadow).exists());
        }
    }

    #[test]
    #[cfg(windows)]
    fn recovery_binds_unicode_exclude_aliases_to_authenticated_names() {
        for managed in [false, true] {
            let env = TestEnv::new("restore-exclude-case", false);
            env.write("rüles/exclude.txt", "# checkpoint rules\n");
            env.write("z.txt", "checkpoint");
            env.write("sibling.txt", "untouched");
            let checkpoint = env.capture();
            env.rm("rüles");
            env.write("z.txt", "before");
            let shadow = shadow_git_dir_for_project(&env.project);
            env.set_restore_exclude(
                &shadow,
                if managed {
                    "RÜLES/EXCLUDE.TXT"
                } else {
                    "RÜLES/MISSING.TXT"
                },
            );

            interrupt_restore(&env, "revert", &checkpoint, "after", 0);
            assert!(env.path("rüles").is_dir());
            interrupt_restore(&env, "reopen", &checkpoint, "after", 0);
            assert_eq!(env.read("rüles/exclude.txt"), "# checkpoint rules\n");
            let journal = RestoreJournal::path(&shadow);
            if !managed {
                let record = fs::read(&journal).unwrap();
                fs::hard_link(env.path("rüles/exclude.txt"), env.path("rüles/missing.txt"))
                    .unwrap();
                env.assert_ignore_refusal(&journal, &record);
                env.rm("rüles/missing.txt");
            }
            for _ in 0..2 {
                load_checkpoint_store(&env.project).unwrap();
                assert_eq!(env.read("z.txt"), "checkpoint");
                assert_eq!(env.read("sibling.txt"), "untouched");
                assert!(!journal.exists());
            }
        }
    }

    #[test]
    #[cfg(unix)]
    fn recovery_tracks_an_exclude_directory_alias_and_refuses_redirection() {
        use std::os::unix::fs::symlink;

        let env = TestEnv::new("restore-exclude-alias", false);
        env.write("rules/exclude.txt", "# allow z.txt\n");
        env.write("z.txt", "checkpoint");
        let checkpoint = env.capture();
        env.rm("rules");
        env.write("z.txt", "before");
        let alias = env.root.join("alias");
        let rules = env.path("rules");
        symlink(&rules, &alias).unwrap();
        let configured = alias.join("exclude.txt");
        let shadow = shadow_git_dir_for_project(&env.project);
        run_git(
            Some(&shadow),
            Some(&env.project),
            &["config", "core.excludesFile", configured.to_str().unwrap()],
        )
        .unwrap();

        interrupt_restore(&env, "revert", &checkpoint, "after", 0);
        let journal = RestoreJournal::path(&shadow);
        let record = fs::read(&journal).unwrap();
        assert!(rules.is_dir());
        assert!(!configured.exists());
        fs::remove_file(&alias).unwrap();
        symlink(&env.root, &alias).unwrap();
        let error = recover_project_restore(&env.project).unwrap_err();
        assert!(error.contains("Git ignore configuration"), "{error}");
        assert_eq!(fs::read(&journal).unwrap(), record);
        assert_eq!(env.read("z.txt"), "before");

        fs::remove_file(&alias).unwrap();
        symlink(&rules, &alias).unwrap();
        load_checkpoint_store(&env.project).unwrap();
        assert_eq!(env.read("rules/exclude.txt"), "# allow z.txt\n");
        assert_eq!(env.read("z.txt"), "checkpoint");
        assert!(!journal.exists());
    }

    #[test]
    #[cfg(unix)]
    fn recovery_checks_rules_reachable_after_its_own_mkdir() {
        let env = TestEnv::new("restore-exclude-dotdot", false);
        env.write("external", "# original rules\n");
        env.write("rules/child", "checkpoint");
        env.write("z.txt", "checkpoint");
        env.write("sibling.txt", "untouched");
        let checkpoint = env.capture();
        env.rm("rules");
        env.write("z.txt", "before");
        let shadow = shadow_git_dir_for_project(&env.project);
        env.set_restore_exclude(&shadow, "rules/../external");

        interrupt_restore(&env, "revert", &checkpoint, "before", 0);
        for landed in [false, true] {
            assert_eq!(env.path("rules").exists(), landed);
            let journal = RestoreJournal::path(&shadow);
            let record = fs::read(&journal).unwrap();
            env.write("external", "z.txt\n");
            env.assert_ignore_refusal(&journal, &record);
            env.write("external", "# original rules\n");
            if !landed {
                interrupt_restore(&env, "reopen", &checkpoint, "after", 0);
            }
        }
        for _ in 0..2 {
            load_checkpoint_store(&env.project).unwrap();
            assert_eq!(env.read("rules/child"), "checkpoint");
            assert_eq!(env.read("z.txt"), "checkpoint");
            assert_eq!(env.read("sibling.txt"), "untouched");
        }
    }

    #[test]
    #[cfg(unix)]
    fn recovery_pins_only_the_original_referent_of_a_restored_exclude_link() {
        use std::os::unix::fs::symlink;

        for initial_link in [false, true] {
            let env = TestEnv::new("restore-exclude-link", false);
            let source = env.path("a-rules");
            let alias = env.root.join("alias");
            let external = env.root.join("external");
            let other = env.root.join("other");
            fs::write(&external, "# original rules\n").unwrap();
            fs::write(&other, "# original rules\n").unwrap();
            symlink(&external, &alias).unwrap();
            if initial_link {
                env.write("a-rules", "# checkpoint rules\n");
            } else {
                symlink(&alias, &source).unwrap();
            }
            env.write("z.txt", "checkpoint");
            env.write("sibling.txt", "untouched");
            let checkpoint = env.capture();
            env.rm("a-rules");
            if initial_link {
                symlink(&alias, &source).unwrap();
            } else {
                env.write("a-rules", "# prior rules\n");
            }
            env.write("z.txt", "before");
            let shadow = shadow_git_dir_for_project(&env.project);
            env.set_restore_exclude(&shadow, "a-rules");

            interrupt_restore(&env, "revert", &checkpoint, "before", 0);
            interrupt_restore(&env, "reopen", &checkpoint, "after", 0);
            assert_eq!(source.is_symlink(), !initial_link);
            let journal = RestoreJournal::path(&shadow);
            let record = fs::read(&journal).unwrap();
            fs::write(&external, "z.txt\n").unwrap();
            if initial_link {
                env.assert_ignore_refusal(&journal, &record);
                fs::write(&external, "# original rules\n").unwrap();
                fs::remove_file(&alias).unwrap();
                symlink(&other, &alias).unwrap();
                env.assert_ignore_refusal(&journal, &record);
                fs::remove_file(&alias).unwrap();
                symlink(&external, &alias).unwrap();
            }
            for _ in 0..2 {
                load_checkpoint_store(&env.project).unwrap();
                assert_eq!(env.read("z.txt"), "checkpoint");
                assert_eq!(env.read("sibling.txt"), "untouched");
                assert!(!journal.exists());
            }
        }
    }

    #[test]
    #[cfg(unix)]
    fn recovery_checks_absent_exclude_names_under_owned_link_transitions() {
        use std::os::unix::fs::symlink;

        for initial_link in [false, true] {
            let env = TestEnv::new("restore-exclude-link-parent", false);
            let outside = env.root.join("outside");
            fs::create_dir(&outside).unwrap();
            if initial_link {
                env.write("rules/child", "checkpoint");
            } else {
                symlink(&outside, env.path("rules")).unwrap();
            }
            env.write("z.txt", "checkpoint");
            env.write("sibling.txt", "untouched");
            let checkpoint = env.capture();
            env.rm("rules");
            if initial_link {
                symlink(&outside, env.path("rules")).unwrap();
            } else {
                env.write("rules/child", "before");
            }
            env.write("z.txt", "before");
            let shadow = shadow_git_dir_for_project(&env.project);
            env.set_restore_exclude(&shadow, "rules/missing");
            interrupt_restore(
                &env,
                "revert",
                &checkpoint,
                "after",
                if initial_link { 1 } else { 2 },
            );

            let journal = RestoreJournal::path(&shadow);
            if initial_link {
                let record = fs::read(&journal).unwrap();
                env.write("rules/missing", "z.txt\n");
                env.assert_ignore_refusal(&journal, &record);
                env.rm("rules/missing");
            } else {
                fs::write(outside.join("missing"), "z.txt\n").unwrap();
            }
            for _ in 0..2 {
                load_checkpoint_store(&env.project).unwrap();
                assert_eq!(env.read("z.txt"), "checkpoint");
                assert_eq!(env.read("sibling.txt"), "untouched");
                assert!(!journal.exists());
            }
        }
    }

    #[test]
    fn recovery_requires_versioned_ignore_witnesses() {
        let env = TestEnv::new("restore-exclude-version", false);
        env.write("z.txt", "checkpoint");
        env.write("sibling.txt", "untouched");
        let checkpoint = env.capture();
        env.write("z.txt", "before");
        let shadow = shadow_git_dir_for_project(&env.project);
        env.set_restore_exclude(&shadow, "");
        interrupt_restore(&env, "revert", &checkpoint, "before", 0);

        let journal = RestoreJournal::path(&shadow);
        let original = fs::read(&journal).unwrap();
        let config = |args: &[&str]| run_git(Some(&shadow), Some(&env.project), args).unwrap();
        config(&["config", "--unset", "core.excludesFile"]);
        env.assert_ignore_refusal(&journal, &original);
        env.set_restore_exclude(&shadow, "");

        let settings = IgnoreSettings::read(&shadow, &env.project).unwrap();
        let different = if settings.ignore_case.as_deref() == Some("true") {
            "false"
        } else {
            "true"
        };
        config(&["config", "core.ignoreCase", different]);
        env.assert_ignore_refusal(&journal, &original);
        match settings.ignore_case {
            Some(value) => config(&["config", "core.ignoreCase", &value]),
            None => config(&["config", "--unset", "core.ignoreCase"]),
        };

        let info = shadow.join("info/exclude");
        fs::write(&info, "z.txt\n").unwrap();
        env.assert_ignore_refusal(&journal, &original);
        fs::write(&info, SHADOW_GIT_EXCLUDE).unwrap();

        let mut payload: serde_json::Value = serde_json::from_slice(&original[65..]).unwrap();
        for (input, message) in [
            (None, "missing field `ignore_inputs`"),
            (
                Some(serde_json::Value::Null),
                "versioned Git ignore witnesses (V1)",
            ),
            (
                Some(serde_json::json!({"global": {"External": null}, "exclude": null})),
                "versioned Git ignore witnesses (V1)",
            ),
            (
                Some(serde_json::json!({"V2": {}})),
                "versioned Git ignore witnesses (V1)",
            ),
        ] {
            let fields = payload.as_object_mut().unwrap();
            match input {
                Some(input) => {
                    fields.insert("ignore_inputs".into(), input);
                }
                None => {
                    fields.remove("ignore_inputs");
                }
            }
            let payload = serde_json::to_vec(&payload).unwrap();
            let mut record = sha256_hex(&payload).into_bytes();
            record.push(b'\n');
            record.extend(payload);
            fs::write(&journal, &record).unwrap();
            let error = load_checkpoint_store(&env.project).unwrap_err();
            assert!(error.contains(message), "{error}");
            assert_eq!(fs::read(&journal).unwrap(), record);
            assert_eq!(env.read("z.txt"), "before");
            assert_eq!(env.read("sibling.txt"), "untouched");
        }
        fs::write(&journal, original).unwrap();
        load_checkpoint_store(&env.project).unwrap();
        assert_eq!(env.read("z.txt"), "checkpoint");
    }

    #[test]
    #[cfg(windows)]
    fn restore_replaces_and_removes_readonly_files_without_changing_ignored_hardlinks() {
        for remove in [false, true] {
            for boundary in ["before", "after"] {
                let env = TestEnv::new("restore-readonly", false);
                env.write(".gitignore", "sibling.txt\n");
                if !remove {
                    env.write("a.txt", "checkpoint");
                }
                let checkpoint = env.capture();
                env.write("a.txt", "before");
                let (file, sibling) = (env.path("a.txt"), env.path("sibling.txt"));
                fs::hard_link(&file, &sibling).unwrap();
                let writable = fs::metadata(&file).unwrap().permissions();
                let mut readonly = writable.clone();
                readonly.set_readonly(true);
                fs::set_permissions(&file, readonly.clone()).unwrap();

                interrupt_restore(&env, "revert", &checkpoint, boundary, 0);
                if boundary == "before" {
                    assert_eq!(env.read("a.txt"), "before");
                    fs::set_permissions(&file, writable.clone()).unwrap();
                    let error = recover_project_restore(&env.project).unwrap_err();
                    assert!(error.contains("conflicts with changes"), "{error}");
                    fs::set_permissions(&file, readonly).unwrap();
                }
                recover_project_restore(&env.project).unwrap();
                recover_project_restore(&env.project).unwrap();
                if remove {
                    assert!(!file.exists());
                } else {
                    assert_eq!(env.read("a.txt"), "checkpoint");
                }
                assert_eq!(env.read("sibling.txt"), "before");
                assert!(fs::metadata(&sibling).unwrap().permissions().readonly());
                fs::set_permissions(&sibling, writable).unwrap();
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
        env.write("shape/leaf", "new shape");
        env.write("shared/removed", "new sibling");
        let before = env.capture();
        let files = vec![
            "a.txt".into(),
            "shape".into(),
            "shape/leaf".into(),
            "shared/removed".into(),
            "z.txt".into(),
        ];

        for (phase, count) in [("prepared", 0)]
            .into_iter()
            .chain((0..6).flat_map(|count| [("before", count), ("after", count)]))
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
        assert_eq!(fs::read(journal).unwrap(), corrupt);
        assert_eq!(env.read("a.txt"), "new a");
        assert_eq!(env.read("z.txt"), "user edit");
    }

    #[test]
    fn recovery_refuses_checkout_staging_that_can_still_be_in_use() {
        let env = TestEnv::new("restore-crash-staging", false);
        env.write("a.txt", "old a");
        env.write("z.txt", "old z");
        let checkpoint = env.capture();
        env.write("a.txt", "new a");
        env.write("z.txt", "new z");
        interrupt_restore(&env, "revert", &checkpoint, "staging", 1);

        assert!(load_checkpoint_store(&env.project)
            .unwrap_err()
            .contains("cannot establish exclusive restore staging"));
        assert_eq!([env.read("a.txt"), env.read("z.txt")], ["old a", "new z"]);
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
    fn revert_fails_safely_when_previously_indexed_file_is_added_to_gitignore_and_edited() {
        let env = TestEnv::new("rev-reign", true);
        env.write("aaa.txt", "before");
        env.write("secret.env", "tracked-v1");
        let snap1 = env.capture();

        env.write(".gitignore", "secret.env\n");
        env.write("aaa.txt", "after");
        env.write("secret.env", "local-secret-edited");

        assert!(env
            .revert(&snap1)
            .unwrap_err()
            .contains("preflight collision"));
        assert_eq!(env.read("aaa.txt"), "after");
        assert_eq!(env.read("secret.env"), "local-secret-edited");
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

    #[test]
    fn validate_rel_path_rejects_case_insensitive_dot_git_and_unsafe_paths() {
        for rejected in [
            ".git/config",
            ".GIT/config",
            ".git./HEAD",
            "sub/.GiT/hooks/pre-commit",
            "../escape.txt",
            "a\\b.txt",
            "CON.txt",
            "bad\0name.txt",
            "/etc/passwd",
        ] {
            assert!(
                validate_rel_path(rejected).is_err(),
                "expected rejection for {rejected:?}"
            );
        }
        assert_eq!(
            validate_rel_path("src/main.rs").unwrap(),
            PathBuf::from("src/main.rs")
        );
    }
}
