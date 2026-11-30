use crate::process::{capture, clean_environment, Capture, Deadline};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};
use verity_core::check_policy::{
    accept_counts, baseline_file, relevant_config, tlc_distinct_states, tlc_help_version,
    validate_tlc_obligations, validate_verus_typed,
};
pub use verity_core::check_policy::{
    parse_libtest, validate_lean_axioms, validate_tlc, validate_verus,
};
use verity_core::delegation::*;
use verity_core::hygiene::{
    extract_rust_include_paths, hygiene_lint_lean, hygiene_lint_rust, hygiene_lint_tlc,
    hygiene_lint_verus, parse_rust_string_literal, rust_tokens_from_stripped, skip_ws,
    strip_rust_source, validate_lean_elaboration_boundary,
};
use verity_core::{CommitOid, RelPath, VerdictStatus};

pub struct CheckContext<'a> {
    pub repo: &'a Path,
    pub checkout: &'a Path,
    pub evidence: &'a Path,
    pub timeout: Duration,
    pub cancelled: &'a AtomicBool,
}

struct CheckRun<'a, 'b> {
    context: &'a CheckContext<'b>,
    deadline: Deadline,
}

impl<'a, 'b> CheckRun<'a, 'b> {
    fn new(context: &'a CheckContext<'b>) -> Self {
        Self {
            context,
            deadline: Deadline::new(Instant::now(), context.timeout),
        }
    }

    fn remaining(&self) -> Result<Duration, String> {
        self.deadline.remaining(self.cancelled)
    }
}

impl<'b> std::ops::Deref for CheckRun<'_, 'b> {
    type Target = CheckContext<'b>;

    fn deref(&self) -> &Self::Target {
        self.context
    }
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

fn blob(repo: &Path, commit: &CommitOid, path: &str) -> Result<String, String> {
    let bytes = git(
        repo,
        &[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{}:{path}", commit.as_str()),
        ],
    )?;
    Ok(String::from_utf8_lossy(&bytes).trim().to_string())
}

pub fn freeze_baseline(
    repo: &Path,
    base: &CommitOid,
    checks: &[TestCheck],
) -> Result<BTreeMap<String, String>, String> {
    let mut frozen = BTreeMap::new();
    let files = tracked(repo, base)?;
    for check in checks {
        let mut test_inputs = Vec::new();
        let project = check.project_dir.trim_end_matches('/');
        let prefix = if project == "." {
            String::new()
        } else {
            format!("{project}/")
        };
        for path in &files {
            if relevant_config(path, &check.project_dir) {
                test_inputs.push(path.clone());
                continue;
            }
            let Some(local) = path.strip_prefix(&prefix) else {
                continue;
            };
            let bytes = git(repo, &["show", &format!("{}:{path}", base.as_str())])?;
            let content = String::from_utf8_lossy(&bytes);
            if baseline_file(local, &content)
                || check
                    .targets
                    .iter()
                    .any(|target| target.trim_end_matches('/') == local)
                || check.protected_paths.iter().any(|protected| {
                    let protected = protected.trim_end_matches('/');
                    local == protected || local.starts_with(&format!("{protected}/"))
                })
            {
                test_inputs.push(path.clone());
            }
        }
        freeze_test_dependencies(repo, base, check, test_inputs, &files, &mut frozen)?;
    }
    Ok(frozen)
}

pub(crate) fn freeze_cargo_targets(
    repo: &Path,
    base: &CommitOid,
    check: &TestCheck,
    targets: &[Option<String>],
    frozen: &mut BTreeMap<String, String>,
) -> Result<(), String> {
    let files = tracked(repo, base)?;
    let roots = targets.iter().flatten().cloned().collect();
    freeze_test_dependencies(repo, base, check, roots, &files, frozen)
}

