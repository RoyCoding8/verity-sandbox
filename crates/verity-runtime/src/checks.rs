use crate::process::{capture, clean_environment, Capture, Deadline};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};
use verity_core::delegation::*;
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

fn runner_config(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    let name = lower.rsplit('/').next().unwrap_or(&lower);
    let parent = lower.rsplit_once('/').map(|(parent, _)| parent);
    [
        "conftest.py",
        "pytest.ini",
        ".pytest.ini",
        "pyproject.toml",
        "tox.ini",
        "setup.cfg",
        "setup.py",
        "sitecustomize.py",
        "usercustomize.py",
        "package.json",
        "package-lock.json",
        "npm-shrinkwrap.json",
        "pnpm-lock.yaml",
        "yarn.lock",
        "cargo.toml",
        "cargo.lock",
        "requirements.txt",
        "rust-toolchain",
        "rust-toolchain.toml",
        ".npmrc",
        ".yarnrc",
        ".yarnrc.yml",
        ".pnp.cjs",
        "build.rs",
        "lakefile.lean",
        "lakefile.toml",
        "lake-manifest.json",
        "lean-toolchain",
        ".gitattributes",
        ".gitignore",
    ]
    .contains(&name)
        || (["config", "config.toml"].contains(&name)
            && parent.is_some_and(|parent| parent == ".cargo" || parent.ends_with("/.cargo")))
        || (["vitest.config.", "vitest.workspace.", "vite.config."]
            .iter()
            .any(|prefix| {
                name.strip_prefix(prefix).is_some_and(|extension| {
                    ["js", "ts", "mjs", "mts", "cjs", "cts"].contains(&extension)
                })
            }))
        || (name == "tsconfig.json" || (name.starts_with("tsconfig.") && name.ends_with(".json")))
        || (name == "__init__.py"
            && lower
                .split('/')
                .any(|part| ["test", "tests"].contains(&part)))
}

fn relevant_config(path: &str, project: &str) -> bool {
    if !runner_config(path) {
        return false;
    }
    project == "."
        || path.starts_with(&format!("{project}/"))
        || path.rsplit_once('/').is_none_or(|(parent, _)| {
            project == parent
                || project.starts_with(&format!("{parent}/"))
                || parent
                    .strip_suffix("/.cargo")
                    .is_some_and(|root| project == root || project.starts_with(&format!("{root}/")))
                || parent == ".cargo"
        })
}

fn baseline_file(path: &str, content: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path).to_ascii_lowercase();
    let lower = path.to_ascii_lowercase();
    lower
        .split('/')
        .any(|part| ["test", "tests", "__tests__", "spec", "specs"].contains(&part))
        || name.contains(".test.")
        || name.contains(".spec.")
        || name.starts_with("test_")
        || name.ends_with("_test.py")
        || runner_config(path)
        || ["#[test]", "#[cfg(test)]", "node:test", "unittest.TestCase"]
            .iter()
            .any(|pattern| content.contains(pattern))
        || content.lines().any(|line| {
            ["def test_", "async def test_", "test(", "it(", "describe("]
                .iter()
                .any(|pattern| line.trim_start().starts_with(pattern))
        })
}

