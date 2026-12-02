use crate::process::{capture, clean_environment, Capture, Deadline};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};
use verity_core::check_policy::{
    accept_counts, baseline_file, relevant_config, runner_config, tlc_distinct_states,
    tlc_help_version, validate_tlc_obligations, validate_verus_typed,
};
pub use verity_core::check_policy::{
    parse_libtest, validate_lean_axioms, validate_tlc, validate_verus,
};
use verity_core::delegation::*;
use verity_core::hygiene::{
    extract_rust_include_paths, hygiene_lint_lean, hygiene_lint_rust, hygiene_lint_tlc,
    hygiene_lint_verus, is_ident_byte, parse_rust_string_literal, rust_tokens_from_stripped,
    skip_rust_literal, skip_ws, starts_with_ident, strip_rust_source,
    validate_lean_elaboration_boundary,
};
use verity_core::{CommitOid, RelPath, VerdictStatus};

pub struct CheckContext<'a> {
    pub repo: &'a Path,
    pub checkout: &'a Path,
    pub evidence: &'a Path,
    pub timeout: Duration,
    pub cancelled: &'a AtomicBool,
}

pub fn failure(id: &str, reason: impl Into<String>) -> CheckResult {
    let reason = reason.into();
    CheckResult {
        id: id.into(),
        outcome: CheckingOutcome::Failed,
        unavailable: reason.starts_with("unavailable:"),
        reason,
        executed: 0,
        failed: 0,
        skipped: 0,
        case_ids: vec![],
        version: None,
        evidence: vec![],
        scope: None,
        assumptions: vec![],
        bounds: vec![],
    }
}

fn git(repo: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    let output = crate::git::run_git(repo, args).map_err(|e| e.to_string())?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).into_owned());
    }
    Ok(output.stdout)
}

pub fn tracked(repo: &Path, commit: &CommitOid) -> Result<Vec<String>, String> {
    let bytes = git(
        repo,
        &["ls-tree", "-r", "--name-only", "-z", commit.as_str()],
    )?;
    bytes
        .split(|b| *b == 0)
        .filter(|b| !b.is_empty())
        .map(|b| String::from_utf8(b.to_vec()).map_err(|e| e.to_string()))
        .collect()
}

fn tracked_blobs(repo: &Path, commit: &CommitOid) -> Result<BTreeMap<String, String>, String> {
    let bytes = git(repo, &["ls-tree", "-r", "-z", commit.as_str()])?;
    let mut blobs = BTreeMap::new();
    for entry in bytes.split(|b| *b == 0).filter(|b| !b.is_empty()) {
        let tab = entry
            .iter()
            .position(|b| *b == b'\t')
            .ok_or_else(|| "malformed git ls-tree entry".to_string())?;
        let header = std::str::from_utf8(&entry[..tab]).map_err(|e| e.to_string())?;
        let path = String::from_utf8(entry[tab + 1..].to_vec()).map_err(|e| e.to_string())?;
        let mut parts = header.split(' ');
        let _mode = parts.next();
        let kind = parts.next();
        let oid = parts
            .next()
            .ok_or_else(|| "malformed git ls-tree header".to_string())?;
        if kind == Some("blob") {
            blobs.insert(path, oid.to_string());
        }
    }
    Ok(blobs)
}

pub fn freeze_baseline(
    repo: &Path,
    base: &CommitOid,
    checks: &[TestCheck],
) -> Result<BTreeMap<String, String>, String> {
    let mut frozen = BTreeMap::new();
    let blobs = tracked_blobs(repo, base)?;
    let mut content_candidates: Vec<(&str, &str, &str)> = Vec::new();
    for check in checks {
        let project = check.project_dir.trim_end_matches('/');
        let prefix = if project == "." {
            String::new()
        } else {
            format!("{project}/")
        };
        for (path, oid) in &blobs {
            if relevant_config(path, &check.project_dir) {
                frozen.insert(path.clone(), oid.clone());
                continue;
            }
            let Some(local) = path.strip_prefix(&prefix) else {
                continue;
            };
            let explicit_target = check.adapter != TestAdapter::Cargo
                && check
                    .targets
                    .iter()
                    .any(|target| target.trim_end_matches('/') == local);
            let explicit_protected = check.protected_paths.iter().any(|protected| {
                let protected = protected.trim_end_matches('/');
                local == protected || local.starts_with(&format!("{protected}/"))
            });
            if explicit_target || explicit_protected {
                frozen.insert(path.clone(), oid.clone());
                continue;
            }
            if baseline_file(local, "") {
                frozen.insert(path.clone(), oid.clone());
            } else if !frozen.contains_key(path) {
                content_candidates.push((path.as_str(), local, oid.as_str()));
            }
        }
    }
    if !content_candidates.is_empty() {
        let oids: Vec<&str> = content_candidates.iter().map(|(_, _, oid)| *oid).collect();
        let contents = crate::git::cat_file_batch(repo, &oids).map_err(|e| e.to_string())?;
        for (path, local, oid) in content_candidates {
            let bytes = contents.get(oid).ok_or_else(|| {
                format!("baseline candidate blob could not be read: {path} ({oid})")
            })?;
            let text = String::from_utf8_lossy(bytes);
            if baseline_file(local, &text) {
                frozen.insert(path.to_string(), oid.to_string());
            }
        }
    }
    let project_prefixes: Vec<String> = checks
        .iter()
        .map(|check| check.project_dir.trim_end_matches('/'))
        .filter(|project| *project != ".")
        .map(|project| format!("{project}/"))
        .collect();
    let seeds: Vec<String> = frozen.keys().cloned().collect();
    freeze_external_test_deps(repo, &blobs, &project_prefixes, seeds, &mut frozen)?;
    Ok(frozen)
}

fn is_under_src(path: &str, project_prefixes: &[String]) -> bool {
    verity_core::scope::within_str(path, "src")
        || project_prefixes.iter().any(|prefix| {
            path.strip_prefix(prefix)
                .is_some_and(|local| verity_core::scope::within_str(local, "src"))
        })
}

fn is_scannable_test_source(path: &str, project_prefixes: &[String]) -> bool {
    !is_under_src(path, project_prefixes)
        && !runner_config(path)
        && matches!(
            Path::new(path).extension().and_then(|e| e.to_str()),
            Some("rs" | "py" | "js" | "mjs" | "cjs" | "ts" | "mts")
        )
}

fn resolve_rel_path(base_file: &str, rel: &str) -> Option<String> {
    if rel.is_empty() || rel.starts_with('/') {
        return None;
    }
    let mut parts: Vec<&str> = base_file
        .rsplit_once('/')
        .map(|(dir, _)| dir.split('/').filter(|s| !s.is_empty()).collect())
        .unwrap_or_default();
    for seg in rel.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            other => parts.push(other),
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

fn extract_rust_deps(file_path: &str, source: &str) -> Vec<String> {
    let stripped = strip_rust_source(source, false);
    let bytes = stripped.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if let Some(next) = skip_rust_literal(bytes, i) {
            i = next;
            continue;
        }
        if bytes[i] == b'#' {
            let mut j = skip_ws(bytes, i + 1);
            if bytes.get(j) == Some(&b'[') {
                j = skip_ws(bytes, j + 1);
                if starts_with_ident(bytes, j, b"path") {
                    j = skip_ws(bytes, j + 4);
                    if bytes.get(j) == Some(&b'=') {
                        j = skip_ws(bytes, j + 1);
                        if let Some((rel, next)) = parse_rust_string_literal(&stripped, j) {
                            if let Some(p) = resolve_rel_path(file_path, &rel) {
                                out.push(p);
                            }
                            i = next;
                            continue;
                        }
                    }
                }
            }
        } else if let Some(kw_len) = [b"include_bytes".as_slice(), b"include_str", b"include"]
            .into_iter()
            .find(|kw| starts_with_ident(bytes, i, kw))
            .map(<[u8]>::len)
        {
            let mut j = skip_ws(bytes, i + kw_len);
            if bytes.get(j) == Some(&b'!') {
                j = skip_ws(bytes, j + 1);
                if matches!(bytes.get(j), Some(b'(' | b'[' | b'{')) {
                    j = skip_ws(bytes, j + 1);
                    if let Some((rel, next)) = parse_rust_string_literal(&stripped, j) {
                        if let Some(p) = resolve_rel_path(file_path, &rel) {
                            out.push(p);
                        }
                        i = next;
                        continue;
                    }
                }
            }
        } else if starts_with_ident(bytes, i, b"mod") {
            let j = skip_ws(bytes, i + 3);
            let mut end = j;
            while end < bytes.len() && is_ident_byte(bytes[end]) {
                end += 1;
            }
            let after = skip_ws(bytes, end);
            if end > j && bytes.get(after) == Some(&b';') {
                let ident = &stripped[j..end];
                let mut candidates = vec![format!("{ident}.rs"), format!("{ident}/mod.rs")];
                let file_name = file_path.rsplit('/').next().unwrap_or(file_path);
                if file_name != "mod.rs" {
                    if let Some(stem) = file_name.strip_suffix(".rs") {
                        if !stem.is_empty() {
                            candidates.push(format!("{stem}/{ident}.rs"));
                            candidates.push(format!("{stem}/{ident}/mod.rs"));
                        }
                    }
                }
                for rel in candidates {
                    if let Some(p) = resolve_rel_path(file_path, &rel) {
                        out.push(p);
                    }
                }
                i = after + 1;
                continue;
            }
        }
        i += stripped[i..].chars().next().map_or(1, char::len_utf8);
    }
    out
}

fn push_python_module_candidates(out: &mut Vec<String>, project_prefix: &str, rel_mod: &str) {
    let mut pkg = String::new();
    for seg in rel_mod.split('/').filter(|s| !s.is_empty()) {
        if !pkg.is_empty() {
            pkg.push('/');
        }
        pkg.push_str(seg);
        out.push(format!("{project_prefix}{pkg}/__init__.py"));
    }
    if !pkg.is_empty() {
        out.push(format!("{project_prefix}{pkg}.py"));
    }
}

