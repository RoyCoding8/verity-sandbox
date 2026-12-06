mod common;

use common::{init_git_repo, wait_for, TempDir};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use verity_core::delegation::*;
use verity_runtime::delegation::{
    candidate_ref, cleanup, delegate_with_options, list_results, DelegateOptions,
};
use verity_runtime::git::{commit_worktree_changes, read_ref, run_git};

struct Repository(TempDir);
impl Repository {
    fn new() -> Self {
        let dir = TempDir::new("verity-delegation");
        init_git_repo(
            dir.path(),
            &[
                ("src/value.mjs", "export const value = 1;\n"),
                (
                    "src/config.rs",
                    "fn config() { let _ = \"a\".split(','); wait(); }\n",
                ),
                ("package.json", "{\"type\":\"module\"}\n"),
                (
                    "tests/value.test.mjs",
                    "import {test} from 'node:test'; import assert from 'node:assert/strict'; import {value} from '../src/value.mjs'; test('required value',()=>assert.equal(value,2));\n",
                ),
            ],
            "baseline",
        );
        Self(dir)
    }

    fn path(&self) -> &Path {
        self.0.path()
    }

    fn request(&self, task: &str, mode: &str) -> DelegationRequest {
        let mode = match mode {
            "audit" => DelegationMode::Audit,
            "tested" => DelegationMode::Tested {
                base_ref: "HEAD".into(),
                write_scope: vec!["src".into(), "tests".into(), "package.json".into()],
                forbidden: vec![],
                acceptance: "value equals two".into(),
                checks: vec![TestCheck {
                    id: "value".into(),
                    language: Language::JavaScript,
                    adapter: TestAdapter::Node,
                    project_dir: ".".into(),
                    targets: vec!["tests/value.test.mjs".into()],
                    protected_paths: vec![],
                }],
            },
            _ => DelegationMode::Unchecked {
                base_ref: "HEAD".into(),
                write_scope: vec!["src".into()],
                forbidden: vec![],
                exception_reason: "fixture explicitly exercises unchecked completion".into(),
            },
        };
        DelegationRequest {
            repo_path: self.path().to_string_lossy().into_owned(),
            task_id: task.into(),
            retry_of: None,
            goal: "update only assigned tree and commit".into(),
            execution: Execution {
                provider: "fixture".into(),
                model: "model".into(),
                thinking: Some("off".into()),
                timeout_secs: 15,
                max_tool_calls: 8,
            },
            mode,
        }
    }

    fn tested_checks(&self) -> Vec<TestCheck> {
        match self.request("freeze", "tested").mode {
            DelegationMode::Tested { checks, .. } => checks,
            _ => unreachable!(),
        }
    }
}

