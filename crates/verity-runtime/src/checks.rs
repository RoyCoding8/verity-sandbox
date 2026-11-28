use crate::process::{capture, clean_environment, Capture};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::time::Duration;
use verity_core::delegation::*;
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
        || name == "conftest.py"
        || ["vitest.config.", "vite.config.", "tsconfig."]
            .iter()
            .any(|prefix| name.starts_with(prefix))
        || [
            "package.json",
            "package-lock.json",
            "npm-shrinkwrap.json",
            "pnpm-lock.yaml",
            "yarn.lock",
            "cargo.toml",
            "cargo.lock",
            "pyproject.toml",
            "pytest.ini",
            "tox.ini",
            "setup.cfg",
            "setup.py",
            "requirements.txt",
            "rust-toolchain",
            "rust-toolchain.toml",
            ".npmrc",
            ".yarnrc",
            ".pnp.cjs",
            "build.rs",
            "lakefile.lean",
            "lakefile.toml",
            "lean-toolchain",
            ".gitattributes",
            ".gitignore",
        ]
        .contains(&name.as_str())
        || [".cargo/config", ".cargo/config.toml"].contains(&lower.as_str())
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

fn run(context: &CheckContext<'_>, command: &mut Command, stem: &str) -> Result<Capture, String> {
    capture(
        command,
        &context.evidence.join(stem),
        context.timeout,
        context.cancelled,
    )
}