fn extract_python_deps(file_path: &str, project_prefix: &str, source: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in source.lines() {
        let line = line.split('#').next().unwrap_or("").trim();
        if let Some(rest) = line.strip_prefix("import ") {
            for clause in rest.split(',') {
                if let Some(mod_name) = clause.split_whitespace().next() {
                    if !mod_name.is_empty()
                        && mod_name
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'.')
                    {
                        let rel_mod = mod_name.replace('.', "/");
                        push_python_module_candidates(&mut out, project_prefix, &rel_mod);
                        for suffix in [".py", "/__init__.py"] {
                            if let Some(p) =
                                resolve_rel_path(file_path, &format!("{rel_mod}{suffix}"))
                            {
                                out.push(p);
                            }
                        }
                    }
                }
            }
            continue;
        }
        let Some(rest) = line.strip_prefix("from ") else {
            continue;
        };
        let rest = rest.trim_start();
        let dots = rest.bytes().take_while(|&b| b == b'.').count();
        let after = &rest[dots..];
        let Some((mod_part, imported)) = after
            .split_once(" import ")
            .or_else(|| after.strip_prefix("import ").map(|imp| ("", imp)))
        else {
            continue;
        };
        let mod_part = mod_part.trim();
        if !mod_part.is_empty()
            && !mod_part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'.')
        {
            continue;
        }
        let rel_mod = mod_part.replace('.', "/");
        if dots == 0 {
            if rel_mod.is_empty() {
                continue;
            }
            push_python_module_candidates(&mut out, project_prefix, &rel_mod);
            for suffix in [".py", "/__init__.py"] {
                if let Some(p) = resolve_rel_path(file_path, &format!("{rel_mod}{suffix}")) {
                    out.push(p);
                }
            }
            for item in imported.trim_matches(|c| c == '(' || c == ')').split(',') {
                if let Some(name) = item.split_whitespace().next() {
                    if !name.is_empty() && name.bytes().all(is_ident_byte) {
                        let sub = format!("{rel_mod}/{name}");
                        push_python_module_candidates(&mut out, project_prefix, &sub);
                        for suffix in [".py", "/__init__.py"] {
                            if let Some(p) = resolve_rel_path(file_path, &format!("{sub}{suffix}"))
                            {
                                out.push(p);
                            }
                        }
                    }
                }
            }
            continue;
        }
        let up = "../".repeat(dots - 1);
        if !rel_mod.is_empty() {
            for suffix in [".py", "/__init__.py"] {
                if let Some(p) = resolve_rel_path(file_path, &format!("{up}{rel_mod}{suffix}")) {
                    out.push(p);
                }
            }
        }
        for item in imported.trim_matches(|c| c == '(' || c == ')').split(',') {
            if let Some(name) = item.split_whitespace().next() {
                if !name.is_empty() && name.bytes().all(is_ident_byte) {
                    let sub = if rel_mod.is_empty() {
                        format!("{up}{name}")
                    } else {
                        format!("{up}{rel_mod}/{name}")
                    };
                    for suffix in [".py", "/__init__.py"] {
                        if let Some(p) = resolve_rel_path(file_path, &format!("{sub}{suffix}")) {
                            out.push(p);
                        }
                    }
                }
            }
        }
    }
    out
}

fn extract_js_deps(file_path: &str, source: &str) -> Vec<String> {
    const EXTS: &[&str] = &[
        "",
        ".js",
        ".mjs",
        ".cjs",
        ".ts",
        ".mts",
        "/index.js",
        "/index.mjs",
        "/index.cjs",
        "/index.ts",
        "/index.mts",
    ];
    let mut out = Vec::new();
    for line in source.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("//") || trimmed.starts_with('*') {
            continue;
        }
        let bytes = trimmed.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            let kw = if starts_with_ident(bytes, i, b"from") {
                Some((4, false))
            } else if starts_with_ident(bytes, i, b"import") {
                Some((6, true))
            } else if starts_with_ident(bytes, i, b"require") {
                Some((7, true))
            } else {
                None
            };
            if let Some((len, allow_paren)) = kw {
                let mut j = skip_ws(bytes, i + len);
                if allow_paren && bytes.get(j) == Some(&b'(') {
                    j = skip_ws(bytes, j + 1);
                }
                if let Some(&quote @ (b'\'' | b'"')) = bytes.get(j) {
                    let start = j + 1;
                    if let Some(rel_end) = bytes[start..].iter().position(|&b| b == quote) {
                        let spec = &trimmed[start..start + rel_end];
                        if spec.starts_with("./") || spec.starts_with("../") {
                            if let Some(base) = resolve_rel_path(file_path, spec) {
                                for ext in EXTS {
                                    out.push(format!("{base}{ext}"));
                                }
                            }
                        }
                        i = start + rel_end + 1;
                        continue;
                    }
                }
            }
            i += 1;
        }
    }
    out
}

fn freeze_external_test_deps(
    repo: &Path,
    blobs: &BTreeMap<String, String>,
    project_prefixes: &[String],
    seeds: Vec<String>,
    frozen: &mut BTreeMap<String, String>,
) -> Result<(), String> {
    let mut visited = BTreeSet::new();
    let mut queue: Vec<String> = seeds
        .into_iter()
        .filter(|path| is_scannable_test_source(path, project_prefixes))
        .collect();
    while !queue.is_empty() {
        let mut wave: Vec<(String, &str)> = Vec::new();
        for path in std::mem::take(&mut queue) {
            if visited.insert(path.clone()) {
                if let Some(oid) = blobs.get(&path) {
                    wave.push((path, oid.as_str()));
                }
            }
        }
        if wave.is_empty() {
            break;
        }
        let oids: Vec<&str> = wave.iter().map(|(_, oid)| *oid).collect();
        let contents = crate::git::cat_file_batch(repo, &oids).map_err(|e| e.to_string())?;
        for (path, oid) in wave {
            let bytes = contents.get(oid).ok_or_else(|| {
                format!("baseline dependency blob could not be read: {path} ({oid})")
            })?;
            let source = String::from_utf8_lossy(bytes);
            let project_prefix = project_prefixes
                .iter()
                .find(|prefix| path.starts_with(prefix.as_str()))
                .map(String::as_str)
                .unwrap_or("");
            let deps = match Path::new(&path).extension().and_then(|e| e.to_str()) {
                Some("rs") => extract_rust_deps(&path, &source),
                Some("py") => extract_python_deps(&path, project_prefix, &source),
                Some("js" | "mjs" | "cjs" | "ts" | "mts") => extract_js_deps(&path, &source),
                _ => continue,
            };
            for dep in deps {
                if is_under_src(&dep, project_prefixes) {
                    continue;
                }
                if let Some(dep_oid) = blobs.get(&dep) {
                    frozen.insert(dep.clone(), dep_oid.clone());
                    if !visited.contains(&dep) && is_scannable_test_source(&dep, project_prefixes) {
                        queue.push(dep);
                    }
                }
            }
        }
    }
    Ok(())
}

pub(crate) fn freeze_cargo_targets(
    repo: &Path,
    base: &CommitOid,
    check: &TestCheck,
    targets: &[Option<String>],
    frozen: &mut BTreeMap<String, String>,
) -> Result<(), String> {
    let external: Vec<&String> = check
        .targets
        .iter()
        .zip(targets.iter())
        .filter(|(spec, _)| spec.as_str() != "lib")
        .filter_map(|(_, path)| path.as_ref())
        .collect();
    if external.is_empty() {
        return Ok(());
    }
    let blobs = tracked_blobs(repo, base)?;
    let mut seeds = Vec::new();
    for path in external {
        let oid = blobs
            .get(path.as_str())
            .ok_or_else(|| format!("baseline test input is not a tracked file: {path}"))?;
        frozen.insert(path.clone(), oid.clone());
        seeds.push(path.clone());
    }
    let project = check.project_dir.trim_end_matches('/');
    let prefixes = if project == "." {
        vec![]
    } else {
        vec![format!("{project}/")]
    };
    freeze_external_test_deps(repo, &blobs, &prefixes, seeds, frozen)?;
    Ok(())
}

pub(crate) fn freeze_runner_configs(
    repo: &Path,
    base: &CommitOid,
    projects: &[&str],
) -> Result<BTreeMap<String, String>, String> {
    let mut frozen = BTreeMap::new();
    for (path, oid) in tracked_blobs(repo, base)? {
        if projects
            .iter()
            .any(|project| relevant_config(&path, project))
        {
            frozen.insert(path, oid);
        }
    }
    Ok(frozen)
}

pub fn validate_baseline(
    repo: &Path,
    candidate: &CommitOid,
    frozen: &BTreeMap<String, String>,
) -> Result<(), String> {
    if frozen.is_empty() {
        return Ok(());
    }
    let blobs = tracked_blobs(repo, candidate)?;
    for (path, expected) in frozen {
        if blobs.get(path) != Some(expected) {
            return Err(format!("required baseline test/config changed or deleted: {path}; embedded mutable tests are unsupported, add separate test artifacts"));
        }
    }
    Ok(())
}

pub fn validate_added_runner_configs(
    repo: &Path,
    base: &CommitOid,
    candidate: &CommitOid,
    checks: &[TestCheck],
) -> Result<(), String> {
    let projects: Vec<_> = checks
        .iter()
        .map(|check| check.project_dir.as_str())
        .collect();
    validate_added_configs(repo, base, candidate, &projects, &BTreeSet::new())
}

pub(crate) fn validate_added_configs(
    repo: &Path,
    base: &CommitOid,
    candidate: &CommitOid,
    projects: &[&str],
    authoritative: &BTreeSet<String>,
) -> Result<(), String> {
    let existing: BTreeSet<_> = tracked(repo, base)?.into_iter().collect();
    for path in tracked(repo, candidate)? {
        if !existing.contains(&path)
            && !authoritative.contains(&path)
            && projects
                .iter()
                .any(|project| relevant_config(&path, project))
        {
            return Err(format!(
                "candidate added executable runner configuration/setup/hook: {path}"
            ));
        }
    }
    Ok(())
}

pub fn inside(root: &Path, relative: &str, directory: bool) -> Result<PathBuf, String> {
    verity_core::delegation::relative(relative, directory)?;
    let path = root
        .join(relative.trim_end_matches('/'))
        .canonicalize()
        .map_err(|e| format!("missing target {relative}: {e}"))?;
    let root = root.canonicalize().map_err(|e| e.to_string())?;
    if !path.starts_with(&root) || (directory && !path.is_dir()) || (!directory && !path.is_file())
    {
        return Err(format!(
            "target escapes checkout or has wrong file type: {relative}"
        ));
    }
    Ok(path)
}