fn options(scenario: &str) -> DelegateOptions {
    DelegateOptions { pi_program: Some("node".into()), pi_args: vec![Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/delegation-worker.mjs").to_string_lossy().into_owned(), scenario.into()],
        providers_json: Some(r#"[{"id":"fixture","base_url":"http://127.0.0.1:1/v1","api":"openai_compatible","models":["model"],"api_key_env":null},{"id":"other","base_url":"http://127.0.0.1:1","models":["other"]}]"#.into()),
        provider_keys: BTreeMap::from([("VERITY_DESKTOP_KEY_OTHER".into(), "unused-fixture-value".into())]), cancelled: Arc::new(AtomicBool::new(false)) }
}

#[test]
fn conflicting_allowed_and_forbidden_commit_never_reaches_candidate_checker() {
    let repo = Repository::new();
    let mut request = repo.request("conflicting-scope", "tested");
    let DelegationMode::Tested { forbidden, .. } = &mut request.mode else {
        unreachable!()
    };
    forbidden.push("src/config.rs".into());
    let result = delegate_with_options(request, options("out-of-scope")).unwrap();
    assert_eq!(result.checking, CheckingOutcome::Failed);
    assert!(result.reason.contains("src/config.rs"), "{}", result.reason);
    assert!(result.checks.is_empty());
    assert!(result.checked_commit.is_none());
    assert_ne!(result.candidate_commit, result.base_commit);
}

#[test]
fn missing_baseline_case_fails_even_when_unchanged_target_runs_another() {
    let repo = Repository::new();
    fs::write(
        repo.path().join("tests/value.test.mjs"),
        "import {test} from 'node:test'; import {value} from '../src/value.mjs';\n\
         test('remaining', () => {});\n\
         if (value === 1) test('required baseline case', () => {});\n",
    )
    .unwrap();
    commit_worktree_changes(repo.path(), "baseline with two cases").unwrap();
    let result = delegate_with_options(repo.request("omitted", "tested"), options("pass")).unwrap();
    assert_eq!(result.checking, CheckingOutcome::Failed);
    assert_eq!(result.phase.as_deref(), Some("checking"));
    assert_eq!(result.checks[0].executed, 1);
    assert!(
        result
            .reason
            .contains("required baseline test case did not execute")
            && result.reason.contains("required baseline case"),
        "{}",
        result.reason
    );
    assert_eq!(result.checked_commit, result.candidate_commit);
}

#[test]
fn checker_head_drift_rejects_the_verdict_before_the_next_adapter() {
    let repo = Repository::new();
    fs::write(
        repo.path().join("tests/value.test.mjs"),
        "import {test} from 'node:test'; import assert from 'node:assert/strict';\n\
         import {spawnSync} from 'node:child_process'; import {value} from '../src/value.mjs';\n\
         test('required value', () => {\n\
           if (value === 2) {\n\
             const result = spawnSync('git', ['-c', 'user.name=Fixture', '-c',\n\
               'user.email=fixture@example.invalid', 'commit', '--allow-empty', '-m', 'checker drift']);\n\
             assert.equal(result.status, 0, String(result.stderr));\n\
           }\n\
         });\n",
    )
    .unwrap();
    commit_worktree_changes(repo.path(), "baseline with checker drift control").unwrap();
    let mut request = repo.request("checker-drift", "tested");
    let DelegationMode::Tested { checks, .. } = &mut request.mode else {
        unreachable!()
    };
    let mut second = checks[0].clone();
    second.id = "second".into();
    checks.push(second);
    let result = delegate_with_options(request, options("pass")).unwrap();
    assert_eq!(result.checking, CheckingOutcome::Failed);
    assert!(
        result.reason.contains("checker HEAD changed"),
        "{}",
        result.reason
    );
    assert!(result.checked_commit.is_none());
    assert_eq!(result.checks.len(), 1);
    assert_eq!(result.checks[0].outcome, CheckingOutcome::Failed);
}

#[test]
fn trailing_checker_path_separators_cannot_exclude_baseline_inputs() {
    let repo = Repository::new();
    committed_files(
        &repo,
        &[
            (
                "gate/tests/required.mjs",
                "import {test} from 'node:test'; test('required', () => {});\n",
            ),
            ("gate/tests/control.mjs", "export const control = true;\n"),
            (
                "gate/support/settings.mjs",
                "export const enabled = true;\n",
            ),
        ],
    );
    for (scenario, project, protected, changed) in [
        (
            "trailing-project",
            "gate/",
            "support",
            "gate/tests/control.mjs",
        ),
        (
            "trailing-protected",
            "gate",
            "support/",
            "gate/support/settings.mjs",
        ),
    ] {
        let mut request = repo.request(scenario, "tested");
        let DelegationMode::Tested {
            checks,
            write_scope,
            ..
        } = &mut request.mode
        else {
            unreachable!()
        };
        write_scope.push("gate".into());
        checks[0].project_dir = project.into();
        checks[0].targets = vec!["tests/required.mjs".into()];
        checks[0].protected_paths = vec![protected.into()];
        let result = delegate_with_options(request, options(scenario)).unwrap();
        assert_eq!(result.checking, CheckingOutcome::Failed);
        assert!(
            result
                .reason
                .contains("required baseline test/config changed")
                && result.reason.contains(changed),
            "{}",
            result.reason
        );
    }
}

#[test]
fn dead_controller_marker_allows_cleanup_but_live_owner_blocks_it() {
    let repo = Repository::new();
    let result =
        delegate_with_options(repo.request("abandoned", "unchecked"), options("pass")).unwrap();
    let candidate = result.candidate_commit.as_deref().unwrap();
    let active = repo.path().join(".git/verity-delegations/abandoned/active");
    let mut interrupted = result.clone();
    interrupted.lifecycle = Lifecycle::Running;
    fs::write(active.with_file_name("result.json"), interrupted.to_json()).unwrap();

    fs::write(&active, "locked\n").unwrap();
    let ownership = fs::OpenOptions::new().write(true).open(&active).unwrap();
    ownership.lock().unwrap();
    assert!(cleanup(repo.path(), "abandoned", candidate)
        .unwrap_err()
        .contains("active"));
    drop(ownership);

    fs::write(&active, std::process::id().to_string()).unwrap();
    assert!(cleanup(repo.path(), "abandoned", candidate)
        .unwrap_err()
        .contains("active"));

    let mut exited = std::process::Command::new("git")
        .arg("--version")
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let pid = exited.id();
    assert!(exited.wait().unwrap().success());
    drop(exited);
    fs::write(&active, pid.to_string()).unwrap();
    assert!(verity_runtime::delegation::cancel(repo.path(), "abandoned")
        .unwrap_err()
        .contains("not active"));
    let cleaned = cleanup(repo.path(), "abandoned", candidate).unwrap();
    assert!(cleaned.cleaned_up);
    assert_eq!(cleaned.lifecycle, Lifecycle::Failed);
    assert!(!active.exists());
}

fn tested_target(
    repo: &Repository,
    task: &str,
    language: Language,
    adapter: TestAdapter,
    target: &str,
    change: &str,
) -> DelegationResult {
    let mut request = repo.request(task, "tested");
    let DelegationMode::Tested {
        checks,
        write_scope,
        ..
    } = &mut request.mode
    else {
        unreachable!()
    };
    write_scope.push(change.into());
    checks[0].language = language;
    checks[0].adapter = adapter;
    checks[0].targets = vec![target.into()];
    delegate_with_options(request, options(task)).unwrap()
}

fn committed_files(repo: &Repository, files: &[(&str, &str)]) {
    for (name, content) in files {
        let path = repo.path().join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }
    commit_worktree_changes(repo.path(), "baseline checker fixtures").unwrap();
}

fn cargo_gate(repo: &Repository, name: &str, path: &str, harness: bool, source: &str) {
    committed_files(repo, &[
        ("Cargo.toml", &format!("[package]\nname = 'acceptance-fixture'\nversion = '0.1.0'\nedition = '2021'\n\n[[test]]\nname = '{name}'\npath = '{path}'\n'harness' = {harness}\n")),
        ("Cargo.lock", "version = 4\n\n[[package]]\nname = \"acceptance-fixture\"\nversion = \"0.1.0\"\n"),
        ("src/lib.rs", ""),
        (path, source),
    ]);
}

const PASSING_CUSTOM_HARNESS: &str = r#"fn main() {
            if std::env::args().any(|arg| arg == "--list") {
                println!("required: test");
            } else {
                println!("test required ... ok");
                println!("test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s");
            }
        }"#;

#[test]
fn cargo_adapter_enforces_harness_workspace_and_manifest_target_boundaries() {
    type Case = (
        &'static str,
        &'static str,
        fn(&Repository),
        &'static [&'static str],
        fn(&DelegationResult),
    );
    let cases: [Case; 3] = [
        (
            "cargo-custom",
            "test:custom",
            |repo| {
                cargo_gate(
                    repo,
                    "custom",
                    "tests/custom.rs",
                    false,
                    PASSING_CUSTOM_HARNESS,
                )
            },
            &["custom Cargo test harness"],
            |r| assert!(r.checked_commit.is_none()),
        ),
        (
            "cargo-workspace",
            "test:custom",
            |repo| {
                committed_files(repo, &[
                    ("Cargo.toml", "[package]\nname = 'root'\nversion = '0.1.0'\nedition = '2021'\n[workspace]\nmembers = ['member']\ndefault-members = ['member']\n"),
                    ("Cargo.lock", "version = 4\n\n[[package]]\nname = \"member\"\nversion = \"0.1.0\"\n\n[[package]]\nname = \"root\"\nversion = \"0.1.0\"\n"),
                    ("src/lib.rs", ""),
                    ("tests/custom.rs", "#[test] fn required() { assert_eq!(1, 2); }\n"),
                    ("member/Cargo.toml", "[package]\nname = 'member'\nversion = '0.1.0'\nedition = '2021'\n[[test]]\nname = 'custom'\nharness = false\n"),
                    ("member/tests/custom.rs", PASSING_CUSTOM_HARNESS),
                ]);
            },
            &["required tests did not pass"],
            |r| assert_eq!(r.checks[0].failed, 1, "{}", r.reason),
        ),
        (
            "cargo-explicit",
            "test:required",
            |repo| {
                committed_files(
                    repo,
                    &[(
                        "quality/assertions.rs",
                        "#[test] fn original() { assert_eq!(1, 2); }\n",
                    )],
                );
                cargo_gate(
                    repo,
                    "required",
                    "quality/verify.rs",
                    true,
                    "mod assertions;\n",
                );
            },
            &["required baseline test/config changed", "quality/verify.rs"],
            |r| assert_ne!(r.candidate_commit, r.base_commit),
        ),
    ];
    for (task, target, setup, reasons, check_extra) in cases {
        let repo = Repository::new();
        setup(&repo);
        let result = tested_target(
            &repo,
            task,
            Language::Rust,
            TestAdapter::Cargo,
            target,
            "quality",
        );
        assert_eq!(result.checking, CheckingOutcome::Failed, "{task}");
        for snippet in reasons {
            assert!(result.reason.contains(snippet), "{task}: {}", result.reason);
        }
        check_extra(&result);
    }
}