fn freeze_test_dependencies(
    repo: &Path,
    base: &CommitOid,
    check: &TestCheck,
    mut pending: Vec<String>,
    files: &[String],
    frozen: &mut BTreeMap<String, String>,
) -> Result<(), String> {
    let mut seen = BTreeSet::new();
    let project = check.project_dir.trim_end_matches('/');
    let source_root = if project == "." {
        "src".into()
    } else {
        format!("{project}/src")
    };
    let tracked: BTreeSet<_> = files.iter().map(String::as_str).collect();
    while let Some(path) = pending.pop() {
        if !seen.insert(path.clone()) {
            continue;
        }
        if !tracked.contains(path.as_str()) {
            return Err(format!("baseline test input is not a tracked file: {path}"));
        }
        frozen.insert(path.clone(), blob(repo, base, &path)?);
        let parent = Path::new(&path).parent().unwrap_or(Path::new(""));
        let bytes = git(repo, &["show", &format!("{}:{path}", base.as_str())])?;
        let source = String::from_utf8_lossy(&bytes);
        let dependencies = match check.adapter {
            TestAdapter::Cargo => rust_test_dependencies(parent, &source, files),
            TestAdapter::Node | TestAdapter::Vitest => source
                .split(['\'', '"', '`'])
                .filter(|text| text.starts_with("./") || text.starts_with("../"))
                .map(|text| text.split(['?', '#']).next().unwrap_or(text))
                .filter_map(|text| repo_relative(&parent.join(text)))
                .flat_map(|stem| {
                    let mut paths = vec![stem.clone()];
                    for suffix in ["js", "mjs", "cjs", "jsx", "ts", "mts", "cts", "tsx", "json"] {
                        paths.push(format!("{stem}.{suffix}"));
                        paths.push(format!("{stem}/index.{suffix}"));
                    }
                    paths
                })
                // Imports into the conventional production source tree exercise candidate code.
                .filter(|path| !verity_core::scope::within_str(path, &source_root))
                .collect(),
            TestAdapter::Pytest | TestAdapter::Unittest => {
                python_test_dependencies(parent, &source)
            }
        };
        pending.extend(
            dependencies
                .into_iter()
                .filter(|path| tracked.contains(path.as_str())),
        );
    }
    Ok(())
}

fn repo_relative(path: &Path) -> Option<String> {
    let mut components = Vec::new();
    for part in path.components() {
        match part {
            Component::Normal(name) => components.push(name.to_str()?),
            Component::CurDir => {}
            Component::ParentDir => {
                components.pop()?;
            }
            _ => return None,
        }
    }
    Some(components.join("/"))
}

fn rust_test_dependencies(parent: &Path, source: &str, files: &[String]) -> Vec<String> {
    let code = strip_rust_source(source, true);
    let tokens = rust_tokens_from_stripped(&code);
    let mut paths = extract_rust_include_paths(source);
    let literals = strip_rust_source(source, false);
    for (offset, _) in literals.match_indices("path") {
        let start = skip_ws(literals.as_bytes(), offset + "path".len());
        if literals.as_bytes().get(start) == Some(&b'=') {
            let start = skip_ws(literals.as_bytes(), start + 1);
            if let Some((path, _)) = parse_rust_string_literal(&literals, start) {
                paths.push(path);
            }
        }
    }
    let modules: Vec<String> = tokens
        .windows(3)
        .filter(|tokens| tokens[0].0 == "mod" && tokens[2].0 == ";")
        .flat_map(|tokens| {
            [
                format!("{}.rs", tokens[1].0),
                format!("{}/mod.rs", tokens[1].0),
            ]
        })
        .collect();
    let dir = repo_relative(parent).unwrap_or_default();
    let descendants = files.iter().filter(|file| {
        let local = if dir.is_empty() {
            file.as_str()
        } else if let Some(local) = file
            .strip_prefix(&dir)
            .and_then(|rest| rest.strip_prefix('/'))
        {
            local
        } else {
            return false;
        };
        modules.iter().chain(&paths).any(|path| {
            local == path
                || local
                    .strip_suffix(path)
                    .is_some_and(|prefix| prefix.ends_with('/'))
        })
    });
    paths
        .iter()
        .filter_map(|path| repo_relative(&parent.join(path)))
        .chain(descendants.cloned())
        .collect()
}