fn command(program: &str, cwd: &Path) -> Command {
    let mut command = Command::new(program);
    clean_environment(&mut command);
    command.current_dir(cwd);
    command
}

fn checker_program(
    variable: &str,
    checkout_root: &Path,
    default: Option<&str>,
) -> Result<String, String> {
    if std::env::var_os(variable).is_none() {
        if let Some(fallback) = default {
            return Ok(fallback.to_string());
        }
    }
    crate::verifiers::configured_checker_path(variable, checkout_root)
        .map_err(|e| e.to_string())?
        .into_os_string()
        .into_string()
        .map_err(|_| format!("unavailable: {variable} path is not UTF-8"))
}

pub(crate) fn external_native_path(path: &Path) -> PathBuf {
    #[cfg(windows)]
    if let Some(text) = path.to_str() {
        if let Some(unc) = text.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{unc}"));
        }
        if let Some(native) = text.strip_prefix(r"\\?\") {
            return PathBuf::from(native);
        }
    }
    path.to_path_buf()
}

fn tlc_model_command(project: &Path, jar: &Path, config: &Path, model: &Path) -> Command {
    let mut command = command("java", &external_native_path(project));
    command
        .arg("-cp")
        .arg(external_native_path(jar))
        .args(["tlc2.TLC", "-workers", "1", "-config"])
        .arg(external_native_path(config))
        .arg(external_native_path(model));
    command
}

fn run(
    context: &CheckContext<'_>,
    deadline: &Deadline,
    command: &mut Command,
    stem: &str,
) -> Result<Capture, String> {
    capture(
        command,
        &context.evidence.join(stem),
        deadline.remaining(context.cancelled)?,
        context.cancelled,
    )
}

fn version(
    context: &CheckContext<'_>,
    deadline: &Deadline,
    cwd: &Path,
    program: &str,
    args: &[&str],
    stem: &str,
) -> Result<String, String> {
    let output = run(context, deadline, command(program, cwd).args(args), stem)?;
    if !output.status.success() {
        return Err(format!(
            "unavailable: {program} version query failed ({}): {}{}",
            output.status, output.stdout, output.stderr
        ));
    }
    let version = format!("{}{}", output.stdout, output.stderr)
        .trim()
        .to_string();
    if version.is_empty() {
        return Err(format!("unavailable: {program} did not report a version"));
    }
    Ok(version)
}

fn counts(value: &Value) -> Result<(usize, usize, usize), String> {
    let count = |key: &str| {
        value[key]
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .ok_or_else(|| format!("missing/malformed runner count {key}"))
    };
    Ok((count("executed")?, count("failed")?, count("skipped")?))
}

fn python_report(output: &Capture) -> Result<Value, String> {
    let reports: Vec<_> = output
        .stdout
        .lines()
        .filter_map(|line| line.strip_prefix("VERITY_RESULT="))
        .collect();
    if reports.len() != 1 {
        return Err(format!(
            "missing or duplicate Python runner report (reports={}, {}): {}",
            reports.len(),
            output.status,
            output.stderr.chars().take(4096).collect::<String>()
        ));
    }
    serde_json::from_str(reports[0]).map_err(|e| format!("malformed Python report: {e}"))
}

fn accept_files(report: &Value, targets: &[PathBuf]) -> Result<(), String> {
    let files = report["files"]
        .as_array()
        .ok_or("runner did not identify executed files")?;
    for target in targets {
        if !files
            .iter()
            .filter_map(Value::as_str)
            .filter_map(|path| Path::new(path).canonicalize().ok())
            .any(|path| path == *target)
        {
            return Err(format!(
                "required target did not execute: {}",
                target.display()
            ));
        }
    }
    Ok(())
}

pub fn run_test(context: &CheckContext<'_>, check: &TestCheck, index: usize) -> CheckResult {
    let deadline = Deadline::new(Instant::now(), context.timeout);
    let stem = format!("test-{index}");
    let mut result = failure(&check.id, "runner did not complete");
    let outcome = (|| -> Result<(), String> {
        let project = inside(context.checkout, &check.project_dir, true)?;
        if check.adapter == TestAdapter::Cargo {
            if check.targets.is_empty() {
                return Err("Cargo test check requires at least one target".into());
            }
            let targets = resolve_cargo_targets(context.checkout, &project, &check.targets)?;
            if targets.paths.iter().any(Option::is_none) {
                return Err("Cargo test target source is missing".into());
            }
            result.version = Some(version(
                context,
                &deadline,
                &project,
                "cargo",
                &["--version"],
                &format!("{stem}-version"),
            )?);
            for (target_index, target) in check.targets.iter().enumerate() {
                let mut args = vec![
                    "test".to_string(),
                    "--offline".into(),
                    "--locked".into(),
                    "--color=never".into(),
                    "--manifest-path".into(),
                    "Cargo.toml".into(),
                    "--package".into(),
                    targets.package.clone(),
                ];
                if target == "lib" {
                    args.push("--lib".into());
                } else {
                    args.extend([
                        "--test".into(),
                        target.strip_prefix("test:").unwrap_or(target).into(),
                    ]);
                }
                let list = run(
                    context,
                    &deadline,
                    command("cargo", &project)
                        .args(&args)
                        .args(["--", "--list", "--format=terse"]),
                    &format!("{stem}-{target_index}-list"),
                )?;
                if !list.status.success() {
                    return Err(format!("Cargo test discovery failed: {}", list.stderr));
                }
                let required: BTreeSet<_> = list
                    .stdout
                    .lines()
                    .filter_map(|line| line.strip_suffix(": test"))
                    .map(str::to_string)
                    .collect();
                if required.is_empty() {
                    return Err(
                        "Cargo discovered zero stable libtest cases; custom harnesses unsupported"
                            .into(),
                    );
                }
                let output = run(
                    context,
                    &deadline,
                    command("cargo", &project).args(&args).args([
                        "--",
                        "--format=pretty",
                        "--test-threads=1",
                    ]),
                    &format!("{stem}-{target_index}-run"),
                )?;
                let observed = parse_libtest(&output.stdout, &required)?;
                result
                    .case_ids
                    .extend(required.iter().map(|name| format!("{target}::{name}")));
                result.executed += observed.0;
                result.failed += observed.1;
                result.skipped += observed.2;
                accept_counts(observed.0, observed.1, observed.2, output.status.success())?;
            }
            return Ok(());
        }
        let targets = check
            .targets
            .iter()
            .map(|target| inside(&project, target, false))
            .collect::<Result<Vec<_>, _>>()?;
        let (output, report) = match check.adapter {
            TestAdapter::Node => {
                result.version = Some(version(
                    context,
                    &deadline,
                    &external_native_path(&project),
                    "node",
                    &["--version"],
                    &format!("{stem}-version"),
                )?);
                let script = context.evidence.join("test-node.mjs");
                fs::write(&script, include_str!("../resources/test-node.mjs"))
                    .map_err(|e| e.to_string())?;
                let mut cmd = command("node", &external_native_path(&project));
                cmd.arg(external_native_path(&script))
                    .args(targets.iter().map(|target| external_native_path(target)));
                let output = run(context, &deadline, &mut cmd, &stem)?;
                let report: Value = serde_json::from_str(output.stdout.trim())
                    .map_err(|e| format!("malformed Node event report: {e}"))?;
                (output, report)
            }
            TestAdapter::Pytest | TestAdapter::Unittest => {
                let checkout_root = context.checkout.canonicalize().map_err(|e| e.to_string())?;
                let python = checker_program(
                    "VERITY_PYTHON",
                    &checkout_root,
                    Some(if cfg!(windows) { "python" } else { "python3" }),
                )?;
                result.version = Some(version(
                    context,
                    &deadline,
                    &project,
                    &python,
                    &["--version"],
                    &format!("{stem}-version"),
                )?);
                if check.adapter == TestAdapter::Pytest {
                    let pytest_version = version(
                        context,
                        &deadline,
                        &project,
                        &python,
                        &["-m", "pytest", "--version"],
                        &format!("{stem}-pytest-version"),
                    )?;
                    result.version = Some(format!(
                        "{}; {pytest_version}",
                        result.version.as_deref().unwrap_or_default()
                    ));
                }
                let script = context.evidence.join("test-python.py");
                fs::write(&script, include_str!("../resources/test-python.py"))
                    .map_err(|e| e.to_string())?;
                let mut cmd = command(&python, &project);
                cmd.arg(script)
                    .arg(if check.adapter == TestAdapter::Pytest {
                        "pytest"
                    } else {
                        "unittest"
                    })
                    .args(&targets);
                let output = run(context, &deadline, &mut cmd, &stem)?;
                let report = python_report(&output)?;
                (output, report)
            }
            TestAdapter::Vitest => {
                if !project.join("package-lock.json").is_file()
                    || !project.join("package.json").is_file()
                {
                    return Err("unavailable: Vitest requires frozen package.json and package-lock.json for npm ci --ignore-scripts".into());
                }
                let npm = if cfg!(windows) { "npm.cmd" } else { "npm" };
                let setup = run(
                    context,
                    &deadline,
                    command(npm, &project).args([
                        "ci",
                        "--ignore-scripts",
                        "--no-audit",
                        "--no-fund",
                    ]),
                    &format!("{stem}-setup"),
                )?;
                if !setup.status.success() {
                    return Err(format!(
                        "unavailable: pinned Vitest dependency setup failed: {}",
                        setup.stderr
                    ));
                }
                let cli = project
                    .join("node_modules/vitest/vitest.mjs")
                    .canonicalize()
                    .map_err(|e| {
                        format!("unavailable: locked project does not contain Vitest: {e}")
                    })?;
                let cli = external_native_path(&cli);
                result.version = Some(version(
                    context,
                    &deadline,
                    &external_native_path(&project),
                    "node",
                    &[cli.to_str().ok_or("non-UTF8 Vitest path")?, "--version"],
                    &format!("{stem}-version"),
                )?);
                let mut cmd = command("node", &external_native_path(&project));
                cmd.arg(cli)
                    .args(["run", "--reporter=json"])
                    .args(targets.iter().map(|target| external_native_path(target)));
                let output = run(context, &deadline, &mut cmd, &stem)?;
                let value: Value = serde_json::from_str(output.stdout.trim())
                    .map_err(|e| format!("malformed Vitest JSON: {e}"))?;
                let report = normalize_vitest(&value, &targets, &project)?;
                (output, report)
            }
            TestAdapter::Cargo => return Err("unsupported Cargo runner dispatch".into()),
        };
        let observed = counts(&report)?;
        result.case_ids = report["case_ids"]
            .as_array()
            .ok_or("runner omitted case identities")?
            .iter()
            .map(|case| {
                case.as_str()
                    .map(str::to_string)
                    .ok_or_else(|| "malformed case identity".to_string())
            })
            .collect::<Result<Vec<_>, _>>()?;
        let identities: BTreeSet<_> = result.case_ids.iter().collect();
        if identities.len() != result.case_ids.len()
            || result.case_ids.len() != observed.0 + observed.2
        {
            return Err(
                "runner case identities/counts do not match; ambiguous or unsupported layout"
                    .into(),
            );
        }
        result.executed = observed.0;
        result.failed = observed.1;
        result.skipped = observed.2;
        accept_files(&report, &targets)?;
        accept_counts(observed.0, observed.1, observed.2, output.status.success())
    })();
    result.evidence = evidence_files(context.evidence, &stem);
    match deadline
        .remaining(context.cancelled)
        .map(|_| ())
        .and(outcome)
    {
        Ok(()) => {
            result.outcome = CheckingOutcome::Passed;
            result.reason = "all required targets executed and passed".into();
        }
        Err(reason) => {
            result.unavailable = reason.starts_with("unavailable:");
            result.reason = reason;
        }
    }
    result
}