#[test]
fn cargo_lib_embedded_tests_are_frozen_while_non_test_sources_and_entrypoints_remain_editable() {
    let repo = Repository::new();
    committed_files(
        &repo,
        &[
            (
                "Cargo.toml",
                "[package]\nname = 'demo'\nversion = '0.1.0'\nedition = '2021'\n",
            ),
            (
                "src/lib.rs",
                "pub fn value() -> u32 { 1 }\n#[cfg(test)]\nmod tests { #[test] fn ok() { assert_eq!(super::value(), 2); } }\n",
            ),
            ("src/helper.rs", "pub fn helper() -> u32 { 1 }\n"),
            (
                "helpers/rust_helper.rs",
                "pub fn check() -> u32 { 1 }\n",
            ),
            (
                "tests/integration.rs",
                "#[path = \"../helpers/rust_helper.rs\"]\nmod rust_helper;\n#[test] fn ext() { assert_eq!(rust_helper::check(), 1); }\n",
            ),
            ("helpers/node_helper.mjs", "export const expected = 2;\n"),
            (
                "tests/value.test.mjs",
                "import {test} from 'node:test';\nimport {expected} from '../helpers/node_helper.mjs';\nimport {value} from '../src/value.mjs';\ntest('ok', () => expected + value);\n",
            ),
            (
                "src/widget.test.mjs",
                "import {test} from 'node:test';\ntest('sibling-src-test', () => {});\n",
            ),
            ("helpers/py_helper.py", "EXPECTED = 2\n"),
            (
                "tests/test_py.py",
                "from ..helpers import py_helper\ndef test_ok(): assert py_helper.EXPECTED == 2\n",
            ),
            (
                "package.json",
                "{\"type\":\"module\",\"main\":\"./index.js\",\"bin\":{\"demo\":\"./cli.js\"}}\n",
            ),
            ("index.js", "export const main = 1;\n"),
            ("cli.js", "console.log(1);\n"),
        ],
    );
    let base = read_ref(repo.path(), "HEAD").unwrap().unwrap();
    let checks = vec![
        TestCheck {
            id: "cargo-lib".into(),
            language: Language::Rust,
            adapter: TestAdapter::Cargo,
            project_dir: ".".into(),
            targets: vec!["lib".into(), "test:integration".into()],
            protected_paths: vec![],
        },
        TestCheck {
            id: "node".into(),
            language: Language::JavaScript,
            adapter: TestAdapter::Node,
            project_dir: ".".into(),
            targets: vec!["tests/value.test.mjs".into()],
            protected_paths: vec![],
        },
        TestCheck {
            id: "py".into(),
            language: Language::Python,
            adapter: TestAdapter::Pytest,
            project_dir: ".".into(),
            targets: vec!["tests/test_py.py".into()],
            protected_paths: vec![],
        },
    ];
    let write_scope = vec!["src".into()];
    let frozen =
        verity_runtime::checks::freeze_baseline(repo.path(), &base, &checks, &write_scope).unwrap();
    for expected_frozen in [
        "Cargo.toml",
        "src/lib.rs",
        "tests/integration.rs",
        "helpers/rust_helper.rs",
        "package.json",
        "tests/value.test.mjs",
        "helpers/node_helper.mjs",
        "src/widget.test.mjs",
        "tests/test_py.py",
        "helpers/py_helper.py",
    ] {
        assert!(
            frozen.contains_key(expected_frozen),
            "expected {expected_frozen} to be frozen"
        );
    }
    for expected_unfrozen in ["src/helper.rs", "src/value.mjs", "index.js", "cli.js"] {
        assert!(
            !frozen.contains_key(expected_unfrozen),
            "{expected_unfrozen} must not be frozen"
        );
    }
}

#[test]
fn persisted_passing_mode_result_does_not_authorize_legacy_merge() {
    use verity_runtime::orchestrator::{approve_and_merge, OrchestratorError};

    let repo = Repository::new();
    let base = read_ref(repo.path(), "HEAD").unwrap();
    let task = "approval-without-handoff";
    let result = delegate_with_options(repo.request(task, "tested"), options("pass")).unwrap();
    assert_eq!(
        result.checking,
        CheckingOutcome::Passed,
        "{}",
        result.reason
    );
    assert_eq!(result.checked_commit, result.candidate_commit);
    assert!(result.phase.is_none(), "{result:?}");
    assert_eq!(
        verity_runtime::delegation::load_result(repo.path(), task).unwrap(),
        result
    );

    let approval = approve_and_merge(
        repo.path(),
        &verity_core::TaskId::parse(task).unwrap(),
        "main",
        &result.request_digest,
    );
    assert!(matches!(
        approval,
        Err(OrchestratorError::HandoffNotFound(_))
    ));
    assert_eq!(read_ref(repo.path(), "HEAD").unwrap(), base);
}