fn version(
    context: &CheckContext<'_>,
    program: &str,
    args: &[&str],
    stem: &str,
) -> Result<String, String> {
    let output = run(context, command(program, context.checkout).args(args), stem)?;
    if !output.status.success() {
        return Err(format!(
            "unavailable: {program} version query failed: {}",
            output.stderr.trim()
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
    let stem = format!("test-{index}");
    let mut result = failure(&check.id, "runner did not complete");
    let outcome = (|| -> Result<(), String> {
        let project = inside(context.checkout, &check.project_dir, true)?;
        if check.adapter == TestAdapter::Cargo {
            result.version = Some(version(
                context,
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
        let mut cmd;
        let output;
        let report;
        match check.adapter {
            TestAdapter::Node => {
                result.version = Some(version(
                    context,
                    "node",
                    &["--version"],
                    &format!("{stem}-version"),
                )?);
                let script = context.evidence.join("test-node.mjs");
                fs::write(&script, include_str!("../resources/test-node.mjs"))
                    .map_err(|e| e.to_string())?;
                cmd = command("node", &project);
                cmd.arg(script).args(&targets);
                output = run(context, &mut cmd, &stem)?;
                report = serde_json::from_str(output.stdout.trim())
                    .map_err(|e| format!("malformed Node event report: {e}"))?;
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
                    &python,
                    &["--version"],
                    &format!("{stem}-version"),
                )?);
                if check.adapter == TestAdapter::Pytest {
                    let pytest_version = version(
                        context,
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
                cmd = command(&python, &project);
                cmd.arg(script)
                    .arg(if check.adapter == TestAdapter::Pytest {
                        "pytest"
                    } else {
                        "unittest"
                    })
                    .args(&targets);
                output = run(context, &mut cmd, &stem)?;
                let reports: Vec<_> = output
                    .stdout
                    .lines()
                    .filter_map(|line| line.strip_prefix("VERITY_RESULT="))
                    .collect();
                if reports.len() != 1 {
                    return Err("missing or duplicate Python runner report".into());
                }
                report = serde_json::from_str(reports[0])
                    .map_err(|e| format!("malformed Python report: {e}"))?;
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
                result.version = Some(version(
                    context,
                    "node",
                    &[cli.to_str().ok_or("non-UTF8 Vitest path")?, "--version"],
                    &format!("{stem}-version"),
                )?);
                cmd = command("node", &project);
                cmd.arg(cli).args(["run", "--reporter=json"]).args(&targets);
                output = run(context, &mut cmd, &stem)?;
                let value: Value = serde_json::from_str(output.stdout.trim())
                    .map_err(|e| format!("malformed Vitest JSON: {e}"))?;
                report = normalize_vitest(&value, &targets, &project)?;
            }
            TestAdapter::Cargo => unreachable!(),
        }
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
    match outcome {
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
    let mut files: Vec<_> = fs::read_dir(directory)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().starts_with(prefix))
        .map(|entry| entry.path().to_string_lossy().into_owned())
        .collect();
    let directories: Vec<_> = files
        .iter()
        .map(PathBuf::from)
        .filter(|path| path.is_dir())
        .collect();
    for directory in directories {
        for entry in fs::read_dir(directory).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                for name in ["report.json", "checker.stdout", "checker.stderr"] {
                    if path.join(name).is_file() {
                        files.push(path.join(name).to_string_lossy().into_owned());
                    }
                }
            }
        }
    }
    files.sort();
    files
}

pub fn run_formal(context: &CheckContext<'_>, check: &FormalCheck, index: usize) -> CheckResult {
    let stem = format!("formal-{index}");
    let mut result = failure(&check.id, "formal adapter did not complete");
    result.scope = Some(check.scope);
    result.assumptions = check.assumptions.clone();
    result.bounds = check.bounds.clone();
    let outcome = (|| -> Result<(), String> {
        let project = inside(context.checkout, &check.project_dir, true)?;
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
        if check.adapter == FormalAdapter::Tlaps {
            return Err("unavailable: TLAPS adapter is not implemented".into());
        }
        let paths = tracked(
            context.repo,
            &crate::git::read_ref(context.checkout, "HEAD")
                .map_err(|e| e.to_string())?
                .ok_or("missing checker HEAD")?,
        )?;
        for path in paths {
            let source_path = inside(context.checkout, &path, false)?;
            let extension = source_path
                .extension()
                .and_then(|v| v.to_str())
                .unwrap_or_default();
            if !["rs", "lean", "tla"].contains(&extension) {
                continue;
            }
            let source = fs::read_to_string(source_path).map_err(|e| e.to_string())?;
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
            if check.adapter == FormalAdapter::Lean
                && extension == "lean"
                && !crate::verifiers::hygiene_lint_lean(&path, &source).is_clean()
            {
                return Err(format!("Lean admission/axiom hygiene rejected {path}"));
            }
            if check.adapter == FormalAdapter::Verus && extension == "rs" {
                let code = crate::verifiers::formal_rust_code(&source);
                if [
                    "assume(",
                    "admit(",
                    "external_body",
                    "external_fn_specification",
                    "assume_specification",
                    "verifier::external",
                    "uninterpreted",
                ]
                .iter()
                .any(|word| code.contains(word))
                {
                    return Err(format!(
                        "Verus admission/assumption hygiene rejected {path}"
                    ));
                }
            }
        }
        match check.adapter {
            FormalAdapter::Kani => {
                let program = std::env::var("VERITY_KANI")
                    .map_err(|_| "unavailable: VERITY_KANI is unset".to_string())?;
                result.version = Some(version(
                    context,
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
                        context.timeout,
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
                    "lake",
                    &["env", "lean", "--version"],
                    &format!("{stem}-version"),
                )?);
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
                    let compiled = run(
                        context,
                        command("lake", &project)
                            .args(["env", "lean", "-o"])
                            .arg(target_path.with_extension("olean"))
                            .arg(&target_path),
                        &format!("{stem}-{number}-module"),
                    )?;
                    if !compiled.status.success() {
                        return Err("Lean candidate module did not compile".into());
                    }
                    let mut source = format!("import {module}\n");
                    for obligation in &check.obligations {
                        source.push_str(&format!(
                            "example : {} := {}\n#print axioms {}\n",
                            obligation.statement, obligation.name, obligation.name
                        ));
                    }
                    let trusted = context.evidence.join(format!("{stem}-{number}.lean"));
                    fs::write(&trusted, source).map_err(|e| e.to_string())?;
                    let output = run(
                        context,
                        command("lake", &project)
                            .args(["env", "lean"])
                            .arg(&trusted),
                        &format!("{stem}-{number}-check"),
                    )?;
                    validate_lean_axioms(
                        &output.stdout,
                        &check.obligations,
                        &check.allowed_axioms,
                    )?;
                    if !output.status.success() {
                        return Err(format!(
                            "Lean statement check failed: {}{}",
                            output.stdout, output.stderr
                        ));
                    }
                    result.executed += check.obligations.len();
                }
            }
            FormalAdapter::Verus => {
                let program = std::env::var("VERITY_VERUS").unwrap_or_else(|_| "verus".into());
                result.version = Some(version(
                    context,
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
                                .args(["--verify-function", &obligation.name]),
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
                let model_text = fs::read_to_string(inside(&project, model, false)?)
                    .map_err(|e| e.to_string())?;
                if model_text.contains("ASSUME") || model_text.contains("ASSUMPTION") {
                    return Err(
                        "unavailable: TLC module assumptions require a separately qualified policy"
                            .into(),
                    );
                }
                let tokens: Vec<_> = cfg.split_whitespace().collect();
                for obligation in &check.obligations {
                    if !tokens.windows(2).any(|pair| {
                        ["INVARIANT", "INVARIANTS", "PROPERTY", "PROPERTIES"].contains(&pair[0])
                            && pair[1] == obligation.name
                    }) {
                        return Err(format!(
                            "TLC configuration omits required obligation {}",
                            obligation.name
                        ));
                    }
                }
                let jar = std::env::var("VERITY_TLC_JAR")
                    .map_err(|_| "unavailable: VERITY_TLC_JAR is unset".to_string())?;
                result.version = Some(version(
                    context,
                    "java",
                    &["-cp", &jar, "tlc2.TLC", "-help"],
                    &format!("{stem}-version"),
                )?);
                let output = run(
                    context,
                    command("java", &project)
                        .args(["-cp", &jar, "tlc2.TLC", "-workers", "1", "-config"])
                        .arg(inside(&project, config, false)?)
                        .arg(inside(&project, model, false)?),
                    &stem,
                )?;
                validate_tlc(&output.stdout, output.status.success())?;
                result.executed = check.obligations.len();
            }
            FormalAdapter::Tlaps => unreachable!(),
        }
        if result.executed == 0 {
            return Err("zero formal obligations executed".into());
        }
        Ok(())
    })();
    result.evidence = evidence_files(context.evidence, &stem);
    match outcome {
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
    if verified.parse::<usize>().ok().filter(|n| *n > 0).is_none() || errors.trim() != "0 errors" {
        return Err("Verus executed zero obligations or reported errors".into());
    }
    Ok(())
}

pub fn validate_tlc(stdout: &str, success: bool) -> Result<(), String> {
    if !success
        || !stdout.contains("Model checking completed. No error has been found.")
        || stdout.contains("0 distinct states found")
        || !stdout.lines().any(|line| {
            line.contains(" distinct states found")
                && line
                    .split_whitespace()
                    .any(|word| word.parse::<u64>().is_ok_and(|n| n > 0))
        })
    {
        return Err("TLC did not finish a nonempty exhaustive exploration".into());
    }
    Ok(())
}