pub(crate) fn baseline_cargo_targets(
    context: &CheckContext<'_>,
    check: &TestCheck,
) -> Result<Vec<Option<String>>, String> {
    let project = context
        .checkout
        .join(check.project_dir.trim_end_matches('/'));
    if !project.join("Cargo.toml").is_file() {
        return Ok(vec![None; check.targets.len()]);
    }
    let project = inside(context.checkout, &check.project_dir, true)?;
    resolve_cargo_targets(context.checkout, &project, &check.targets).map(|targets| targets.paths)
}

struct CargoTargets {
    package: String,
    paths: Vec<Option<String>>,
}

fn resolve_cargo_targets(
    checkout: &Path,
    project: &Path,
    targets: &[String],
) -> Result<CargoTargets, String> {
    let reject = |reason: &str| format!("Cargo test manifest rejected: {reason}");
    let root = checkout.canonicalize().map_err(|e| e.to_string())?;
    let manifest = inside(project, "Cargo.toml", false)?;
    let config = fs::read_to_string(manifest)
        .map_err(|error| reject(&error.to_string()))?
        .parse::<toml::Table>()
        .map_err(|error| reject(&error.to_string()))?;
    let package = config
        .get("package")
        .and_then(toml::Value::as_table)
        .ok_or_else(|| reject("Cargo test checks require a package manifest"))?
        .get("name")
        .and_then(toml::Value::as_str)
        .ok_or_else(|| reject("Cargo package name must be a string"))?
        .to_owned();

    let test_entries = match config.get("test") {
        Some(value) => value
            .as_array()
            .ok_or_else(|| reject("Cargo test targets must be an array of tables"))?
            .as_slice(),
        None => &[],
    };
    let paths = targets
        .iter()
        .map(|target| {
            let (entry, mut candidates) = if target == "lib" {
                (config.get("lib"), vec!["src/lib.rs".to_owned()])
            } else {
                let name = target.strip_prefix("test:").unwrap_or(target);
                let mut entries = test_entries
                    .iter()
                    .filter(|entry| entry.get("name").and_then(toml::Value::as_str) == Some(name));
                let entry = entries.next();
                if entries.next().is_some() {
                    return Err(reject(&format!("ambiguous test target: {target}")));
                }
                (
                    entry,
                    vec![format!("tests/{name}.rs"), format!("tests/{name}/main.rs")],
                )
            };
            if let Some(entry) = entry {
                let entry = entry
                    .as_table()
                    .ok_or_else(|| reject(&format!("Cargo target must be a table: {target}")))?;
                if entry
                    .get("harness")
                    .is_some_and(|value| value.as_bool() != Some(true))
                {
                    return Err(reject(&format!(
                        "custom Cargo test harness is unsupported: {target}"
                    )));
                }
                if let Some(path) = entry.get("path") {
                    candidates = vec![path
                        .as_str()
                        .ok_or_else(|| {
                            reject(&format!("Cargo target path must be a string: {target}"))
                        })?
                        .to_owned()];
                }
            }

            let Some(path) = candidates
                .into_iter()
                .map(|path| project.join(path))
                .find(|path| path.is_file())
            else {
                return Ok(None);
            };
            let resolved = path.canonicalize().map_err(|e| e.to_string())?;
            let relative = resolved
                .strip_prefix(&root)
                .map_err(|_| "Cargo test target escapes checkout")?;
            let text = relative
                .to_str()
                .ok_or("non-UTF-8 Cargo target")?
                .replace('\\', "/");
            RelPath::parse(&text).map_err(|e| e.to_string())?;
            Ok(Some(text))
        })
        .collect::<Result<_, String>>()?;
    Ok(CargoTargets { package, paths })
}

fn normalize_vitest(value: &Value, targets: &[PathBuf], project: &Path) -> Result<Value, String> {
    let suites = value["testResults"]
        .as_array()
        .ok_or("missing Vitest testResults")?;
    let mut executed = 0;
    let mut failed = 0;
    let mut skipped = 0;
    let mut files = vec![];
    let mut case_ids = vec![];
    for suite in suites {
        let name = suite["name"].as_str().ok_or("missing Vitest suite name")?;
        let path = Path::new(name).canonicalize().map_err(|e| e.to_string())?;
        if !targets.contains(&path) {
            return Err("Vitest ran an undeclared target".into());
        }
        let assertions = suite["assertionResults"]
            .as_array()
            .ok_or("missing Vitest assertionResults")?;
        if assertions.is_empty() {
            return Err("Vitest required target has zero tests".into());
        }
        files.push(name);
        for assertion in assertions {
            let case = assertion["fullName"]
                .as_str()
                .ok_or("Vitest omitted full case name")?;
            let relative = path
                .strip_prefix(project)
                .map_err(|_| "Vitest suite escapes project")?
                .to_string_lossy()
                .replace('\\', "/");
            case_ids.push(serde_json::to_string(&(relative, case)).map_err(|e| e.to_string())?);
            match assertion["status"].as_str() {
                Some("passed") => executed += 1,
                Some("failed") => {
                    executed += 1;
                    failed += 1;
                }
                Some("pending" | "todo" | "skipped" | "disabled") => skipped += 1,
                _ => return Err("unsupported Vitest assertion status".into()),
            }
        }
    }
    if value["success"].as_bool() != Some(true) && failed == 0 {
        failed += 1;
    }
    Ok(
        serde_json::json!({"executed":executed,"failed":failed,"skipped":skipped,"files":files,"case_ids":case_ids}),
    )
}

fn evidence_files(directory: &Path, prefix: &str) -> Vec<String> {
    fn collect(directory: &Path, files: &mut Vec<String>) {
        for entry in fs::read_dir(directory).into_iter().flatten().flatten() {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                collect(&entry.path(), files);
            } else if kind.is_file()
                && ["report.json", "checker.stdout", "checker.stderr"]
                    .iter()
                    .any(|name| entry.file_name() == *name)
            {
                files.push(entry.path().to_string_lossy().into_owned());
            }
        }
    }
    let mut files = vec![];
    for entry in fs::read_dir(directory).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let Some(suffix) = name.to_str().and_then(|name| name.strip_prefix(prefix)) else {
            continue;
        };
        if !suffix.is_empty() && !suffix.starts_with(['-', '.']) {
            continue;
        }
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_file() {
            files.push(entry.path().to_string_lossy().into_owned());
        } else if kind.is_dir() {
            collect(&entry.path(), &mut files);
        }
    }
    files.sort();
    files
}

fn is_precompiled_lean_artifact(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| {
            name.contains(".olean") || name.ends_with(".ir") || name.ends_with(".ilean")
        })
}

pub(crate) fn validate_formal_artifacts(
    checkout: &Path,
    checks: &[FormalCheck],
) -> Result<(), String> {
    for check in checks {
        let project = inside(checkout, &check.project_dir, true)?;
        for artifact in &check.artifacts {
            let path = inside(&project, &artifact.path, false)?;
            let text = fs::read_to_string(&path).map_err(|e| e.to_string())?;
            if text.replace("\r\n", "\n") != artifact.content.replace("\r\n", "\n") {
                return Err(format!(
                    "main-owned formal artifact changed: {}",
                    artifact.path
                ));
            }
        }
    }
    Ok(())
}