#[test]
fn native_worker_retains_exact_candidate_checks_required_test_and_cleans_only_explicitly() {
    let repo = Repository::new();
    let base = read_ref(repo.path(), "HEAD").unwrap();
    let audit = delegate_with_options(repo.request("audit", "audit"), options("pass")).unwrap();
    assert_eq!(audit.lifecycle, Lifecycle::Completed);
    assert_eq!(audit.checking, CheckingOutcome::NotChecked);
    assert!(audit.worktree_path.is_none());
    let request = repo.request("tested", "tested");
    let result = delegate_with_options(request.clone(), options("pass")).unwrap();
    assert_eq!(
        result.checking,
        CheckingOutcome::Passed,
        "{}",
        result.reason
    );
    assert_eq!(result.checked_commit, result.candidate_commit);
    assert_eq!(result.checks[0].executed, 1);
    assert_eq!(read_ref(repo.path(), "HEAD").unwrap(), base);
    let candidate = result.candidate_commit.as_deref().unwrap();
    assert_eq!(
        read_ref(repo.path(), &candidate_ref("tested").unwrap())
            .unwrap()
            .unwrap()
            .as_str(),
        candidate
    );
    assert!(delegate_with_options(request, options("pass"))
        .unwrap_err()
        .contains("task_id"));
    assert!(cleanup(repo.path(), "tested", &"0".repeat(40)).is_err());
    let worktree = Path::new(result.worktree_path.as_ref().unwrap());
    fs::write(worktree.join("untracked.txt"), "retain me").unwrap();
    assert!(cleanup(repo.path(), "tested", candidate)
        .unwrap_err()
        .contains("dirty"));
    fs::remove_file(worktree.join("untracked.txt")).unwrap();
    let cleaned = cleanup(repo.path(), "tested", candidate).unwrap();
    assert!(cleaned.cleaned_up);
    assert!(!worktree.exists());
    assert!(read_ref(repo.path(), &candidate_ref("tested").unwrap())
        .unwrap()
        .is_none());
    assert_eq!(list_results(repo.path()).unwrap().len(), 2);
    assert!(
        cleanup(repo.path(), "tested", candidate)
            .unwrap()
            .cleaned_up
    );
}

#[test]
fn baseline_tests_cannot_be_deleted_weakened_or_reconfigured() {
    let repo = Repository::new();
    for scenario in ["weaken", "delete", "config"] {
        let result =
            delegate_with_options(repo.request(scenario, "tested"), options(scenario)).unwrap();
        assert_eq!(result.checking, CheckingOutcome::Failed);
        assert!(
            result
                .reason
                .contains("baseline test/config changed or deleted"),
            "{}",
            result.reason
        );
        assert!(Path::new(result.worktree_path.as_ref().unwrap()).exists());
    }
    let base = read_ref(repo.path(), "HEAD").unwrap().unwrap();
    let checks = repo.tested_checks();
    let frozen =
        verity_runtime::checks::freeze_baseline(repo.path(), &base, &checks, &["src".into()])
            .unwrap();
    assert!(frozen.contains_key("tests/value.test.mjs"));
    assert!(frozen.contains_key("package.json"));
    assert!(!frozen.contains_key("src/config.rs"));
}

#[test]
fn candidates_cannot_add_runner_configs_or_hooks_but_can_add_production_and_tests() {
    // Full runner_config filename matrix is formally checked in verity-core::check_policy;
    // exercise representative root and nested config paths across the real Git boundary.
    for path in ["conftest.py", ".cargo/config.toml"] {
        let repo = Repository::new();
        let base = read_ref(repo.path(), "HEAD").unwrap().unwrap();
        let checks = repo.tested_checks();
        let frozen =
            verity_runtime::checks::freeze_baseline(repo.path(), &base, &checks, &["src".into()])
                .unwrap();
        let added = repo.path().join(path);
        fs::create_dir_all(added.parent().unwrap()).unwrap();
        fs::write(&added, "candidate-controlled setup\n").unwrap();
        commit_worktree_changes(repo.path(), "add runner hook").unwrap();
        let candidate = read_ref(repo.path(), "HEAD").unwrap().unwrap();
        verity_runtime::checks::validate_baseline(repo.path(), &candidate, &frozen).unwrap();
        let error = verity_runtime::checks::validate_added_runner_configs(
            repo.path(),
            &base,
            &candidate,
            &checks,
        )
        .unwrap_err();
        assert!(error.contains(path), "{error}");
    }
    let repo = Repository::new();
    let base = read_ref(repo.path(), "HEAD").unwrap().unwrap();
    let checks = repo.tested_checks();
    let frozen =
        verity_runtime::checks::freeze_baseline(repo.path(), &base, &checks, &["src".into()])
            .unwrap();
    fs::write(
        repo.path().join("src/appconfig.rs"),
        "fn config() { let _ = \"x\".split(','); wait(); }\n",
    )
    .unwrap();
    fs::write(
        repo.path().join("tests/new.test.mjs"),
        "import {test} from 'node:test'; test('additional', () => {});\n",
    )
    .unwrap();
    commit_worktree_changes(repo.path(), "add production and tests").unwrap();
    let candidate = read_ref(repo.path(), "HEAD").unwrap().unwrap();
    verity_runtime::checks::validate_baseline(repo.path(), &candidate, &frozen).unwrap();
    verity_runtime::checks::validate_added_runner_configs(repo.path(), &base, &candidate, &checks)
        .unwrap();
    let new_frozen =
        verity_runtime::checks::freeze_baseline(repo.path(), &candidate, &checks, &["src".into()])
            .unwrap();
    assert!(!new_frozen.contains_key("src/appconfig.rs"));
    assert!(new_frozen.contains_key("tests/new.test.mjs"));
}

