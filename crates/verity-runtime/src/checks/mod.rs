mod baseline;
mod formal;
mod test_runners;

use crate::process::{capture, clean_environment, Capture, Deadline};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::time::Duration;
pub use verity_core::check_policy::{
    parse_libtest, validate_lean_axioms, validate_tlc, validate_verus,
};
use verity_core::delegation::{CheckResult, CheckingOutcome};

pub(crate) use baseline::{
    baseline_cargo_targets, freeze_cargo_targets, freeze_runner_configs, validate_added_configs,
};
pub use baseline::{freeze_baseline, tracked, validate_added_runner_configs, validate_baseline};
pub use formal::run_formal;
pub(crate) use formal::{
    run_formal_with_phase, validate_base_formal_artifacts, validate_formal_artifacts,
};
pub use test_runners::run_test;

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

pub(super) fn command(program: &str, cwd: &Path) -> Command {
    let mut command = Command::new(program);
    clean_environment(&mut command);
    command.current_dir(cwd);
    command
}

pub(super) fn checker_program(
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

pub(super) fn run(
    context: &CheckContext<'_>,
    deadline: &Deadline,
    command: &mut Command,
    stem: &str,
) -> Result<Capture, String> {
    let remaining = deadline.remaining(context.cancelled).map_err(|err| {
        if err.contains("wall-clock timeout") {
            format!("{err} (phase: {stem})")
        } else {
            err
        }
    })?;
    capture(
        command,
        &context.evidence.join(stem),
        remaining,
        context.cancelled,
    )
}

pub(super) fn finalize_check_outcome(
    deadline: &Deadline,
    cancelled: &AtomicBool,
    outcome: Result<(), String>,
) -> Result<(), String> {
    match deadline.abort_signal(cancelled) {
        verity_core::AbortSignal::Cancelled => Err("cancelled".into()),
        verity_core::AbortSignal::TimedOut => match outcome {
            Err(reason) if reason.contains("wall-clock timeout") => Err(reason),
            _ => Err("delegation wall-clock timeout".into()),
        },
        verity_core::AbortSignal::None => outcome,
    }
}

pub(super) fn version(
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

pub(super) fn evidence_files(directory: &Path, prefix: &str) -> Vec<String> {
    fn collect(directory: &Path, files: &mut Vec<String>) {
        for entry in fs::read_dir(directory).into_iter().flatten().flatten() {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                collect(&entry.path(), files);
            } else if kind.is_file()
                && [
                    "report.json",
                    "checker.stdout",
                    "checker.stderr",
                    "checker.phase.jsonl",
                ]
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

#[cfg(test)]
mod tests {
    use super::baseline::{extract_python_deps, extract_rust_deps};
    use super::formal::{
        format_lean_preflight_error, tlc_model_command, validate_tlc_capture,
        verus_obligation_targets,
    };
    use super::test_runners::{normalize_vitest, python_report};
    use super::*;
    use std::time::Instant;
    use verity_core::delegation::*;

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
        fs::write(
            checkout.join("tests/required test.cjs"),
            "const assert = require('node:assert/strict'); assert.equal(1, 1);
",
        )
        .unwrap();
        let synthetic = run_test(&context, &check, 1);
        assert_eq!(synthetic.outcome, CheckingOutcome::Failed, "{synthetic:?}");
        assert!(
            synthetic.reason.contains(
                "no named node:test cases found in tests/required test.cjs; wrap assertions in test('name', () => { ... })"
            ),
            "{synthetic:?}"
        );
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
        let zero_deadline = Deadline::new(Instant::now(), Duration::ZERO);
        let phase_err = Err("delegation wall-clock timeout (phase: formal-0-preflight)".into());
        assert_eq!(
            finalize_check_outcome(&zero_deadline, &cancelled, phase_err.clone()),
            phase_err
        );
        cancelled.store(true, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(
            finalize_check_outcome(&zero_deadline, &cancelled, phase_err),
            Err("cancelled".into())
        );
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
        fs::write(repo.join("huge.py"), vec![b'a'; 4 * 1024 * 1024 + 1]).unwrap();
        let base = crate::git::commit_worktree_changes(&repo, "huge").unwrap();
        let check = TestCheck {
            id: "py".into(),
            language: Language::Python,
            adapter: TestAdapter::Unittest,
            project_dir: ".".into(),
            targets: vec!["test_a.py".into()],
            protected_paths: vec![],
        };
        let err = freeze_baseline(&repo, &base, &[check], &[]).unwrap_err();
        assert!(err.contains("4 MiB"), "{err}");
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn lean_preflight_error_parser_formats_structured_and_fallback_diagnostics() {
        let root = Path::new("/repo/worktree");
        let targets: std::collections::BTreeSet<String> =
            ["Retry.lean".to_string()].into_iter().collect();
        let cases = [
            (
                "VeritySourcePreflight.lean:2:0: error: VERITY_PREFLIGHT|unsupported_import|/repo/worktree/Retry.lean|3|1|Implementation",
                &[
                    "unsupported Lean candidate import 'Implementation'",
                    "Retry.lean:3:1",
                ][..],
                Some("outside requested targets"),
            ),
            (
                "VERITY_PREFLIGHT|unsupported_import|/repo/worktree/FormalSpec.lean|1|8|OtherMod",
                &[
                    "unsupported Lean candidate import 'OtherMod'",
                    "FormalSpec.lean:1:8",
                    "(outside requested targets)",
                ][..],
                None,
            ),
            (
                "error: VERITY_PREFLIGHT|unsupported_command|/repo/worktree/FormalSpec.lean|12|3|Lean.Parser.Command.eval",
                &[
                    "unsupported Lean candidate command 'Lean.Parser.Command.eval'",
                    "FormalSpec.lean:12:3",
                    "(outside requested targets)",
                ][..],
                None,
            ),
            (
                "plain lean parse failure without marker",
                &[
                    "Lean candidate syntax outside supported declaration subset:",
                    "plain lean parse failure without marker",
                ][..],
                Some("unavailable:"),
            ),
        ];
        for (raw, expected_parts, forbidden) in cases {
            let formatted = format_lean_preflight_error(raw, root, &targets);
            assert!(!formatted.starts_with("unavailable:"), "{formatted}");
            for part in expected_parts {
                assert!(
                    formatted.contains(part),
                    "missing '{part}' in '{formatted}'"
                );
            }
            if let Some(bad) = forbidden {
                assert!(
                    !formatted.contains(bad),
                    "unexpected '{bad}' in '{formatted}'"
                );
            }
        }
    }

    #[test]
    fn lean_preflight_scopes_sources_to_declared_paths_and_precompiled_artifacts_to_project_dir() {
        let directory = evidence_directory();
        let repo = directory.join("repo");
        let evidence = directory.join("evidence");
        fs::create_dir_all(repo.join("lean_pkg")).unwrap();
        fs::create_dir_all(repo.join("other_dir")).unwrap();
        fs::create_dir(&evidence).unwrap();
        let git_ok = |args: &[&str]| {
            let out = crate::git::run_git(&repo, args).unwrap();
            assert!(out.status.success(), "git {:?} failed", args);
        };
        git_ok(&["init"]);
        git_ok(&["config", "user.email", "test@example.com"]);
        git_ok(&["config", "user.name", "Test"]);
        let spec = "theorem spec_ok : True := by trivial
";
        fs::write(
            repo.join("lean_pkg/Retry.lean"),
            "theorem retry_ok : True := by trivial
",
        )
        .unwrap();
        fs::write(repo.join("lean_pkg/FormalSpec.lean"), spec).unwrap();
        fs::write(
            repo.join("other_dir/Unrelated.lean"),
            "import Implementation
theorem bad : False := by sorry
",
        )
        .unwrap();
        fs::write(repo.join("other_dir/Stale.olean"), "precompiled").unwrap();
        git_ok(&["add", "."]);
        git_ok(&["commit", "-m", "init"]);

        let check = FormalCheck {
            id: "lean-scoped".into(),
            adapter: FormalAdapter::Lean,
            project_dir: "lean_pkg".into(),
            targets: vec!["Retry.lean".into()],
            obligations: vec![obligation("retry_ok")],
            artifacts: vec![ContractArtifact {
                path: "FormalSpec.lean".into(),
                content: spec.into(),
            }],
            scope: ClaimScope::Code,
            assumptions: vec![],
            bounds: vec![],
            allowed_axioms: vec![],
        };
        let cancelled = AtomicBool::new(false);
        let context = CheckContext {
            repo: &repo,
            checkout: &repo,
            evidence: &evidence,
            timeout: Duration::from_secs(5),
            cancelled: &cancelled,
        };
        let mut phases = Vec::new();
        let result = run_formal_with_phase(&context, &check, 0, |p| phases.push(p.to_string()));
        assert!(
            !result.reason.contains("Unrelated.lean")
                && !result.reason.contains("Stale.olean")
                && !result.reason.contains("hygiene"),
            "unrelated files must not block scoped Lean preflight: {result:?}"
        );
        assert_eq!(phases.first().map(String::as_str), Some("version"));

        // A precompiled artifact inside project_dir must still be rejected.
        fs::write(repo.join("lean_pkg/InProject.olean"), "precompiled").unwrap();
        git_ok(&["add", "lean_pkg/InProject.olean"]);
        git_ok(&["commit", "-m", "add in-project olean"]);
        let blocked = run_formal(&context, &check, 1);
        assert_eq!(blocked.outcome, CheckingOutcome::Failed);
        assert!(
            blocked
                .reason
                .contains("precompiled modules are unsupported"),
            "{blocked:?}"
        );
        assert!(
            blocked.reason.contains("lean_pkg/InProject.olean"),
            "{blocked:?}"
        );
        fs::remove_dir_all(directory).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn formal_proof_failure_reports_nonzero_executed_and_failed_counts() {
        use std::os::unix::fs::PermissionsExt;

        struct RestoreEnv(Option<std::ffi::OsString>);
        impl Drop for RestoreEnv {
            fn drop(&mut self) {
                match self.0.take() {
                    Some(val) => std::env::set_var("VERITY_VERUS", val),
                    None => std::env::remove_var("VERITY_VERUS"),
                }
            }
        }

        let directory = evidence_directory();
        let repo = directory.join("repo");
        let evidence = directory.join("evidence");
        fs::create_dir_all(&repo).unwrap();
        fs::create_dir_all(&evidence).unwrap();
        let git_ok = |args: &[&str]| {
            let out = crate::git::run_git(&repo, args).unwrap();
            assert!(out.status.success(), "git {args:?} failed");
        };
        git_ok(&["init"]);
        git_ok(&["config", "user.email", "test@example.invalid"]);
        git_ok(&["config", "user.name", "Test"]);
        let spec = "proof fn req() ensures true {}\n";
        fs::write(repo.join("spec.rs"), spec).unwrap();
        git_ok(&["add", "."]);
        git_ok(&["commit", "-m", "init"]);

        let fake_verus = directory.join("fake-verus.sh");
        fs::write(
            &fake_verus,
            "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo 'Verus 0.1'; exit 0; fi\necho 'verification results:: 0 verified, 1 errors'\nexit 1\n",
        )
        .unwrap();
        fs::set_permissions(&fake_verus, fs::Permissions::from_mode(0o755)).unwrap();

        let _restore = RestoreEnv(std::env::var_os("VERITY_VERUS"));
        std::env::set_var("VERITY_VERUS", &fake_verus);

        let check = FormalCheck {
            id: "verus-fail-count".into(),
            adapter: FormalAdapter::Verus,
            project_dir: ".".into(),
            targets: vec!["spec.rs".into()],
            obligations: vec![Obligation {
                name: "req".into(),
                statement: "proof fn req() ensures true".into(),
            }],
            artifacts: vec![ContractArtifact {
                path: "spec.rs".into(),
                content: spec.into(),
            }],
            scope: ClaimScope::Code,
            assumptions: vec![],
            bounds: vec![],
            allowed_axioms: vec![],
        };
        let cancelled = AtomicBool::new(false);
        let context = CheckContext {
            repo: &repo,
            checkout: &repo,
            evidence: &evidence,
            timeout: Duration::from_secs(5),
            cancelled: &cancelled,
        };
        let result = run_formal(&context, &check, 0);
        assert_eq!(result.outcome, CheckingOutcome::Failed, "{result:?}");
        assert_eq!(result.executed, 1, "{result:?}");
        assert_eq!(result.failed, 1, "{result:?}");
        fs::remove_dir_all(directory).unwrap();
    }
}