pub fn run_formal(context: &CheckContext<'_>, check: &FormalCheck, index: usize) -> CheckResult {
    let deadline = Deadline::new(Instant::now(), context.timeout);
    let stem = format!("formal-{index}");
    let mut result = failure(&check.id, "formal adapter did not complete");
    result.scope = Some(check.scope);
    let outcome = (|| -> Result<(), String> {
        let project = inside(context.checkout, &check.project_dir, true)?;
        let checkout_root = context.checkout.canonicalize().map_err(|e| e.to_string())?;
        validate_formal_artifacts(context.checkout, std::slice::from_ref(check))?;
        if check.adapter == FormalAdapter::Tlaps {
            return Err("unavailable: TLAPS adapter is not implemented".into());
        }
        if !check.assumptions.is_empty() {
            return Err(
                "declared formal assumptions cannot be reconciled with checker evidence".into(),
            );
        }
        if check.adapter != FormalAdapter::Tlc && !check.bounds.is_empty() {
            return Err("declared formal bounds cannot be reconciled with checker evidence".into());
        }
        let declared_paths: BTreeSet<String> = check
            .artifacts
            .iter()
            .map(|artifact| &artifact.path)
            .chain(&check.targets)
            .map(|path| {
                let project = check.project_dir.trim_end_matches('/');
                let path = path.trim_end_matches('/');
                if project == "." {
                    path.to_owned()
                } else {
                    format!("{project}/{path}")
                }
            })
            .collect();
        let mut paths: BTreeSet<_> = tracked(
            context.repo,
            &crate::git::read_ref(context.checkout, "HEAD")
                .map_err(|e| e.to_string())?
                .ok_or("missing checker HEAD")?,
        )?
        .into_iter()
        .collect();
        paths.extend(declared_paths.iter().cloned());
        let mut lean_sources = Vec::new();
        let mut pending_rust: Vec<(String, PathBuf)> = Vec::new();
        for path in &paths {
            let candidate_path = Path::new(path);
            let candidate_ext = candidate_path
                .extension()
                .and_then(|v| v.to_str())
                .unwrap_or_default();
            let relevant = declared_paths.contains(path)
                || (candidate_ext == "rs"
                    && matches!(check.adapter, FormalAdapter::Kani | FormalAdapter::Verus))
                || (check.adapter == FormalAdapter::Lean
                    && (candidate_ext == "lean" || is_precompiled_lean_artifact(candidate_path)))
                || (check.adapter == FormalAdapter::Tlc && candidate_ext == "tla");
            if !relevant {
                continue;
            }
            let source_path = inside(context.checkout, path, false)?;
            if check.adapter == FormalAdapter::Lean && is_precompiled_lean_artifact(&source_path) {
                return Err(format!(
                    "unavailable: Lean candidate precompiled modules are unsupported: {path}"
                ));
            }
            let extension = source_path
                .extension()
                .and_then(|v| v.to_str())
                .unwrap_or_default();
            if extension == "rs"
                && matches!(check.adapter, FormalAdapter::Kani | FormalAdapter::Verus)
            {
                pending_rust.push((path.clone(), source_path));
                continue;
            }
            if !["lean", "tla"].contains(&extension) {
                continue;
            }
            let source = fs::read_to_string(&source_path).map_err(|e| e.to_string())?;
            let local = if check.project_dir == "." {
                path.as_str()
            } else {
                path.strip_prefix(&format!("{}/", check.project_dir.trim_end_matches('/')))
                    .unwrap_or(path)
            };
            if check.adapter == FormalAdapter::Lean && extension == "lean" {
                if !hygiene_lint_lean(path, &source).is_clean() {
                    return Err(format!("Lean admission/axiom hygiene rejected {path}"));
                }
                validate_lean_elaboration_boundary(&source)
                    .map_err(|reason| format!("{reason}: {path}"))?;
                if local != "lakefile.lean" {
                    lean_sources.push(source_path.clone());
                }
            }
            if check.adapter == FormalAdapter::Tlc
                && extension == "tla"
                && !hygiene_lint_tlc(path, &source).is_clean()
            {
                return Err(format!(
                    "unavailable: TLC module assumptions require a separately qualified policy: {path}"
                ));
            }
        }
        let mut scanned_rust = BTreeSet::new();
        while let Some((rel_path, source_path)) = pending_rust.pop() {
            if !scanned_rust.insert(source_path.clone()) {
                continue;
            }
            let source = fs::read_to_string(&source_path).map_err(|e| e.to_string())?;
            if check.adapter == FormalAdapter::Kani {
                if let Some(violation) = hygiene_lint_rust(&rel_path, &source).violations.first() {
                    return Err(format!(
                        "formal hygiene {}:{} {}",
                        rel_path, violation.line, violation.detail
                    ));
                }
            }
            if check.adapter == FormalAdapter::Verus
                && !hygiene_lint_verus(&rel_path, &source).is_clean()
            {
                return Err(format!(
                    "Verus admission/assumption hygiene rejected {rel_path}"
                ));
            }
            if let Some(parent) = source_path.parent() {
                for inc in extract_rust_include_paths(&source) {
                    let candidate = parent.join(&inc);
                    let canonical = candidate.canonicalize().map_err(|e| {
                        format!(
                            "formal hygiene {rel_path}: unresolvable include! target '{inc}': {e}"
                        )
                    })?;
                    if !canonical.starts_with(&checkout_root) || !canonical.is_file() {
                        return Err(format!(
                            "formal hygiene {rel_path}: include! target '{inc}' escapes checkout or is not a file"
                        ));
                    }
                    if !scanned_rust.contains(&canonical) {
                        let inc_rel = canonical
                            .strip_prefix(&checkout_root)
                            .unwrap_or(&canonical)
                            .to_string_lossy()
                            .replace('\\', "/");
                        pending_rust.push((inc_rel, canonical));
                    }
                }
            }
        }
        match check.adapter {
            FormalAdapter::Kani => {
                let program = checker_program("VERITY_KANI", &checkout_root, None)?;
                result.version = Some(version(
                    context,
                    &deadline,
                    &project,
                    &program,
                    &["--version"],
                    &format!("{stem}-version"),
                )?);
                let mut sources = vec![];
                for target in &check.targets {
                    sources.push((
                        RelPath::parse(target).map_err(|e| e.to_string())?,
                        fs::read_to_string(inside(&project, target, false)?)
                            .map_err(|e| e.to_string())?,
                    ));
                }
                let discovered = crate::verifiers::discover_kani_proofs(&sources);
                for obligation in &check.obligations {
                    let matching: Vec<_> = discovered
                        .iter()
                        .filter(|target| target.name == obligation.name)
                        .collect();
                    if matching.len() != 1 {
                        return Err(format!(
                            "Kani obligation missing or ambiguous: {}",
                            obligation.name
                        ));
                    }
                    let proof_evidence = context.evidence.join(format!("{stem}-kani"));
                    fs::create_dir_all(&proof_evidence).map_err(|e| e.to_string())?;
                    let verdict = crate::verifiers::run_kani_proof_native(
                        &project,
                        matching[0],
                        &proof_evidence,
                        deadline.remaining(context.cancelled)?,
                        context.cancelled,
                    )
                    .map_err(|e| e.to_string())?;
                    if verdict.status != VerdictStatus::Pass {
                        return Err(format!("Kani {}: {}", obligation.name, verdict.reason));
                    }
                    result.executed += 1;
                }
            }
            FormalAdapter::Lean => {
                if check.targets.is_empty() {
                    return Err("Lean requires at least one .lean target".into());
                }
                result.version = Some(version(
                    context,
                    &deadline,
                    &project,
                    "lake",
                    &["env", "lean", "--version"],
                    &format!("{stem}-version"),
                )?);
                let lake = run(
                    context,
                    &deadline,
                    command("lake", &project).arg("env"),
                    &format!("{stem}-environment"),
                )?;
                if !lake.status.success() {
                    return Err("Lean Lake environment resolution failed".into());
                }
                let mut environment: BTreeMap<String, String> = lake
                    .stdout
                    .lines()
                    .filter_map(|line| line.split_once('='))
                    .map(|(key, value)| (key.to_string(), value.to_string()))
                    .collect();
                let modules = context.evidence.join(format!("{stem}-lean-modules"));
                fs::create_dir(&modules).map_err(|e| e.to_string())?;
                let modules = modules.canonicalize().map_err(|e| e.to_string())?;
                let mut search_path = vec![modules.clone()];
                search_path.extend(std::env::split_paths(&std::ffi::OsString::from(
                    environment
                        .get("LEAN_PATH")
                        .ok_or("Lake did not report LEAN_PATH")?,
                )));
                environment.insert(
                    "LEAN_PATH".into(),
                    std::env::join_paths(search_path)
                        .map_err(|e| e.to_string())?
                        .to_string_lossy()
                        .into_owned(),
                );
                let trusted = modules.join("VerityTrustedCheck.lean");
                fs::write(&trusted, LEAN_TRUSTED_CHECKER).map_err(|e| e.to_string())?;
                let compiled = run(
                    context,
                    &deadline,
                    command("lean", &project)
                        .envs(&environment)
                        .arg("--root")
                        .arg(&modules)
                        .arg("-o")
                        .arg(trusted.with_extension("olean"))
                        .arg(&trusted),
                    &format!("{stem}-trusted"),
                )?;
                if !compiled.status.success() {
                    return Err(format!(
                        "Lean trusted checker did not compile: {}{}",
                        compiled.stdout, compiled.stderr
                    ));
                }
                let preflight = modules.join("VeritySourcePreflight.lean");
                let mut source = "import VerityTrustedCheck\n".to_string();
                for path in lean_sources {
                    let path = serde_json::to_string(&path.to_string_lossy())
                        .map_err(|e| e.to_string())?;
                    source.push_str(&format!("run_elab VerityTrustedCheck.checkSource {path}\n"));
                }
                fs::write(&preflight, source).map_err(|e| e.to_string())?;
                let parsed = run(
                    context,
                    &deadline,
                    command("lean", &project).envs(&environment).arg(&preflight),
                    &format!("{stem}-source-preflight"),
                )?;
                if !parsed.status.success() {
                    return Err(format!("unavailable: Lean candidate syntax outside supported declaration subset: {}{}", parsed.stdout, parsed.stderr));
                }
                let mut imported_modules = Vec::with_capacity(check.targets.len());
                for (number, target) in check.targets.iter().enumerate() {
                    let target = target.trim_end_matches('/');
                    let target_path = inside(&project, target, false)?;
                    let module = target
                        .strip_suffix(".lean")
                        .ok_or("Lean targets must be module .lean files")?
                        .replace('/', ".");
                    if module.split('.').any(|part| {
                        part.is_empty()
                            || !part.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                    }) {
                        return Err("unsupported Lean module path".into());
                    }
                    if module.split('.').next() == Some("VerityTrustedCheck") {
                        return Err("reserved Lean checker module".into());
                    }
                    let output_path = modules.join(target).with_extension("olean");
                    fs::create_dir_all(
                        output_path
                            .parent()
                            .ok_or("missing Lean module directory")?,
                    )
                    .map_err(|e| e.to_string())?;
                    let compiled = run(
                        context,
                        &deadline,
                        command("lean", &project)
                            .envs(&environment)
                            .arg("-o")
                            .arg(output_path)
                            .arg(&target_path),
                        &format!("{stem}-{number}-module"),
                    )?;
                    if !compiled.status.success() {
                        return Err("Lean candidate module did not compile".into());
                    }
                    imported_modules.push(module);
                }
                let allowed =
                    serde_json::to_string(&check.allowed_axioms).map_err(|e| e.to_string())?;
                let mut source = String::from("import VerityTrustedCheck\n");
                for module in &imported_modules {
                    source.push_str(&format!("import {module}\n"));
                }
                for obligation in &check.obligations {
                    source.push_str(&format!(
                        r#"run_elab VerityTrustedCheck.check ``{name} (<- `({statement})) {allowed}
"#,
                        statement = obligation.statement,
                        name = obligation.name
                    ));
                }
                let trusted = context.evidence.join(format!("{stem}-check.lean"));
                fs::write(&trusted, source).map_err(|e| e.to_string())?;
                let output = run(
                    context,
                    &deadline,
                    command("lean", &project).envs(&environment).arg(&trusted),
                    &format!("{stem}-check"),
                )?;
                if !output.status.success() {
                    return Err(format!(
                        "Lean statement check failed: {}{}",
                        output.stdout, output.stderr
                    ));
                }
                validate_lean_axioms(&output.stdout, &check.obligations, &check.allowed_axioms)?;
                result.executed = check.obligations.len();
            }
            FormalAdapter::Verus => {
                let obligations = verus_obligation_targets(check)?;
                let program = checker_program("VERITY_VERUS", &checkout_root, Some("verus"))?;
                result.version = Some(version(
                    context,
                    &deadline,
                    &project,
                    &program,
                    &["--version"],
                    &format!("{stem}-version"),
                )?);
                for (number, (obligation, target)) in obligations.into_iter().enumerate() {
                    let output = run(
                        context,
                        &deadline,
                        command(&program, &project)
                            .arg(inside(&project, target, false)?)
                            .args(["--verify-root", "--verify-function", &obligation.name]),
                        &format!("{stem}-{number}"),
                    )?;
                    let verified =
                        validate_verus_typed(&output.stdout, output.status.success(), true)
                            .map_err(|err| {
                                format!(
                                    "Verus rejected the obligation {} in {target}: {err}",
                                    obligation.name
                                )
                            })?;
                    if verified != 1 {
                        return Err(format!(
                            "Verus did not uniquely verify obligation {}",
                            obligation.name
                        ));
                    }
                    result.executed += 1;
                }
            }
            FormalAdapter::Tlc => {
                if check.scope != ClaimScope::Model {
                    return Err("unavailable: TLC adapter establishes model scope only; no code correspondence adapter".into());
                }
                if check.targets.len() != 2 {
                    return Err(
                        "TLC requires exactly one .tla model and one .cfg configuration".into(),
                    );
                }
                let model = check
                    .targets
                    .iter()
                    .find(|p| p.trim_end_matches('/').ends_with(".tla"))
                    .ok_or("TLC needs a main-owned .tla target")?;
                let config = check
                    .targets
                    .iter()
                    .find(|p| p.trim_end_matches('/').ends_with(".cfg"))
                    .ok_or("TLC needs a main-owned .cfg target")?;
                let cfg = fs::read_to_string(inside(&project, config, false)?)
                    .map_err(|e| e.to_string())?;
                validate_tlc_obligations(&cfg, &check.obligations)?;
                let jar =
                    crate::verifiers::configured_checker_path("VERITY_TLC_JAR", &checkout_root)
                        .map_err(|e| e.to_string())?;
                let help = run(
                    context,
                    &deadline,
                    command("java", &external_native_path(&project))
                        .arg("-cp")
                        .arg(external_native_path(&jar))
                        .args(["tlc2.TLC", "-help"]),
                    &format!("{stem}-version"),
                )?;
                result.version = Some(tlc_help_version(
                    &format!("{}{}", help.stdout, help.stderr),
                    help.status.code(),
                )?);
                let output = run(
                    context,
                    &deadline,
                    &mut tlc_model_command(
                        &project,
                        &jar,
                        &inside(&project, config, false)?,
                        &inside(&project, model, false)?,
                    ),
                    &stem,
                )?;
                validate_tlc_capture(&output)?;
                for bound in &check.bounds {
                    if let Some(raw_count) = bound.strip_prefix("reachable_states=") {
                        let expected = raw_count.parse::<u64>().ok();
                        if expected.is_none() || expected != tlc_distinct_states(&output.stdout) {
                            return Err(format!(
                                "TLC declared bound disagrees with observed reachable states: {bound}"
                            ));
                        }
                    }
                }
                result.executed = check.obligations.len();
            }
            FormalAdapter::Tlaps => {
                return Err("unavailable: TLAPS adapter is not implemented".into())
            }
        }
        if result.executed == 0 {
            return Err("zero formal obligations executed".into());
        }
        Ok(())
    })();
    result.evidence = evidence_files(context.evidence, &stem);
    match deadline
        .remaining(context.cancelled)
        .map(|_| ())
        .and(outcome)
    {
        Ok(()) => {
            result.outcome = CheckingOutcome::Passed;
            result.bounds.clone_from(&check.bounds);
            result.reason =
                "main-owned obligations checked on the pinned candidate; scope and bounds apply"
                    .into();
        }
        Err(reason) => {
            result.unavailable = reason.starts_with("unavailable:");
            result.reason = reason;
        }
    }
    result
}