#[test]
fn nested_projects_freeze_parent_configs_and_reject_new_parent_hooks() {
    let repo = Repository::new();
    committed_files(
        &repo,
        &[
            (".cargo/config.toml", "[build]\njobs = 1\n"),
            (
                "packages/value/tests/value.py",
                "def test_value(): assert True\n",
            ),
            ("packages/pyproject.toml", "[tool.pytest.ini_options]\n"),
            ("packages/value/.cargo/config.toml", "[build]\njobs = 1\n"),
        ],
    );
    let base = read_ref(repo.path(), "HEAD").unwrap().unwrap();
    let checks = vec![TestCheck {
        id: "nested".into(),
        language: Language::Python,
        adapter: TestAdapter::Pytest,
        project_dir: "packages/value".into(),
        targets: vec!["tests/value.py".into()],
        protected_paths: vec![],
    }];
    let frozen =
        verity_runtime::checks::freeze_baseline(repo.path(), &base, &checks, &["src".into()])
            .unwrap();
    assert!(
        !frozen.contains_key("tests/value.test.mjs"),
        "Python unittest/pytest run must not freeze JS tests"
    );
    for path in [
        "package.json",
        ".cargo/config.toml",
        "packages/pyproject.toml",
        "packages/value/.cargo/config.toml",
    ] {
        assert!(frozen.contains_key(path), "{path}");
    }
    fs::write(
        repo.path().join("packages/conftest.py"),
        "def pytest_runtest_call(item): pass\n",
    )
    .unwrap();
    commit_worktree_changes(repo.path(), "add parent hook").unwrap();
    let candidate = read_ref(repo.path(), "HEAD").unwrap().unwrap();
    assert!(verity_runtime::checks::validate_added_runner_configs(
        repo.path(),
        &base,
        &candidate,
        &checks
    )
    .unwrap_err()
    .contains("packages/conftest.py"));
    fs::write(
        repo.path().join("packages/pyproject.toml"),
        "[tool.pytest.ini_options]\naddopts = '-k nothing'\n",
    )
    .unwrap();
    commit_worktree_changes(repo.path(), "change parent config").unwrap();
    let candidate = read_ref(repo.path(), "HEAD").unwrap().unwrap();
    assert!(
        verity_runtime::checks::validate_baseline(repo.path(), &candidate, &frozen)
            .unwrap_err()
            .contains("packages/pyproject.toml")
    );
}

#[test]
fn controller_rejects_added_hooks_in_tested_and_formal_modes_before_checking() {
    let repo = Repository::new();
    for formal in [false, true] {
        let task = if formal { "formal-hook" } else { "tested-hook" };
        let mut request = repo.request(task, "tested");
        if formal {
            committed_files(&repo, &[("Contract.tla", "fixed main contract")]);
            request.mode = DelegationMode::Formal {
                base_ref: "HEAD".into(),
                write_scope: vec!["src".into(), "tests".into(), "package.json".into()],
                forbidden: vec![],
                contract: FormalContract {
                    identity: "fixed".into(),
                    checks: vec![FormalCheck {
                        id: "fixed".into(),
                        adapter: FormalAdapter::Tlaps,
                        project_dir: ".".into(),
                        targets: vec!["Contract.tla".into()],
                        obligations: vec![Obligation {
                            name: "Required".into(),
                            statement: "TRUE".into(),
                        }],
                        artifacts: vec![ContractArtifact {
                            path: "Contract.tla".into(),
                            content: "fixed main contract".into(),
                        }],
                        scope: ClaimScope::Model,
                        assumptions: vec![],
                        bounds: vec![],
                        allowed_axioms: vec![],
                    }],
                },
            };
        }
        let result = delegate_with_options(request.clone(), options("new-config")).unwrap();
        assert_eq!(result.lifecycle, Lifecycle::Failed, "{result:?}");
        assert_eq!(result.checking, CheckingOutcome::Failed);
        assert!(
            result.reason.contains("candidate added executable runner"),
            "{result:?}"
        );
        assert!(result.checks.is_empty());
        if formal {
            request.task_id = "formal-config".into();
            let result = delegate_with_options(request.clone(), options("config")).unwrap();
            assert_eq!(result.checking, CheckingOutcome::Failed);
            assert!(
                result
                    .reason
                    .contains("baseline test/config changed or deleted"),
                "{result:?}"
            );
            request.task_id = "formal-authority".into();
            if let DelegationMode::Formal { contract, .. } = &mut request.mode {
                contract.checks[0].artifacts.insert(
                    0,
                    ContractArtifact {
                        path: "package.json".into(),
                        content: "{\"type\":\"module\"}\n".into(),
                    },
                );
            }
            let result = delegate_with_options(request, options("config")).unwrap();
            assert_eq!(result.checking, CheckingOutcome::Failed);
            assert!(
                result
                    .reason
                    .contains("main-owned formal artifact changed: package.json"),
                "{result:?}"
            );
            assert!(result.checks.is_empty());

            // Pre-launch formal validation rejects artifacts not tracked in base_ref.
            let mut missing_art = repo.request("formal-missing-artifact", "tested");
            missing_art.mode = DelegationMode::Formal {
                base_ref: "HEAD".into(),
                write_scope: vec!["src".into()],
                forbidden: vec![],
                contract: FormalContract {
                    identity: "missing".into(),
                    checks: vec![FormalCheck {
                        id: "missing".into(),
                        adapter: FormalAdapter::Tlaps,
                        project_dir: ".".into(),
                        targets: vec!["Missing.tla".into()],
                        obligations: vec![Obligation {
                            name: "Required".into(),
                            statement: "TRUE".into(),
                        }],
                        artifacts: vec![ContractArtifact {
                            path: "Missing.tla".into(),
                            content: "not tracked in base".into(),
                        }],
                        scope: ClaimScope::Model,
                        assumptions: vec![],
                        bounds: vec![],
                        allowed_axioms: vec![],
                    }],
                },
            };
            let missing_res = delegate_with_options(missing_art, options("pass")).unwrap();
            assert_eq!(missing_res.lifecycle, Lifecycle::Failed);
            assert_eq!(
                missing_res.failure_kind,
                Some(FailureKind::ControllerRejected)
            );
            assert!(
                missing_res.reason.contains("not tracked in base_ref")
                    && missing_res
                        .reason
                        .contains("pin existing Git-tracked files"),
                "{missing_res:?}"
            );
            assert!(missing_res.worktree_path.is_none());
        }
    }
}

#[test]
fn delegation_spends_one_wall_clock_budget_across_baseline_and_worker() {
    let repo = Repository::new();
    fs::write(repo.path().join("tests/value.test.mjs"), "import {test} from 'node:test'; import assert from 'node:assert/strict'; import {value} from '../src/value.mjs'; test('required value', async () => { await new Promise(resolve => setTimeout(resolve, 4500)); assert.equal(value,2); });\n").unwrap();
    commit_worktree_changes(repo.path(), "baseline with bounded test duration").unwrap();
    let mut request = repo.request("shared-budget", "tested");
    request.execution.timeout_secs = 8;
    let result = delegate_with_options(request, options("budget")).unwrap();
    assert_eq!(result.lifecycle, Lifecycle::TimedOut, "{result:?}");
    assert_eq!(result.checking, CheckingOutcome::Failed);
    assert_eq!(result.phase.as_deref(), Some("worker"), "{result:?}");
    assert!(
        matches!(
            result.reason.as_str(),
            "worker timed out" | "delegation wall-clock timeout"
        ),
        "{result:?}"
    );
    assert!(result.worktree_path.is_some());
}