pub fn freeze_baseline(
    repo: &Path,
    base: &CommitOid,
    checks: &[TestCheck],
) -> Result<BTreeMap<String, String>, String> {
    let mut frozen = BTreeMap::new();
    let files = tracked(repo, base)?;
    for check in checks {
        let prefix = if check.project_dir == "." {
            String::new()
        } else {
            format!("{}/", check.project_dir)
        };
        for path in &files {
            if relevant_config(path, &check.project_dir) {
                frozen.insert(path.clone(), blob(repo, base, path)?);
                continue;
            }
            let Some(local) = path.strip_prefix(&prefix) else {
                continue;
            };
            let bytes = git(repo, &["show", &format!("{}:{path}", base.as_str())])?;
            let content = String::from_utf8_lossy(&bytes);
            if baseline_file(local, &content)
                || check.targets.iter().any(|target| target == local)
                || check.protected_paths.iter().any(|protected| {
                    local == protected || local.starts_with(&format!("{protected}/"))
                })
            {
                frozen.insert(path.clone(), blob(repo, base, path)?);
            }
        }
    }
    Ok(frozen)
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
        .join(relative)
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

fn external_native_path(path: &Path) -> PathBuf {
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

fn accept_counts(
    executed: usize,
    failed: usize,
    skipped: usize,
    success: bool,
) -> Result<(), String> {
    if !success || executed == 0 || failed != 0 || skipped != 0 {
        return Err(format!("required tests did not pass: executed={executed}, failed={failed}, skipped={skipped}, process_success={success}"));
    }
    Ok(())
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
                ];
                if target == "lib" {
                    args.push("--lib".into());
                } else {
                    args.extend(["--test".into(), target.trim_start_matches("test:").into()]);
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
                let python = std::env::var("VERITY_PYTHON").unwrap_or_else(|_| {
                    if cfg!(windows) {
                        "python".into()
                    } else {
                        "python3".into()
                    }
                });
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

pub fn parse_libtest(
    output: &str,
    required: &BTreeSet<String>,
) -> Result<(usize, usize, usize), String> {
    let mut observed = BTreeSet::new();
    let mut failed = 0;
    let mut skipped = 0;
    for line in output.lines() {
        let Some(case) = line.strip_prefix("test ") else {
            continue;
        };
        let Some((name, status)) = case.rsplit_once(" ... ") else {
            continue;
        };
        let name = name.strip_suffix(" - should panic").unwrap_or(name);
        if !required.contains(name) || !observed.insert(name.to_string()) {
            return Err("unexpected or duplicate libtest case".into());
        }
        match status {
            "ok" => {}
            "FAILED" => failed += 1,
            value if value.starts_with("ignored") => skipped += 1,
            _ => return Err("unsupported libtest status".into()),
        }
    }
    if observed != *required || !output.lines().any(|line| line.starts_with("test result: ")) {
        return Err("libtest omitted required cases or final summary".into());
    }
    Ok((observed.len() - skipped, failed, skipped))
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
    result.assumptions = check.assumptions.clone();
    result.bounds = check.bounds.clone();
    let outcome = (|| -> Result<(), String> {
        let project = inside(context.checkout, &check.project_dir, true)?;
        validate_formal_artifacts(context.checkout, std::slice::from_ref(check))?;
        if check.adapter == FormalAdapter::Tlaps {
            return Err("unavailable: TLAPS adapter is not implemented".into());
        }
        let mut paths: BTreeSet<_> = tracked(
            context.repo,
            &crate::git::read_ref(context.checkout, "HEAD")
                .map_err(|e| e.to_string())?
                .ok_or("missing checker HEAD")?,
        )?
        .into_iter()
        .collect();
        paths.extend(
            check
                .artifacts
                .iter()
                .map(|artifact| &artifact.path)
                .chain(&check.targets)
                .map(|path| {
                    if check.project_dir == "." {
                        path.clone()
                    } else {
                        format!("{}/{path}", check.project_dir)
                    }
                }),
        );
        let mut lean_sources = Vec::new();
        for path in paths {
            let source_path = inside(context.checkout, &path, false)?;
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
            if !["rs", "lean", "tla"].contains(&extension) {
                continue;
            }
            let source = fs::read_to_string(&source_path).map_err(|e| e.to_string())?;
            let local = if check.project_dir == "." {
                path.as_str()
            } else {
                path.strip_prefix(&format!("{}/", check.project_dir))
                    .unwrap_or(&path)
            };
            if check.adapter == FormalAdapter::Kani && extension == "rs" {
                for violation in crate::verifiers::hygiene_lint_rust(&path, &source).violations {
                    let authorized = violation.rule == "unreviewed-kani-assume"
                        && check
                            .artifacts
                            .iter()
                            .any(|artifact| artifact.path == local)
                        && source.lines().nth(violation.line - 1).is_some_and(|line| {
                            check.assumptions.contains(&format!(
                                "{local}:{}:{}",
                                violation.line,
                                line.trim()
                            ))
                        });
                    if !authorized {
                        return Err(format!(
                            "formal hygiene {}:{} {}",
                            path, violation.line, violation.detail
                        ));
                    }
                }
            }
            if check.adapter == FormalAdapter::Lean && extension == "lean" {
                if !crate::verifiers::hygiene_lint_lean(&path, &source).is_clean() {
                    return Err(format!("Lean admission/axiom hygiene rejected {path}"));
                }
                validate_lean_elaboration_boundary(&source)
                    .map_err(|reason| format!("{reason}: {path}"))?;
                if local != "lakefile.lean" {
                    lean_sources.push(source_path.clone());
                }
            }
            if check.adapter == FormalAdapter::Verus
                && extension == "rs"
                && !crate::verifiers::hygiene_lint_verus(&path, &source).is_clean()
            {
                return Err(format!(
                    "Verus admission/assumption hygiene rejected {path}"
                ));
            }
            if check.adapter == FormalAdapter::Tlc
                && extension == "tla"
                && tla_code(&source)
                    .split(|ch: char| !ch.is_alphanumeric() && ch != '_')
                    .any(|token| ["ASSUME", "ASSUMPTION"].contains(&token))
            {
                return Err(format!("unavailable: TLC module assumptions require a separately qualified policy: {path}"));
            }
        }
        match check.adapter {
            FormalAdapter::Kani => {
                let program = std::env::var("VERITY_KANI")
                    .map_err(|_| "unavailable: VERITY_KANI is unset".to_string())?;
                result.version = Some(version(
                    context,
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
                for (number, target) in check.targets.iter().enumerate() {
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
                    let allowed =
                        serde_json::to_string(&check.allowed_axioms).map_err(|e| e.to_string())?;
                    let mut source = format!("import VerityTrustedCheck\nimport {module}\n");
                    for obligation in &check.obligations {
                        source.push_str(&format!(
                            r#"run_elab VerityTrustedCheck.check ``{name} (<- `({statement})) {allowed}
"#,
                            statement = obligation.statement,
                            name = obligation.name
                        ));
                    }
                    let trusted = context.evidence.join(format!("{stem}-{number}.lean"));
                    fs::write(&trusted, source).map_err(|e| e.to_string())?;
                    let output = run(
                        context,
                        command("lean", &project).envs(&environment).arg(&trusted),
                        &format!("{stem}-{number}-check"),
                    )?;
                    if !output.status.success() {
                        return Err(format!(
                            "Lean statement check failed: {}{}",
                            output.stdout, output.stderr
                        ));
                    }
                    validate_lean_axioms(
                        &output.stdout,
                        &check.obligations,
                        &check.allowed_axioms,
                    )?;
                    result.executed += check.obligations.len();
                }
            }
            FormalAdapter::Verus => {
                let program = std::env::var("VERITY_VERUS").unwrap_or_else(|_| "verus".into());
                result.version = Some(version(
                    context,
                    &project,
                    &program,
                    &["--version"],
                    &format!("{stem}-version"),
                )?);
                for (number, target) in check.targets.iter().enumerate() {
                    for (obligation_number, obligation) in check.obligations.iter().enumerate() {
                        let output = run(
                            context,
                            command(&program, &project)
                                .arg(inside(&project, target, false)?)
                                .args(["--verify-root", "--verify-function", &obligation.name]),
                            &format!("{stem}-{number}-{obligation_number}"),
                        )?;
                        validate_verus(&output.stdout, output.status.success())?;
                        result.executed += 1;
                    }
                }
            }
            FormalAdapter::Tlc => {
                if check.scope != ClaimScope::Model {
                    return Err("unavailable: TLC adapter establishes model scope only; no code correspondence adapter".into());
                }
                let model = check
                    .targets
                    .iter()
                    .find(|p| p.ends_with(".tla"))
                    .ok_or("TLC needs a main-owned .tla target")?;
                let config = check
                    .targets
                    .iter()
                    .find(|p| p.ends_with(".cfg"))
                    .ok_or("TLC needs a main-owned .cfg target")?;
                let cfg = fs::read_to_string(inside(&project, config, false)?)
                    .map_err(|e| e.to_string())?;
                validate_tlc_obligations(&cfg, &check.obligations)?;
                let jar = std::env::var("VERITY_TLC_JAR")
                    .map_err(|_| "unavailable: VERITY_TLC_JAR is unset".to_string())?;
                let help = run(
                    context,
                    command("java", &external_native_path(&project))
                        .arg("-cp")
                        .arg(external_native_path(Path::new(&jar)))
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
                        Path::new(&jar),
                        &inside(&project, config, false)?,
                        &inside(&project, model, false)?,
                    ),
                    &stem,
                )?;
                validate_tlc_capture(&output)?;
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

fn validate_lean_elaboration_boundary(source: &str) -> Result<(), String> {
    let code = crate::verifiers::scan_lean_lines(source).join("\n");
    let tokens: Vec<_> = code
        .split(|ch: char| !ch.is_alphanumeric() && ch != '_' && ch != '\'')
        .filter(|token| !token.is_empty())
        .collect();
    for token in &tokens {
        if [
            "macro",
            "macro_rules",
            "syntax",
            "declare_syntax_cat",
            "elab",
            "elab_rules",
            "notation",
            "infix",
            "infixl",
            "infixr",
            "prefix",
            "postfix",
            "mixfix",
            "initialize",
            "builtin_initialize",
            "run_cmd",
            "run_elab",
            "run_meta",
            "run_tac",
            "deriving",
            "attribute",
            "export",
        ]
        .contains(token)
        {
            return Err(format!(
                "unavailable: Lean candidate elaborator/syntax hooks are unsupported ({token})"
            ));
        }
    }
    let mut characters = code.chars().filter(|ch| !ch.is_whitespace()).peekable();
    while let Some(character) = characters.next() {
        if character == '#' || (character == '@' && characters.peek() == Some(&'[')) {
            return Err("unavailable: Lean candidate elaborator/syntax hooks are unsupported (command or attribute)".into());
        }
    }
    Ok(())
}

pub fn validate_lean_axioms(
    stdout: &str,
    obligations: &[Obligation],
    allowed: &[String],
) -> Result<(), String> {
    for obligation in obligations {
        let prefix = format!("'{}' ", obligation.name);
        let line = stdout
            .lines()
            .find(|line| line.starts_with(&prefix))
            .ok_or_else(|| format!("Lean did not report axioms for {}", obligation.name))?;
        if line.contains("does not depend on any axioms") {
            continue;
        }
        let axioms = line
            .split_once('[')
            .and_then(|(_, rest)| rest.split_once(']'))
            .map(|(inside, _)| inside)
            .ok_or("malformed Lean axiom report")?;
        for axiom in axioms
            .split(',')
            .map(str::trim)
            .filter(|name| !name.is_empty())
        {
            if axiom == "sorryAx" || !allowed.iter().any(|name| name == axiom) {
                return Err(format!("unauthorized Lean axiom {axiom}"));
            }
        }
    }
    Ok(())
}

pub fn validate_verus(stdout: &str, success: bool) -> Result<(), String> {
    if !success {
        return Err("Verus rejected the obligation".into());
    }
    let summary = stdout
        .lines()
        .find_map(|line| line.strip_prefix("verification results:: "))
        .ok_or("missing Verus verification summary")?;
    let (verified, errors) = summary
        .split_once(" verified, ")
        .ok_or("malformed Verus summary")?;
    let errors = errors
        .trim()
        .strip_suffix(" (partial verification with `--verify-*`)")
        .unwrap_or(errors.trim());
    if verified.parse::<usize>().ok().filter(|n| *n > 0).is_none() || errors != "0 errors" {
        return Err("Verus executed zero obligations or reported errors".into());
    }
    Ok(())
}

fn tla_code(source: &str) -> String {
    let mut chars = source.chars().peekable();
    let mut code = String::new();
    let mut depth = 0;
    let mut string = false;
    while let Some(ch) = chars.next() {
        let next = chars.peek().copied();
        if depth == 0 && !string && ch == '\\' && next == Some('*') {
            for ch in chars.by_ref() {
                if ch == '\n' {
                    break;
                }
            }
            code.push('\n');
        } else if !string && ch == '(' && next == Some('*') {
            depth += 1;
            chars.next();
            code.push(' ');
        } else if depth > 0 && ch == '*' && next == Some(')') {
            depth -= 1;
            chars.next();
        } else if depth > 0 {
            if ch == '\n' {
                code.push(ch);
            }
        } else if string && ch == '\\' {
            chars.next();
        } else if ch == '"' {
            string = !string;
            code.push(' ');
        } else if !string {
            code.push(ch);
        }
    }
    code
}

fn validate_tlc_obligations(config: &str, obligations: &[Obligation]) -> Result<(), String> {
    let code = tla_code(config);
    let headers = [
        "INIT",
        "NEXT",
        "SPECIFICATION",
        "CONSTANT",
        "CONSTANTS",
        "CONSTRAINT",
        "CONSTRAINTS",
        "ACTION_CONSTRAINT",
        "ACTION_CONSTRAINTS",
        "SYMMETRY",
        "VIEW",
        "CHECK_DEADLOCK",
        "POSTCONDITION",
        "ALIAS",
        "INVARIANT",
        "INVARIANTS",
        "PROPERTY",
        "PROPERTIES",
    ];
    let mut checking = false;
    let mut names = BTreeSet::new();
    for token in code.split_whitespace() {
        if headers.contains(&token) {
            checking = ["INVARIANT", "INVARIANTS", "PROPERTY", "PROPERTIES"].contains(&token);
        } else if checking {
            names.insert(token);
        }
    }
    if obligations.is_empty() {
        return Err("TLC requires nonempty fixed obligations".into());
    }
    for obligation in obligations {
        if !names.contains(obligation.name.as_str()) {
            return Err(format!(
                "TLC configuration omits required obligation {}",
                obligation.name
            ));
        }
    }
    Ok(())
}

fn tlc_help_version(output: &str, exit_code: Option<i32>) -> Result<String, String> {
    let version = output.lines().find_map(|line| {
        line.trim()
            .strip_prefix("TLC - ")?
            .split_once(" - Version ")
            .map(|(_, version)| version.trim())
            .filter(|version| !version.is_empty())
    });
    match (exit_code, version) {
        (Some(0 | 1), Some(version)) => Ok(format!("TLC Version {version}")),
        _ => Err(format!(
            "unavailable: TLC help/version query failed (exit {exit_code:?}): {output}"
        )),
    }
}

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

pub fn validate_tlc(stdout: &str, success: bool) -> Result<(), String> {
    if !success
        || !stdout.contains("Model checking completed. No error has been found.")
        || !stdout.lines().any(|line| {
            line.split_once(" distinct states found")
                .and_then(|(before, _)| before.split_whitespace().last())
                .and_then(|count| count.replace(',', "").parse::<u64>().ok())
                .is_some_and(|count| count > 0)
        })
    {
        return Err("TLC did not finish a nonempty exhaustive exploration".into());
    }
    Ok(())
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
        let directory = std::env::temp_dir().join(format!(
            "verity-evidence-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&directory).unwrap();
        directory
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
    fn missing_checker_is_unavailable_and_zero_or_skipped_cases_fail() {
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
        assert!(accept_counts(0, 0, 0, true).is_err());
        assert!(accept_counts(1, 0, 1, true).is_err());
        assert!(accept_counts(1, 1, 0, true).is_err());
        assert!(accept_counts(1, 0, 0, false).is_err());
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