fn python_test_dependencies(parent: &Path, source: &str) -> Vec<String> {
    let mut paths = Vec::new();
    let source = source.replace("\\\n", " ");
    let tokens = rust_tokens_from_stripped(&source);
    for (offset, &(_, import_line)) in tokens
        .iter()
        .enumerate()
        .filter(|(_, token)| token.0 == "from")
    {
        let rest = &tokens[offset + 1..];
        let depth = rest.iter().take_while(|token| token.0 == ".").count();
        if depth == 0 {
            continue;
        }
        let module = &rest[depth..];
        let Some(import) = module
            .iter()
            .take_while(|token| token.1 == import_line)
            .position(|token| token.0 == "import")
        else {
            continue;
        };
        let mut root = parent.join("../".repeat(depth - 1));
        for &(segment, _) in module[..import].iter().filter(|token| token.0 != ".") {
            root.push(segment);
            if let Some(path) = repo_relative(&root) {
                paths.extend([format!("{path}.py"), format!("{path}/__init__.py")]);
            }
        }
        let names = &module[import + 1..];
        let multiline = names.first().is_some_and(|token| token.0 == "(");
        for path in names
            .iter()
            .take_while(|&&(text, line)| {
                text != ")" && text != ";" && (multiline || line == import_line)
            })
            .map(|token| token.0)
            .filter(|name| name.chars().all(|c| c == '_' || c.is_alphanumeric()))
            .filter_map(|name| repo_relative(&root.join(name)))
        {
            paths.extend([format!("{path}.py"), format!("{path}/__init__.py")]);
        }
    }
    paths
}

pub(crate) fn freeze_runner_configs(
    repo: &Path,
    base: &CommitOid,
    projects: &[&str],
) -> Result<BTreeMap<String, String>, String> {
    let mut frozen = BTreeMap::new();
    for path in tracked(repo, base)? {
        if projects
            .iter()
            .any(|project| relevant_config(&path, project))
        {
            frozen.insert(path.clone(), blob(repo, base, &path)?);
        }
    }
    Ok(frozen)
}