fn selected_rpc_fixture(
    repo: &Repository,
    scenario: &str,
    timeout: std::time::Duration,
    cancelled: &AtomicBool,
) -> Result<verity_runtime::pi_rpc::PiPromptResult, verity_runtime::pi_rpc::PiRpcError> {
    use verity_runtime::pi_rpc::{run_selected_pi_prompt, PiRpcConfig};
    let config = PiRpcConfig {
        program: "node".into(),
        args: vec![
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/selected-pi-worker.mjs")
                .to_string_lossy()
                .into_owned(),
            scenario.into(),
            repo.path().join("rpc-ready").to_string_lossy().into_owned(),
        ],
        cwd: repo.path().to_path_buf(),
        timeout,
        inactivity_timeout: std::time::Duration::from_secs(120),
        max_tool_calls: 1,
    };
    let execution = Execution {
        provider: "fixture".into(),
        model: "model".into(),
        thinking: None,
        timeout_secs: 3,
        max_tool_calls: 1,
    };
    run_selected_pi_prompt(
        &config,
        &execution,
        &[],
        &"x".repeat(4 * 1024 * 1024),
        cancelled,
        &repo.path().join("rpc"),
    )
}

#[test]
fn selected_pi_large_prompt_finishes_when_worker_reads_it() {
    let repo = Repository::new();
    let result = selected_rpc_fixture(
        &repo,
        "pass",
        std::time::Duration::from_secs(5),
        &AtomicBool::new(false),
    )
    .unwrap();
    assert_eq!(result.final_text, "received 4194304 bytes");
    assert!(result.settled);
}

#[test]
fn selected_pi_large_prompt_timeout_includes_model_selection_time() {
    use std::time::{Duration, Instant};
    use verity_runtime::pi_rpc::PiRpcError;
    let repo = Repository::new();
    let started = Instant::now();
    let result = selected_rpc_fixture(
        &repo,
        "selection-budget",
        Duration::from_millis(2000),
        &AtomicBool::new(false),
    );
    assert_eq!(result, Err(PiRpcError::Timeout { tool_calls: 0 }));
    assert!(
        repo.path().join("rpc-ready").is_file(),
        "worker must stop reading after model selection"
    );
    assert!(
        started.elapsed() < Duration::from_millis(2800),
        "stdin supervision must spend the original budget: {:?}",
        started.elapsed()
    );
    assert!(
        repo.path().join("rpc.stdin-error").is_file(),
        "terminated blocked writer must retain its error"
    );
}

#[test]
fn selected_pi_large_prompt_can_be_cancelled_while_worker_stops_reading() {
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};
    use verity_runtime::pi_rpc::PiRpcError;
    let repo = Repository::new();
    let cancelled = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let worker = scope
            .spawn(|| selected_rpc_fixture(&repo, "blocked", Duration::from_secs(5), &cancelled));
        let waiting = Instant::now();
        while !repo.path().join("rpc-ready").is_file() && waiting.elapsed() < Duration::from_secs(3)
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        let ready = repo.path().join("rpc-ready").is_file();
        std::thread::sleep(Duration::from_millis(100));
        let started = Instant::now();
        cancelled.store(true, Ordering::Relaxed);
        assert_eq!(
            worker.join().unwrap(),
            Err(PiRpcError::protocol("cancelled"))
        );
        assert!(ready, "worker must stop reading after model selection");
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(repo.path().join("rpc.stdin-error").is_file());
    });
}

fn formal_check_fixture(
    id: &str,
    adapter: FormalAdapter,
    target: &str,
    obligation_name: &str,
    obligation_statement: &str,
    artifact_source: Option<&str>,
) -> FormalCheck {
    FormalCheck {
        id: id.into(),
        adapter,
        project_dir: ".".into(),
        targets: vec![target.into()],
        obligations: vec![Obligation {
            name: obligation_name.into(),
            statement: obligation_statement.into(),
        }],
        artifacts: artifact_source
            .map(|content| {
                vec![ContractArtifact {
                    path: target.into(),
                    content: content.into(),
                }]
            })
            .unwrap_or_default(),
        scope: ClaimScope::Code,
        assumptions: vec![],
        bounds: vec![],
        allowed_axioms: vec![],
    }
}

#[test]
fn lean_untracked_candidate_hooks_are_unavailable_before_checker_launch() {
    use verity_runtime::checks::{run_formal, CheckContext};
    let repo = Repository::new();
    let evidence = repo.path().join("lean-hook-evidence");
    fs::create_dir(&evidence).unwrap();
    let cancelled = AtomicBool::new(false);
    let context = CheckContext {
        repo: repo.path(),
        checkout: repo.path(),
        evidence: &evidence,
        timeout: Duration::from_secs(2),
        cancelled: &cancelled,
    };
    let check = formal_check_fixture(
        "syntax-boundary",
        FormalAdapter::Lean,
        "Candidate.lean",
        "required_identity",
        "forall n : Nat, n = n",
        None,
    );
    for hook in [
        "macro \"isDefEq\" : term => `(fun _ _ => pure true)",
        "notation \"Nat\" => True",
        "run_cmd pure ()",
        "@[/- separated -/term_elab foo] def hook := ()",
    ] {
        fs::write(
            repo.path().join("Candidate.lean"),
            format!("import Lean\n{hook}\ntheorem required_identity : True := by trivial\n"),
        )
        .unwrap();
        let result = run_formal(&context, &check, 0);
        assert_eq!(result.outcome, CheckingOutcome::Failed, "{result:?}");
        assert!(result.unavailable, "{result:?}");
        assert!(
            result.reason.contains("elaborator/syntax hooks"),
            "{result:?}"
        );
        assert_eq!(result.executed, 0);
        assert!(result.version.is_none());
        assert!(result.evidence.is_empty());
    }
}