fn verus_decl_matches_name(tokens: &[(&str, usize)], name: &str) -> bool {
    let mut idx = 0;
    while let Some(&(tok, _)) = tokens.get(idx) {
        match tok {
            "pub" => {
                idx += 1;
                if tokens.get(idx).map(|(t, _)| *t) == Some("(") {
                    idx += 1;
                    let mut depth = 1usize;
                    while let Some(&(inner, _)) = tokens.get(idx) {
                        idx += 1;
                        if inner == "(" {
                            depth += 1;
                        } else if inner == ")" {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                    }
                    if depth != 0 {
                        return false;
                    }
                }
            }
            "proof" | "exec" | "open" | "closed" | "spec" | "broadcast" | "async" | "unsafe"
            | "const" => {
                idx += 1;
            }
            _ => break,
        }
    }
    tokens.get(idx).map(|(t, _)| *t) == Some("fn")
        && tokens.get(idx + 1).map(|(t, _)| *t) == Some(name)
}

fn verus_obligation_targets(check: &FormalCheck) -> Result<Vec<(&Obligation, &str)>, String> {
    let targets = check
        .targets
        .iter()
        .map(|path| {
            let path = path.trim_end_matches('/');
            let artifact = check
                .artifacts
                .iter()
                .find(|artifact| {
                    artifact.path.trim_end_matches('/') == path && path.ends_with(".rs")
                })
                .ok_or_else(|| format!("Verus target is not a frozen Rust artifact: {path}"))?;
            Ok((
                path,
                strip_rust_source(&artifact.content.replace("\r\n", "\n"), true),
            ))
        })
        .collect::<Result<Vec<_>, String>>()?;
    if check.obligations.is_empty() {
        return Err("Verus requires at least one obligation".into());
    }
    check.obligations.iter().map(|obligation| {
        let statement = obligation.statement.replace("\r\n", "\n");
        let stripped_owned = strip_rust_source(statement.trim(), true);
        let stripped = stripped_owned.trim();
        let tokens = rust_tokens_from_stripped(stripped);
        let has_contract = verus_decl_matches_name(&tokens, &obligation.name)
            && tokens.iter().any(|(token, _)| *token == "ensures");
        let matches: Vec<_> = targets.iter().filter(|(_, source)| {
            let definitions = rust_tokens_from_stripped(source);
            let definitions = definitions.windows(2).filter(|pair| {
                pair[0].0 == "fn" && pair[1].0 == obligation.name
            }).count();
            definitions == 1 && !stripped.is_empty() && source.match_indices(stripped).any(|(offset, _)| {
                let before = &source[..offset];
                let after = &source[offset + stripped.len()..];
                !before.chars().next_back().is_some_and(|c| c.is_alphanumeric() || c == '_')
                    && after.trim_start().starts_with('{')
            })
        }).collect();
        match (has_contract, matches.as_slice()) {
            (true, [(path, _)]) => Ok((obligation, *path)),
            _ => Err(format!("Verus obligation {} must match one frozen function declaration with its ensures clause", obligation.name)),
        }
    }).collect()
}

const LEAN_TRUSTED_CHECKER: &str = r#"import Lean
open Lean Elab Term Meta
namespace VerityTrustedCheck
def checkSource (path : String) : TermElabM Unit := do
  let parsed <- Lean.Parser.testParseFile (<- getEnv) (System.FilePath.mk path)
  let header : Lean.Elab.HeaderSyntax := ⟨parsed[0]⟩
  for dependency in header.imports do
    let module := dependency.module.toString
    unless ["Init", "Lean", "Std"].any (fun root => module == root || module.startsWith (root ++ ".")) do
      throwError "unsupported Lean candidate import outside Init, Lean, Std: {module}"
  let allowed := ["Lean.Parser.Command.declaration", "Lean.Parser.Command.namespace",
    "Lean.Parser.Command.section",
    "Lean.Parser.Command.end", "Lean.Parser.Command.open", "Lean.Parser.Command.variable",
    "Lean.Parser.Command.universe", "Lean.Parser.Command.moduleDoc", "Lean.Parser.Command.eoi"]
  for command in parsed[1].getArgs do
    unless allowed.contains command.getKind.toString do
      throwError "unsupported Lean candidate command: {command.getKind}"
def check (name : Name) (statement : Syntax) (allowed : List String) : TermElabM Unit := do
  let actual := (<- getConstInfo name).type
  let expected <- elabType statement
  unless <- isDefEq actual expected do
    throwError "Lean statement check failed: type mismatch"
  let axioms <- collectAxioms name
  for dependency in axioms do
    if dependency.toString == "sorryAx" || !allowed.contains dependency.toString then
      throwError "unauthorized Lean axiom"
  logInfo m!"'{name}' depends on axioms: {axioms.qsort Name.lt |>.map MessageData.ofConstName |>.toList}"
end VerityTrustedCheck
"#;

fn validate_tlc_capture(output: &Capture) -> Result<(), String> {
    validate_tlc(&output.stdout, output.status.success()).map_err(|reason| {
        format!(
            "{reason} ({}); stdout (first 4096 chars): {}; stderr (first 4096 chars): {}",
            output.status,
            output.stdout.chars().take(4096).collect::<String>(),
            output.stderr.chars().take(4096).collect::<String>()
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obligation(name: &str) -> Obligation {
        Obligation {
            name: name.into(),
            statement: "fixed statement".into(),
        }
    }

    fn evidence_directory() -> PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let directory = std::env::temp_dir().join(format!(
            "verity-evidence-{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&directory).unwrap();
        directory
    }

    #[test]
    fn formal_kani_rejects_non_rs_include_with_unreviewed_assume() {
        let directory = evidence_directory();
        let repo = directory.join("repo");
        let evidence = directory.join("evidence");
        fs::create_dir_all(repo.join("src")).unwrap();
        fs::create_dir(&evidence).unwrap();

        let git_ok = |args: &[&str]| {
            let out = crate::git::run_git(&repo, args).unwrap();
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
        };
        git_ok(&["init"]);
        git_ok(&["config", "user.email", "test@example.com"]);
        git_ok(&["config", "user.name", "Test"]);
        fs::write(
            repo.join("src/lib.rs"),
            "#[kani::proof]\nfn verify_it() {\n    include!(\"payload.inc\");\n}\n",
        )
        .unwrap();
        fs::write(repo.join("src/payload.inc"), "kani::assume(false);\n").unwrap();
        git_ok(&["add", "."]);
        git_ok(&["commit", "-m", "init"]);

        let repo = repo.canonicalize().unwrap();
        let evidence = evidence.canonicalize().unwrap();
        let cancelled = AtomicBool::new(false);
        let context = CheckContext {
            repo: &repo,
            checkout: &repo,
            evidence: &evidence,
            timeout: Duration::from_secs(15),
            cancelled: &cancelled,
        };
        let check = FormalCheck {
            id: "kani-include".into(),
            adapter: FormalAdapter::Kani,
            project_dir: ".".into(),
            targets: vec!["src/lib.rs".into()],
            artifacts: vec![],
            obligations: vec![obligation("verify_it")],
            allowed_axioms: vec![],
            scope: ClaimScope::Code,
            assumptions: vec![],
            bounds: vec![],
        };
        let result = run_formal(&context, &check, 0);
        assert_eq!(result.outcome, CheckingOutcome::Failed, "{result:?}");
        assert!(
            result.reason.contains("formal hygiene") && result.reason.contains("payload.inc"),
            "expected formal hygiene rejection on payload.inc, got: {}",
            result.reason
        );

        // Missing or out-of-tree include! targets must fail closed rather than silently skipping.
        let outside = directory.join("outside.inc");
        fs::write(
            &outside,
            "let _ = 1;
",
        )
        .unwrap();
        for (inc_expr, expected_substr) in [
            ("missing.inc", "unresolvable include!"),
            ("../../outside.inc", "escapes checkout"),
        ] {
            fs::write(
                repo.join("src/lib.rs"),
                format!("#[kani::proof]\nfn verify_it() {{\n    include!(\"{inc_expr}\");\n}}\n"),
            )
            .unwrap();
            git_ok(&["add", "src/lib.rs"]);
            git_ok(&["commit", "-m", inc_expr]);
            let res = run_formal(&context, &check, 1);
            assert_eq!(res.outcome, CheckingOutcome::Failed, "{res:?}");
            assert!(
                res.reason.contains(expected_substr),
                "expected '{expected_substr}' for {inc_expr}, got: {}",
                res.reason
            );
        }
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn normalize_vitest_accepts_passing_and_rejects_empty_or_undeclared_targets() {
        let dir = evidence_directory();
        let target = dir.join("tests/sample.test.ts");
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::write(&target, "export {};\n").unwrap();
        let canon_project = dir.canonicalize().unwrap();
        let canon_target = target.canonicalize().unwrap();
        let passing = serde_json::json!({
            "success": true,
            "testResults": [{
                "name": canon_target.to_string_lossy(),
                "assertionResults": [
                    { "fullName": "adds numbers", "status": "passed" }
                ]
            }]
        });
        let report = normalize_vitest(
            &passing,
            std::slice::from_ref(&canon_target),
            &canon_project,
        )
        .unwrap();
        assert_eq!(report["executed"], 1);
        assert_eq!(report["failed"], 0);
        assert_eq!(report["skipped"], 0);

        let one_failure = serde_json::json!({
            "success": false,
            "testResults": [{
                "name": canon_target.to_string_lossy(),
                "assertionResults": [
                    { "fullName": "fails once", "status": "failed" }
                ]
            }]
        });
        let report = normalize_vitest(
            &one_failure,
            std::slice::from_ref(&canon_target),
            &canon_project,
        )
        .unwrap();
        assert_eq!(report["executed"], 1);
        assert_eq!(report["failed"], 1);

        let suite_failure = serde_json::json!({
            "success": false,
            "testResults": [{
                "name": canon_target.to_string_lossy(),
                "assertionResults": [
                    { "fullName": "passes", "status": "passed" }
                ]
            }]
        });
        let report = normalize_vitest(
            &suite_failure,
            std::slice::from_ref(&canon_target),
            &canon_project,
        )
        .unwrap();
        assert_eq!(report["executed"], 1);
        assert_eq!(report["failed"], 1);

        let empty = serde_json::json!({
            "success": true,
            "testResults": [{
                "name": canon_target.to_string_lossy(),
                "assertionResults": []
            }]
        });
        let err = normalize_vitest(&empty, std::slice::from_ref(&canon_target), &canon_project)
            .unwrap_err();
        assert!(err.contains("zero tests"), "{err}");

        let undeclared = dir.join("tests/other.test.ts");
        fs::write(&undeclared, "export {};\n").unwrap();
        let wrong = serde_json::json!({
            "success": true,
            "testResults": [{
                "name": undeclared.canonicalize().unwrap().to_string_lossy(),
                "assertionResults": [{ "fullName": "x", "status": "passed" }]
            }]
        });
        let err = normalize_vitest(&wrong, std::slice::from_ref(&canon_target), &canon_project)
            .unwrap_err();
        assert!(err.contains("undeclared target"), "{err}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn python_unittest_runner_passes_real_test_and_rejects_skipped_case() {
        let dir = evidence_directory();
        let checkout = dir.join("proj");
        let evidence = dir.join("evidence");
        fs::create_dir(&checkout).unwrap();
        fs::create_dir(&evidence).unwrap();
        let test_file = checkout.join("test_sample.py");
        fs::write(
            &test_file,
            "import unittest\nclass S(unittest.TestCase):\n    def test_ok(self):\n        self.assertEqual(2 + 2, 4)\n",
        )
        .unwrap();
        let check = TestCheck {
            id: "py-unit".into(),
            language: Language::Python,
            adapter: TestAdapter::Unittest,
            project_dir: ".".into(),
            targets: vec!["test_sample.py".into()],
            protected_paths: vec![],
        };
        let cancelled = AtomicBool::new(false);
        let context = CheckContext {
            repo: &checkout,
            checkout: &checkout,
            evidence: &evidence,
            timeout: Duration::from_secs(30),
            cancelled: &cancelled,
        };
        let res = run_test(&context, &check, 0);
        assert_eq!(res.outcome, CheckingOutcome::Passed, "{res:?}");
        assert_eq!(res.executed, 1);
        assert_eq!(res.failed, 0);
        assert_eq!(res.skipped, 0);

        fs::write(
            &test_file,
            "import unittest\nclass S(unittest.TestCase):\n    @unittest.skip('later')\n    def test_skip(self):\n        self.assertTrue(True)\n",
        )
        .unwrap();
        let skipped = run_test(&context, &check, 1);
        assert_eq!(skipped.outcome, CheckingOutcome::Failed, "{skipped:?}");
        assert_eq!(skipped.executed, 0);
        assert_eq!(skipped.skipped, 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn cargo_test_check_rejects_empty_targets() {
        let directory = evidence_directory();
        let checkout = directory.join("proj");
        let evidence = directory.join("evidence");
        fs::create_dir(&checkout).unwrap();
        fs::create_dir(&evidence).unwrap();
        let cancelled = AtomicBool::new(false);
        let context = CheckContext {
            repo: &checkout,
            checkout: &checkout,
            evidence: &evidence,
            timeout: Duration::from_secs(5),
            cancelled: &cancelled,
        };
        let check = TestCheck {
            id: "empty-cargo".into(),
            language: Language::Rust,
            adapter: TestAdapter::Cargo,
            project_dir: ".".into(),
            targets: vec![],
            protected_paths: vec![],
        };
        let result = run_test(&context, &check, 0);
        assert_eq!(result.outcome, CheckingOutcome::Failed, "{result:?}");
        assert!(result.reason.contains("at least one target"), "{result:?}");
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn verus_obligation_targets_accepts_visibility_mode_modifiers_and_comments() {
        let source = "verus! {\npub(crate) broadcast proof fn lemma_ok(x: int) /* note */\n    ensures x == x,\n{\n}\n}\n";
        let check = FormalCheck {
            id: "verus-mods".into(),
            adapter: FormalAdapter::Verus,
            project_dir: ".".into(),
            targets: vec!["proof.rs".into()],
            artifacts: vec![ContractArtifact {
                path: "proof.rs".into(),
                content: source.into(),
            }],
            obligations: vec![Obligation {
                name: "lemma_ok".into(),
                statement:
                    "pub(crate) broadcast proof fn lemma_ok(x: int) /* note */\n    ensures x == x,"
                        .into(),
            }],
            allowed_axioms: vec![],
            scope: ClaimScope::Code,
            assumptions: vec![],
            bounds: vec![],
        };
        let resolved = verus_obligation_targets(&check).unwrap();
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0].1, "proof.rs");

        let mut missing_ensures = check.clone();
        missing_ensures.obligations[0].statement =
            "pub(crate) broadcast proof fn lemma_ok(x: int)".into();
        assert!(verus_obligation_targets(&missing_ensures).is_err());
    }

    #[test]
    fn node_runner_checks_canonical_paths_and_keeps_case_identities() {
        let directory = evidence_directory();
        let checkout = directory.join("project with spaces");
        let evidence = directory.join("evidence");
        fs::create_dir_all(checkout.join("tests")).unwrap();
        fs::create_dir(&evidence).unwrap();
        let checkout = checkout.canonicalize().unwrap();
        let evidence = evidence.canonicalize().unwrap();
        let cancelled = AtomicBool::new(false);
        let context = CheckContext {
            repo: &checkout,
            checkout: &checkout,
            evidence: &evidence,
            timeout: Duration::from_secs(15),
            cancelled: &cancelled,
        };
        let check = TestCheck {
            id: "canonical-node".into(),
            language: Language::JavaScript,
            adapter: TestAdapter::Node,
            project_dir: ".".into(),
            targets: vec!["tests/required test.cjs".into()],
            protected_paths: vec![],
        };
        for (body, expected) in [
            ("test('required', () => {});", CheckingOutcome::Passed),
            (
                "test('required', () => {throw Error('counterexample')});",
                CheckingOutcome::Failed,
            ),
        ] {
            fs::write(
                checkout.join("tests/required test.cjs"),
                format!("const {{test}} = require('node:test'); {body}\n"),
            )
            .unwrap();
            let result = run_test(&context, &check, 0);
            assert_eq!(result.outcome, expected, "{result:?}");
            assert_eq!(result.executed, 1, "{result:?}");
            assert_eq!(
                result.failed,
                usize::from(expected == CheckingOutcome::Failed)
            );
            assert_eq!(result.skipped, 0);
            assert_eq!(
                result.case_ids,
                vec![r#"["tests/required test.cjs","required"]"#]
            );
        }
        fs::remove_dir_all(directory).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn external_native_paths_preserve_drive_and_unc_locations() {
        for (canonical, native) in [
            (
                r"\\?\C:\project with spaces\cli.mjs",
                r"C:\project with spaces\cli.mjs",
            ),
            (r"\\?\UNC\server\share\cli.mjs", r"\\server\share\cli.mjs"),
            (r"C:\project\cli.mjs", r"C:\project\cli.mjs"),
            (r"\\server\share\cli.mjs", r"\\server\share\cli.mjs"),
        ] {
            assert_eq!(
                external_native_path(Path::new(canonical)),
                Path::new(native)
            );
        }
    }

    #[test]
    fn tlc_command_keeps_canonical_artifacts_and_native_filesystem_paths() {
        let directory = evidence_directory();
        let project = directory.join("project with spaces");
        fs::create_dir_all(project.join("nested models")).unwrap();
        for (path, content) in [
            ("nested models/Counter.tla", "frozen model"),
            ("nested models/Counter.cfg", "frozen config"),
            ("tla tools.jar", "checker classpath"),
        ] {
            fs::write(project.join(path), content).unwrap();
        }
        let project = inside(&directory, "project with spaces", true).unwrap();
        let config = inside(&project, "nested models/Counter.cfg", false).unwrap();
        let model = inside(&project, "nested models/Counter.tla", false).unwrap();
        let jar = inside(&project, "tla tools.jar", false).unwrap();
        let command = tlc_model_command(&project, &jar, &config, &model);
        assert_eq!(command.get_program(), "java");
        let args: Vec<_> = command.get_args().collect();
        assert_eq!(args.len(), 8);
        for (index, expected) in [
            (0, "-cp"),
            (2, "tlc2.TLC"),
            (3, "-workers"),
            (4, "1"),
            (5, "-config"),
        ] {
            assert_eq!(args[index], expected);
        }
        for (native, canonical) in [
            (command.get_current_dir().unwrap(), project.as_path()),
            (Path::new(args[1]), jar.as_path()),
            (Path::new(args[6]), config.as_path()),
            (Path::new(args[7]), model.as_path()),
        ] {
            assert!(native.is_absolute());
            assert_eq!(native.canonicalize().unwrap(), canonical);
            #[cfg(windows)]
            {
                assert!(canonical.to_str().unwrap().starts_with(r"\\?\"));
                assert!(!native.to_str().unwrap().starts_with(r"\\?\"));
            }
        }
        assert_eq!(
            fs::read_to_string(Path::new(args[6])).unwrap(),
            "frozen config"
        );
        assert_eq!(
            fs::read_to_string(Path::new(args[7])).unwrap(),
            "frozen model"
        );
        assert!(inside(&project, "../outside.tla", false).is_err());
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn tlc_rejection_includes_status_and_bounded_checker_streams() {
        #[cfg(unix)]
        use std::os::unix::process::ExitStatusExt;
        #[cfg(windows)]
        use std::os::windows::process::ExitStatusExt;

        let mut output = Capture {
            status: std::process::ExitStatus::from_raw(0),
            stdout: "Model checking completed. No error has been found.\n4 states generated, 2 distinct states found"
                .into(),
            stderr: String::new(),
        };
        assert!(validate_tlc_capture(&output).is_ok());
        output.status = std::process::ExitStatus::from_raw(256);
        output.stderr = "checker error".into();
        let reason = validate_tlc_capture(&output).unwrap_err();
        assert!(reason.contains(&output.status.to_string()), "{reason}");
        assert!(reason.contains(&output.stdout), "{reason}");
        assert!(reason.contains(&output.stderr), "{reason}");
        output.stdout = format!("{}stdout-omitted", "界".repeat(4096));
        output.stderr = format!("{}stderr-omitted", "é".repeat(4096));
        let reason = validate_tlc_capture(&output).unwrap_err();
        assert!(reason.contains(&"界".repeat(4096)));
        assert!(reason.contains(&"é".repeat(4096)));
        assert!(!reason.contains("omitted"));
        assert!(reason.chars().count() < 8500);
    }

    #[test]
    fn recursive_kani_evidence_contains_readable_diagnostics_and_no_directories() {
        let directory = evidence_directory();
        let run = directory.join("formal-1-kani/formal-kani-123/nested");
        fs::create_dir_all(&run).unwrap();
        for name in ["report.json", "checker.stdout", "checker.stderr"] {
            fs::write(run.join(name), "diagnostic").unwrap();
        }
        fs::write(directory.join("formal-1-version.stdout"), "checker version").unwrap();
        fs::write(directory.join("formal-10.stdout"), "unrelated check").unwrap();
        let files = evidence_files(&directory, "formal-1");
        assert_eq!(files.len(), 4);
        for name in ["report.json", "checker.stdout", "checker.stderr"] {
            assert!(files.iter().any(|file| Path::new(file)
                .file_name()
                .is_some_and(|value| value == name)));
        }
        assert!(files.iter().all(|file| fs::read_to_string(file).is_ok()));
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn python_reports_reject_missing_duplicate_and_malformed_reports_with_diagnostics() {
        #[cfg(unix)]
        use std::os::unix::process::ExitStatusExt;
        #[cfg(windows)]
        use std::os::windows::process::ExitStatusExt;

        let mut output = Capture {
            status: std::process::ExitStatus::from_raw(0),
            stdout: String::new(),
            stderr: "ValueError: path is on mount".into(),
        };
        for stdout in ["", "VERITY_RESULT={}\nVERITY_RESULT={}\n"] {
            output.stdout = stdout.into();
            let error = python_report(&output).unwrap_err();
            assert!(error.starts_with("missing or duplicate Python runner report"));
            assert!(error.contains(&output.status.to_string()), "{error}");
            assert!(error.contains(&output.stderr), "{error}");
        }
        output.stderr = "diagnostic\n".repeat(1000);
        assert!(python_report(&output).unwrap_err().len() < 4500);
        output.stdout = "VERITY_RESULT=invalid\n".into();
        assert!(python_report(&output)
            .unwrap_err()
            .starts_with("malformed Python report"));
        output.stdout = "runner chatter\nVERITY_RESULT={\"executed\":1}\n".into();
        assert_eq!(python_report(&output).unwrap()["executed"], 1);
    }

    #[test]
    fn missing_checker_is_unavailable() {
        let cancelled = AtomicBool::new(false);
        let directory = evidence_directory();
        let context = CheckContext {
            repo: Path::new("."),
            checkout: Path::new("."),
            evidence: &directory,
            timeout: Duration::from_secs(1),
            cancelled: &cancelled,
        };
        let deadline = Deadline::new(Instant::now(), context.timeout);
        let error = version(
            &context,
            &deadline,
            Path::new("."),
            "verity-checker-that-does-not-exist",
            &["--version"],
            "unused",
        )
        .unwrap_err();
        assert!(error.starts_with("unavailable:"), "{error}");
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn aborts_take_precedence_over_input_errors_and_cannot_pass() {
        let cancelled = AtomicBool::new(true);
        let directory = evidence_directory();
        let context = CheckContext {
            repo: &directory,
            checkout: &directory,
            evidence: &directory,
            timeout: Duration::ZERO,
            cancelled: &cancelled,
        };
        let check = TestCheck {
            id: "aborted".into(),
            language: Language::JavaScript,
            adapter: TestAdapter::Node,
            project_dir: "missing".into(),
            targets: vec!["missing.test.mjs".into()],
            protected_paths: vec![],
        };
        let result = run_test(&context, &check, 0);
        assert_eq!(result.outcome, CheckingOutcome::Failed);
        assert_eq!(result.reason, "cancelled");
        cancelled.store(false, std::sync::atomic::Ordering::Relaxed);
        let result = run_test(&context, &check, 0);
        assert_eq!(result.outcome, CheckingOutcome::Failed);
        assert!(result.reason.contains("wall-clock timeout"));
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn baseline_freeze_resolves_rust_stem_submodules_python_local_imports_and_rejects_oversized_blobs(
    ) {
        let rust_deps = extract_rust_deps("tests/common/helpers.rs", "mod sub;\n");
        assert!(rust_deps.contains(&"tests/common/helpers/sub.rs".to_string()));
        assert!(rust_deps.contains(&"tests/common/helpers/sub/mod.rs".to_string()));

        let py_deps = extract_python_deps(
            "pkg/tests/test_app.py",
            "pkg/",
            "from fixtures.data import helper\nimport shared_utils as su\n",
        );
        assert!(py_deps.contains(&"pkg/fixtures/__init__.py".to_string()));
        assert!(py_deps.contains(&"pkg/fixtures/data.py".to_string()));
        assert!(py_deps.contains(&"pkg/fixtures/data/helper.py".to_string()));
        assert!(py_deps.contains(&"pkg/shared_utils.py".to_string()));

        let directory = evidence_directory();
        let repo = directory.join("repo");
        fs::create_dir_all(&repo).unwrap();
        assert!(crate::git::run_git(&repo, &["init"])
            .unwrap()
            .status
            .success());
        fs::write(repo.join("huge.txt"), vec![b'a'; 4 * 1024 * 1024 + 1]).unwrap();
        let base = crate::git::commit_worktree_changes(&repo, "huge").unwrap();
        let check = TestCheck {
            id: "py".into(),
            language: Language::Python,
            adapter: TestAdapter::Unittest,
            project_dir: ".".into(),
            targets: vec!["test_a.py".into()],
            protected_paths: vec![],
        };
        let err = freeze_baseline(&repo, &base, &[check]).unwrap_err();
        assert!(err.contains("4 MiB"), "{err}");
        fs::remove_dir_all(directory).unwrap();
    }
}