pub fn validate_baseline(
    repo: &Path,
    candidate: &CommitOid,
    frozen: &BTreeMap<String, String>,
) -> Result<(), String> {
    for (path, expected) in frozen {
        if blob(repo, candidate, path).as_ref().ok() != Some(expected) {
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

fn python_program(checkout: &Path) -> Result<String, String> {
    if let Ok(raw) = std::env::var("VERITY_PYTHON") {
        return crate::verifiers::independent_checker_file(
            Path::new(&raw),
            &checkout.canonicalize().map_err(|e| e.to_string())?,
            "VERITY_PYTHON",
        )
        .map_err(|e| e.to_string())?
        .into_os_string()
        .into_string()
        .map_err(|_| "unavailable: VERITY_PYTHON path is not UTF-8".into());
    }
    Ok(if cfg!(windows) { "python" } else { "python3" }.into())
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

fn run(context: &CheckRun<'_, '_>, command: &mut Command, stem: &str) -> Result<Capture, String> {
    capture(
        command,
        &context.evidence.join(stem),
        context.remaining()?,
        context.cancelled,
    )
}

fn version(
    context: &CheckRun<'_, '_>,
    cwd: &Path,
    program: &str,
    args: &[&str],
    stem: &str,
) -> Result<String, String> {
    let output = run(context, command(program, cwd).args(args), stem)?;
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
    let context = &CheckRun::new(context);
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
                let output = run(context, &mut cmd, &stem)?;
                let report: Value = serde_json::from_str(output.stdout.trim())
                    .map_err(|e| format!("malformed Node event report: {e}"))?;
                (output, report)
            }
            TestAdapter::Pytest | TestAdapter::Unittest => {
                let python = python_program(context.checkout)?;
                result.version = Some(version(
                    context,
                    &project,
                    &python,
                    &["--version"],
                    &format!("{stem}-version"),
                )?);
                if check.adapter == TestAdapter::Pytest {
                    let pytest_version = version(
                        context,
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
                let output = run(context, &mut cmd, &stem)?;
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
                    &external_native_path(&project),
                    "node",
                    &[cli.to_str().ok_or("non-UTF8 Vitest path")?, "--version"],
                    &format!("{stem}-version"),
                )?);
                let mut cmd = command("node", &external_native_path(&project));
                cmd.arg(cli)
                    .args(["run", "--reporter=json"])
                    .args(targets.iter().map(|target| external_native_path(target)));
                let output = run(context, &mut cmd, &stem)?;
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
    match context.remaining().map(|_| ()).and(outcome) {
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
    if value["success"].as_bool() != Some(true) {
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
    let context = &CheckRun::new(context);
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
                    && (candidate_ext == "lean"
                        || candidate_path
                            .file_name()
                            .and_then(|name| name.to_str())
                            .is_some_and(|name| {
                                name.contains(".olean")
                                    || name.ends_with(".ir")
                                    || name.ends_with(".ilean")
                            })))
                || (check.adapter == FormalAdapter::Tlc && candidate_ext == "tla");
            if !relevant {
                continue;
            }
            let source_path = inside(context.checkout, path, false)?;
            if check.adapter == FormalAdapter::Lean
                && source_path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| {
                        name.contains(".olean") || name.ends_with(".ir") || name.ends_with(".ilean")
                    })
            {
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
                    let Ok(canonical) = candidate.canonicalize() else {
                        continue;
                    };
                    if canonical.starts_with(&checkout_root)
                        && canonical.is_file()
                        && !scanned_rust.contains(&canonical)
                    {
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
                let raw_program = std::env::var("VERITY_KANI")
                    .map_err(|_| "unavailable: VERITY_KANI is unset".to_string())?;
                let program = crate::verifiers::independent_checker_file(
                    Path::new(&raw_program),
                    &checkout_root,
                    "VERITY_KANI",
                )
                .map_err(|e| e.to_string())?;
                let program = program
                    .to_str()
                    .ok_or_else(|| "unavailable: VERITY_KANI path is not UTF-8".to_string())?;
                result.version = Some(version(
                    context,
                    &project,
                    program,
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
                        context.remaining()?,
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
                    &project,
                    "lake",
                    &["env", "lean", "--version"],
                    &format!("{stem}-version"),
                )?);
                let lake = run(
                    context,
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
                let program = match std::env::var("VERITY_VERUS") {
                    Ok(raw) => crate::verifiers::independent_checker_file(
                        Path::new(&raw),
                        &checkout_root,
                        "VERITY_VERUS",
                    )
                    .map_err(|e| e.to_string())?
                    .to_str()
                    .ok_or_else(|| "unavailable: VERITY_VERUS path is not UTF-8".to_string())?
                    .to_string(),
                    Err(_) => "verus".into(),
                };
                result.version = Some(version(
                    context,
                    &project,
                    &program,
                    &["--version"],
                    &format!("{stem}-version"),
                )?);
                for (number, (obligation, target)) in obligations.into_iter().enumerate() {
                    let output = run(
                        context,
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
                let raw_jar = std::env::var("VERITY_TLC_JAR")
                    .map_err(|_| "unavailable: VERITY_TLC_JAR is unset".to_string())?;
                let jar = crate::verifiers::independent_checker_file(
                    Path::new(&raw_jar),
                    &checkout_root,
                    "VERITY_TLC_JAR",
                )
                .map_err(|e| e.to_string())?;
                let help = run(
                    context,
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
                    let expected = if bound
                        == "Two reachable states. No production-code correspondence claim."
                    {
                        Some(2)
                    } else {
                        bound
                            .strip_prefix("reachable_states=")
                            .and_then(|count| count.parse::<u64>().ok())
                    };
                    if expected.is_none() || expected != tlc_distinct_states(&output.stdout) {
                        return Err(format!(
                            "TLC declared bound disagrees with observed reachable states: {bound}"
                        ));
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
    match context.remaining().map(|_| ()).and(outcome) {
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
        let statement = statement.trim();
        let tokens = rust_tokens_from_stripped(statement);
        let has_contract = tokens.starts_with(&[("fn", 1), (obligation.name.as_str(), 1)])
            && tokens.iter().any(|(token, _)| *token == "ensures")
            && strip_rust_source(statement, true) == statement;
        let matches: Vec<_> = targets.iter().filter(|(_, source)| {
            let definitions = rust_tokens_from_stripped(source);
            let definitions = definitions.windows(2).filter(|pair| {
                pair[0].0 == "fn" && pair[1].0 == obligation.name
            }).count();
            definitions == 1 && source.match_indices(statement).any(|(offset, _)| {
                let before = &source[..offset];
                let after = &source[offset + statement.len()..];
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
    fn cargo_resolves_manifest_without_python() {
        const CHILD: &str = "VERITY_TEST_CARGO_NO_PYTHON";
        if std::env::var_os(CHILD).is_none() {
            let exe = std::env::current_exe().unwrap();
            let output = Command::new(&exe)
                .args([
                    "--exact",
                    "checks::tests::cargo_resolves_manifest_without_python",
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .env("VERITY_PYTHON", exe.with_extension("missing-python"))
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success() && stdout.contains("1 passed"),
                "{stdout}\n{}",
                String::from_utf8_lossy(&output.stderr),
            );
            return;
        }

        let checkout = evidence_directory();
        for path in [
            "src/lib.rs",
            "tests/flat.rs",
            "tests/nested/main.rs",
            "custom.rs",
        ] {
            let path = checkout.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "").unwrap();
        }
        let manifest = checkout.join("Cargo.toml");
        fs::write(
            &manifest,
            "[package]\nname = 'fixture'\n[[test]]\nname = 'custom'\npath = 'custom.rs'\n",
        )
        .unwrap();
        let cancelled = AtomicBool::new(false);
        let context = CheckContext {
            repo: &checkout,
            checkout: &checkout,
            evidence: &checkout,
            timeout: Duration::from_secs(5),
            cancelled: &cancelled,
        };
        let check = TestCheck {
            id: "cargo".into(),
            language: Language::Rust,
            adapter: TestAdapter::Cargo,
            project_dir: ".".into(),
            targets: ["lib", "test:flat", "test:nested", "test:custom"]
                .map(str::to_owned)
                .into(),
            protected_paths: vec![],
        };
        let resolved = baseline_cargo_targets(&context, &check).unwrap();
        assert_eq!(
            resolved,
            [
                "src/lib.rs",
                "tests/flat.rs",
                "tests/nested/main.rs",
                "custom.rs"
            ]
            .map(|path| Some(path.to_owned())),
        );
        fs::remove_dir_all(checkout).unwrap();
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
    fn tlc_help_exit_one_reports_version_without_establishing_a_model_pass() {
        let help = "\nNAME\n\tTLC - provides model checking and simulation of TLA+ specifications - Version 2.19 of 08 August 2024\n\nSYNOPSIS\n\tTLC [options] SPEC\n";
        assert_eq!(
            tlc_help_version(help, Some(1)).unwrap(),
            "TLC Version 2.19 of 08 August 2024"
        );
        assert!(tlc_help_version(help, Some(0)).is_ok());
        assert!(validate_tlc(help, false).is_err());
        assert!(validate_tlc(help, true).is_err());
        for (output, exit_code) in [
            (help, Some(2)),
            (help, None),
            ("", Some(1)),
            ("TLC - model checker - Version ", Some(1)),
            ("Error: Could not find or load main class tlc2.TLC", Some(1)),
        ] {
            assert!(
                tlc_help_version(output, exit_code)
                    .unwrap_err()
                    .starts_with("unavailable:"),
                "{output} {exit_code:?}"
            );
        }
    }

    #[test]
    fn verus_requires_a_successful_nonempty_error_free_summary() {
        let verified = "verification results:: 1 verified, 0 errors\n";
        assert!(validate_verus(verified, true).is_ok());
        assert!(validate_verus(verified, false).is_err());
        let partial = "verification results:: 1 verified, 0 errors (partial verification with `--verify-*`)\n";
        assert!(validate_verus(partial, true).is_ok());
        assert!(validate_verus(partial, false).is_err());
        for output in [
            "",
            "verification results:: 0 verified, 0 errors\n",
            "verification results:: 1 verified, 1 errors\n",
            "verification results:: 0 verified, 0 errors (partial verification with `--verify-*`)\n",
            "verification results:: 1 verified, 1 errors (partial verification with `--verify-*`)\n",
            "verification results:: 1 verified, 0 errors (unknown qualifier)\n",
            "verification results:: malformed\n",
        ] {
            assert!(validate_verus(output, true).is_err(), "{output}");
        }
    }

    #[test]
    fn tlc_requires_every_fixed_obligation_including_multiline_lists() {
        let required = vec![obligation("TypeOK"), obligation("Bounded")];
        assert!(validate_tlc_obligations(
            "INIT Init\nNEXT Next\nINVARIANTS\n TypeOK\n Bounded\n",
            &required
        )
        .is_ok());
        for config in [
            "INVARIANT TypeOK\n\\* INVARIANT Bounded\n",
            "INVARIANT TypeOK\n(* INVARIANT Bounded *)\n",
            "INVARIANT TypeOK\nCONSTANT Hint = \"INVARIANT Bounded\"\n",
            "INVARIANT TypeOK\nNEXT Bounded\n",
        ] {
            assert!(
                validate_tlc_obligations(config, &required).is_err(),
                "{config}"
            );
        }
        assert!(validate_tlc_obligations("INVARIANT TypeOK", &[]).is_err());
    }

    #[test]
    fn tlc_requires_a_successful_nonempty_exhaustive_exploration() {
        let completed = "Model checking completed. No error has been found.\n";
        let verified = format!("{completed}1,000 states generated, 1,000 distinct states found");
        assert!(validate_tlc(&verified, true).is_ok());
        assert!(validate_tlc(&verified, false).is_err());
        for output in [
            String::new(),
            completed.into(),
            format!("{completed}2 states generated, 0 distinct states found"),
            "1 distinct states found".into(),
            "Error: Invariant TypeOK is violated.\n2 distinct states found".into(),
        ] {
            for success in [false, true] {
                assert!(validate_tlc(&output, success).is_err(), "{output}");
            }
        }
    }

    #[test]
    fn tlc_rejection_includes_status_and_bounded_checker_streams() {
        #[cfg(unix)]
        use std::os::unix::process::ExitStatusExt;
        #[cfg(windows)]
        use std::os::windows::process::ExitStatusExt;

        let mut output = Capture {
            status: std::process::ExitStatus::from_raw(0),
            stdout: "Model checking completed. No error has been found.\n2 distinct states found"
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
        let run = CheckRun::new(&context);
        let error = version(
            &run,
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
    fn lean_axioms_are_reported_and_match_only_the_main_allowlist() {
        let obligations = vec![obligation("required")];
        assert!(validate_lean_axioms(
            "'required' depends on axioms: [Classical.choice]",
            &obligations,
            &["Classical.choice".into()]
        )
        .is_ok());
        assert!(validate_lean_axioms(
            "'required' depends on axioms: [Classical.choice]",
            &obligations,
            &[]
        )
        .is_err());
        assert!(validate_lean_axioms(
            "'required' depends on axioms: [sorryAx]",
            &obligations,
            &["sorryAx".into()]
        )
        .is_err());
        assert!(validate_lean_axioms("", &obligations, &[]).is_err());
    }
}