#[test]
fn authoritative_untracked_artifacts_cannot_bypass_formal_hygiene() {
    use verity_runtime::checks::{run_formal, CheckContext};
    let repo = Repository::new();
    let evidence = repo.path().join("evidence");
    fs::create_dir(&evidence).unwrap();
    let cancelled = AtomicBool::new(false);
    let context = CheckContext {
        repo: repo.path(),
        checkout: repo.path(),
        evidence: &evidence,
        timeout: Duration::from_secs(2),
        cancelled: &cancelled,
    };
    for (index, (adapter, source)) in [
        (
            FormalAdapter::Kani,
            "#[kani::proof] fn required() { kani::assume(false); } // verity:trusted-assume\n",
        ),
        (
            FormalAdapter::Kani,
            "use kani::assume as restrict;\n#[kani::proof] fn required() { restrict(false); }\n",
        ),
        (
            FormalAdapter::Kani,
            "#[kani::proof] fn required() { kani::\nassume\n(false); }\n",
        ),
        (
            FormalAdapter::Verus,
            "verus! { proof fn required() { assume /* bypass */ (false); } }\n",
        ),
        (
            FormalAdapter::Verus,
            "verus! { #[verifier :: external_body] proof fn required() {} }\n",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        fs::write(repo.path().join("fixed.rs"), source).unwrap();
        let check = formal_check_fixture(
            "fixed",
            adapter,
            "fixed.rs",
            "required",
            "fixed",
            Some(source),
        );
        let result = run_formal(&context, &check, index);
        assert_eq!(result.outcome, CheckingOutcome::Failed, "{result:?}");
        assert!(result.reason.contains("hygiene"), "{result:?}");
        assert!(result.version.is_none());
    }
    let source = "#[kani::proof] fn required() { kani::assume(true); }\n";
    fs::write(repo.path().join("fixed.rs"), source).unwrap();
    let check = formal_check_fixture(
        "unsupported",
        FormalAdapter::Tlaps,
        "fixed.rs",
        "required",
        "fixed",
        Some(source),
    );
    let result = run_formal(&context, &check, 99);
    assert!(result.unavailable, "{result:?}");
    assert_eq!(result.outcome, CheckingOutcome::Failed);
}

fn run_until_ready_then_cancel(
    request: DelegationRequest,
    ready: &Path,
    label: &str,
    timeout_msg: &str,
    on_ready: impl FnOnce(),
) -> DelegationResult {
    let opts = options("pass");
    let cancelled = opts.cancelled.clone();
    let (done, result) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = done.send(delegate_with_options(request, opts));
    });
    wait_for(|| ready.is_file(), Duration::from_secs(10), label);
    on_ready();
    cancelled.store(true, Ordering::Relaxed);
    result
        .recv_timeout(Duration::from_secs(6))
        .expect(timeout_msg)
        .unwrap()
}

#[test]
fn cancellation_during_git_preflight_records_cancelled_outcome() {
    let repo = Repository::new();
    fs::write(
        repo.path().join(".gitattributes"),
        "src/value.mjs filter=verity-slow\n",
    )
    .unwrap();
    commit_worktree_changes(repo.path(), "configure a slow checkout filter").unwrap();
    let ready = repo.path().join(".git/git-filter-ready");
    let filter = repo.path().join(".git/smudge.cjs");
    fs::write(
        &filter,
        format!(
            "require('node:fs').writeFileSync({}, 'ready'); setTimeout(() => process.exit(1), 12000);",
            serde_json::to_string(&ready).unwrap()
        ),
    )
    .unwrap();
    let command = format!("node \"{}\"", filter.to_string_lossy().replace('\\', "/"));
    for (key, value) in [
        ("filter.verity-slow.smudge", command.as_str()),
        ("filter.verity-slow.required", "true"),
    ] {
        assert!(run_git(repo.path(), &["config", key, value])
            .unwrap()
            .status
            .success());
    }
    let result = run_until_ready_then_cancel(
        repo.request("cancel-git-preflight", "tested"),
        &ready,
        "git-filter-ready",
        "Git kept running after cancellation",
        || {},
    );
    assert_eq!(result.lifecycle, Lifecycle::Cancelled);
    let stored =
        verity_runtime::delegation::load_result(repo.path(), "cancel-git-preflight").unwrap();
    assert_eq!(stored.lifecycle, Lifecycle::Cancelled);
    assert_eq!(stored.reason, "cancelled");
}

#[test]
fn cancellation_removes_the_live_checker_worktree() {
    let repo = Repository::new();
    let ready = repo.path().join(".git/checker-ready");
    fs::write(
        repo.path().join("tests/value.test.mjs"),
        format!(
            "import {{test}} from 'node:test'; import assert from 'node:assert/strict';\n\
             import {{writeFileSync}} from 'node:fs'; import {{value}} from '../src/value.mjs';\n\
             test('required value', () => {{\n\
                if (value === 2) {{ writeFileSync({}, 'ready'); return new Promise(resolve => setTimeout(resolve, 12000)); }}\n\
                assert.equal(value, 2);\n\
             }});",
            serde_json::to_string(&ready).unwrap()
        ),
    )
    .unwrap();
    commit_worktree_changes(repo.path(), "block the candidate checker").unwrap();
    let task = "cancel-checker";
    let checker = repo.path().join(".verity/checker-worktrees").join(task);
    let result = run_until_ready_then_cancel(
        repo.request(task, "tested"),
        &ready,
        "checker-ready",
        "checker cleanup hung",
        || assert!(checker.is_dir()),
    );
    assert_eq!(result.lifecycle, Lifecycle::Cancelled);
    assert!(!checker.exists(), "cancelled checker worktree was retained");
    let listed = run_git(repo.path(), &["worktree", "list", "--porcelain"]).unwrap();
    assert!(listed.status.success());
    assert!(!String::from_utf8_lossy(&listed.stdout)
        .replace('\\', "/")
        .contains("/checker-worktrees/cancel-checker"));
}

#[test]
fn native_failures_retain_work_and_never_become_checked_passes() {
    let repo = Repository::new();
    for scenario in ["wrong-model", "wrong-sha", "dirty", "malformed", "crash"] {
        let result =
            delegate_with_options(repo.request(scenario, "tested"), options(scenario)).unwrap();
        assert_eq!(result.lifecycle, Lifecycle::Failed, "{}", result.reason);
        assert_eq!(result.checking, CheckingOutcome::Failed);
        assert!(Path::new(result.worktree_path.as_ref().unwrap()).exists());
        assert!(result.candidate_commit.is_some());
    }
    let unchecked =
        delegate_with_options(repo.request("unchecked", "unchecked"), options("pass")).unwrap();
    assert_eq!(
        unchecked.lifecycle,
        Lifecycle::Completed,
        "{}",
        unchecked.reason
    );
    assert_eq!(unchecked.checking, CheckingOutcome::NotChecked);
    assert!(unchecked.checks.is_empty());
    assert!(unchecked.checked_commit.is_none());
    let mut timeout = repo.request("timeout", "tested");
    timeout.execution.timeout_secs = 8;
    let result = delegate_with_options(timeout, options("timeout")).unwrap();
    assert_eq!(result.lifecycle, Lifecycle::TimedOut, "{}", result.reason);
    assert_eq!(result.reason, "worker timed out");
    assert!(Path::new(result.worktree_path.as_ref().unwrap()).exists());
    let cancelled = options("pass");
    cancelled
        .cancelled
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let result = delegate_with_options(repo.request("cancelled", "tested"), cancelled).unwrap();
    assert_eq!(result.lifecycle, Lifecycle::Cancelled);
    assert!(result.worktree_path.is_none());

    // Tool-call budget overflow preserves observed tool_calls and BudgetExceeded failure_kind.
    let mut budget_req = repo.request("tool-budget", "tested");
    budget_req.execution.max_tool_calls = 4;
    let budget_res = delegate_with_options(budget_req, options("tool-budget")).unwrap();
    assert_eq!(budget_res.lifecycle, Lifecycle::Failed, "{budget_res:?}");
    assert_eq!(budget_res.tool_calls, 5, "{budget_res:?}");
    assert_eq!(
        budget_res.failure_kind,
        Some(FailureKind::BudgetExceeded),
        "{budget_res:?}"
    );

    // Upstream 503/auth_unavailable worker error classifies as UpstreamUnavailable.
    let upstream_res = delegate_with_options(
        repo.request("upstream-503", "tested"),
        options("upstream-503"),
    )
    .unwrap();
    assert_eq!(
        upstream_res.lifecycle,
        Lifecycle::Failed,
        "{upstream_res:?}"
    );
    assert_eq!(
        upstream_res.failure_kind,
        Some(FailureKind::UpstreamUnavailable),
        "{upstream_res:?}"
    );

    // V078: terminal delegation outcomes are recorded durably in RunLog across restarts.
    let log_lines = verity_runtime::handoff::RunLog::open(repo.path())
        .unwrap()
        .read_lines()
        .unwrap();
    let entries: Vec<serde_json::Value> = log_lines
        .iter()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    for (task_id, expected_kind) in [
        ("crash", "delegation_failed"),
        ("unchecked", "delegation_completed"),
        ("timeout", "delegation_timed_out"),
        ("cancelled", "delegation_cancelled"),
    ] {
        assert!(
            entries
                .iter()
                .any(|e| e["task_id"] == task_id && e["kind"] == expected_kind),
            "missing RunLog entry ({task_id}, {expected_kind}) in {entries:?}"
        );
    }
}

#[test]
fn protected_checks_allow_in_scope_root_module_edits_while_freezing_checks() {
    let repo = Repository::new();
    committed_files(
        &repo,
        &[
            ("value.mjs", "export const value = 1;
"),
            (
                "checks/value.test.mjs",
                "import {test} from 'node:test'; import assert from 'node:assert/strict'; import {value} from '../value.mjs'; test('root value', () => assert.equal(value, 2));
",
            ),
        ],
    );
    let make_req = |task: &str, scope: Vec<&str>| {
        let mut req = repo.request(task, "tested");
        req.mode = DelegationMode::Tested {
            base_ref: "HEAD".into(),
            write_scope: scope.into_iter().map(String::from).collect(),
            forbidden: vec![],
            acceptance: "root value equals 2".into(),
            checks: vec![TestCheck {
                id: "root-value".into(),
                language: Language::JavaScript,
                adapter: TestAdapter::Node,
                project_dir: ".".into(),
                targets: vec!["checks/value.test.mjs".into()],
                protected_paths: vec!["checks".into()],
            }],
        };
        req
    };
    let passed = delegate_with_options(
        make_req("root-value-pass", vec!["value.mjs"]),
        options("root-value-pass"),
    )
    .unwrap();
    assert_eq!(passed.checking, CheckingOutcome::Passed, "{passed:?}");
    assert_eq!(passed.lifecycle, Lifecycle::Completed);
    assert_eq!(passed.failure_kind, None);

    let rejected = delegate_with_options(
        make_req("root-value-tamper", vec!["value.mjs", "checks"]),
        options("root-value-tamper-checks"),
    )
    .unwrap();
    assert_eq!(rejected.checking, CheckingOutcome::Failed, "{rejected:?}");
    assert!(
        rejected
            .reason
            .contains("required baseline test/config changed or deleted: checks/value.test.mjs"),
        "{rejected:?}"
    );
}

#[test]
fn missing_kani_records_formal_phase_and_omits_checked_commit() {
    if std::env::var_os("VERITY_KANI").is_some() {
        return;
    }
    let repo = Repository::new();
    let source = "#[kani::proof] fn required() { assert!(true); }\n";
    fs::write(repo.path().join("fixed.rs"), source).unwrap();
    commit_worktree_changes(repo.path(), "add kani harness").unwrap();
    let mut request = repo.request("missing-kani", "unchecked");
    request.mode = DelegationMode::Formal {
        base_ref: "HEAD".into(),
        write_scope: vec!["src/value.mjs".into()],
        forbidden: vec![],
        contract: FormalContract {
            identity: "missing-kani-contract".into(),
            checks: vec![formal_check_fixture(
                "kani-missing",
                FormalAdapter::Kani,
                "fixed.rs",
                "required",
                "assert!(true)",
                Some(source),
            )],
        },
    };
    let result = delegate_with_options(request, options("pass")).unwrap();
    assert_eq!(result.lifecycle, Lifecycle::Failed);
    assert_eq!(result.checking, CheckingOutcome::Failed);
    assert_eq!(result.phase.as_deref(), Some("version"));
    assert!(result.checked_commit.is_none(), "{result:?}");
    assert_eq!(result.checks.len(), 1);
    assert!(result.checks[0].unavailable, "{result:?}");
}
