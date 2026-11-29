use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use verity_core::delegation::*;
use verity_runtime::delegation::{
    candidate_ref, cleanup, delegate_with_options, list_results, DelegateOptions,
};
use verity_runtime::git::{commit_worktree_changes, read_ref, run_git};

static NEXT_FIXTURE: AtomicUsize = AtomicUsize::new(0);

struct Repository(PathBuf);
impl Repository {
    fn new() -> Self {
        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = loop {
            let path = std::env::temp_dir().join(format!(
                "verity-delegation-{}-{timestamp}-{}",
                std::process::id(),
                NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::create_dir(&path) {
                Ok(()) => break path,
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("create fixture {}: {error}", path.display()),
            }
        };
        fs::create_dir_all(path.join("src")).unwrap();
        fs::create_dir_all(path.join("tests")).unwrap();
        fs::write(path.join("src/value.mjs"), "export const value = 1;\n").unwrap();
        fs::write(
            path.join("src/config.rs"),
            "fn config() { let _ = \"a\".split(','); wait(); }\n",
        )
        .unwrap();
        fs::write(path.join("package.json"), "{\"type\":\"module\"}\n").unwrap();
        fs::write(path.join("tests/value.test.mjs"), "import {test} from 'node:test'; import assert from 'node:assert/strict'; import {value} from '../src/value.mjs'; test('required value',()=>assert.equal(value,2));\n").unwrap();
        let init = run_git(&path, &["init", "-b", "main"]).unwrap();
        assert!(
            init.status.success(),
            "git init -b main in {} failed: {}\nstdout: {}\nstderr: {}",
            path.display(),
            init.status,
            String::from_utf8_lossy(&init.stdout),
            String::from_utf8_lossy(&init.stderr)
        );
        commit_worktree_changes(&path, "baseline").unwrap();
        Self(path)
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
            repo_path: self.0.to_string_lossy().into_owned(),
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
}
impl Drop for Repository {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn options(scenario: &str) -> DelegateOptions {
    DelegateOptions { pi_program: Some("node".into()), pi_args: vec![Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/delegation-worker.mjs").to_string_lossy().into_owned(), scenario.into()],
        providers_json: Some(r#"[{"id":"fixture","base_url":"http://127.0.0.1:1/v1","api":"openai_compatible","models":["model"],"api_key_env":null},{"id":"other","base_url":"http://127.0.0.1:1","models":["other"]}]"#.into()),
        provider_keys: BTreeMap::from([("VERITY_DESKTOP_KEY_OTHER".into(), "unused-fixture-value".into())]), cancelled: Arc::new(AtomicBool::new(false)) }
}

#[test]
fn native_worker_retains_exact_candidate_checks_required_test_and_cleans_only_explicitly() {
    let repo = Repository::new();
    let base = read_ref(&repo.0, "HEAD").unwrap();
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
    assert_eq!(read_ref(&repo.0, "HEAD").unwrap(), base);
    let candidate = result.candidate_commit.as_deref().unwrap();
    assert_eq!(
        read_ref(&repo.0, &candidate_ref("tested").unwrap())
            .unwrap()
            .unwrap()
            .as_str(),
        candidate
    );
    assert!(delegate_with_options(request, options("pass"))
        .unwrap_err()
        .contains("task_id"));
    assert!(cleanup(&repo.0, "tested", &"0".repeat(40)).is_err());
    let worktree = Path::new(result.worktree_path.as_ref().unwrap());
    fs::write(worktree.join("untracked.txt"), "retain me").unwrap();
    assert!(cleanup(&repo.0, "tested", candidate)
        .unwrap_err()
        .contains("dirty"));
    fs::remove_file(worktree.join("untracked.txt")).unwrap();
    let cleaned = cleanup(&repo.0, "tested", candidate).unwrap();
    assert!(cleaned.cleaned_up);
    assert!(!worktree.exists());
    assert!(read_ref(&repo.0, &candidate_ref("tested").unwrap())
        .unwrap()
        .is_none());
    assert_eq!(list_results(&repo.0).unwrap().len(), 2);
    assert!(cleanup(&repo.0, "tested", candidate).unwrap().cleaned_up);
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
    let base = read_ref(&repo.0, "HEAD").unwrap().unwrap();
    let checks = match repo.request("frozen", "tested").mode {
        DelegationMode::Tested { checks, .. } => checks,
        _ => unreachable!(),
    };
    let frozen = verity_runtime::checks::freeze_baseline(&repo.0, &base, &checks).unwrap();
    assert!(frozen.contains_key("tests/value.test.mjs"));
    assert!(frozen.contains_key("package.json"));
    assert!(!frozen.contains_key("src/config.rs"));
}

#[test]
fn candidates_cannot_add_runner_configs_or_hooks_but_can_add_production_and_tests() {
    for path in [
        "conftest.py",
        "tests/conftest.py",
        "pytest.ini",
        "vitest.config.ts",
        "vitest.config.mts",
        "vite.config.js",
        "build.rs",
        ".cargo/config.toml",
        "tests/__init__.py",
        "sitecustomize.py",
    ] {
        let repo = Repository::new();
        let base = read_ref(&repo.0, "HEAD").unwrap().unwrap();
        let checks = match repo.request("freeze", "tested").mode {
            DelegationMode::Tested { checks, .. } => checks,
            _ => unreachable!(),
        };
        let frozen = verity_runtime::checks::freeze_baseline(&repo.0, &base, &checks).unwrap();
        let added = repo.0.join(path);
        fs::create_dir_all(added.parent().unwrap()).unwrap();
        fs::write(&added, "candidate-controlled setup\n").unwrap();
        commit_worktree_changes(&repo.0, "add runner hook").unwrap();
        let candidate = read_ref(&repo.0, "HEAD").unwrap().unwrap();
        verity_runtime::checks::validate_baseline(&repo.0, &candidate, &frozen).unwrap();
        let error = verity_runtime::checks::validate_added_runner_configs(
            &repo.0, &base, &candidate, &checks,
        )
        .unwrap_err();
        assert!(error.contains(path), "{error}");
    }
    let repo = Repository::new();
    let base = read_ref(&repo.0, "HEAD").unwrap().unwrap();
    let checks = match repo.request("freeze", "tested").mode {
        DelegationMode::Tested { checks, .. } => checks,
        _ => unreachable!(),
    };
    let frozen = verity_runtime::checks::freeze_baseline(&repo.0, &base, &checks).unwrap();
    fs::write(
        repo.0.join("src/appconfig.rs"),
        "fn config() { let _ = \"x\".split(','); wait(); }\n",
    )
    .unwrap();
    fs::write(
        repo.0.join("tests/new.test.mjs"),
        "import {test} from 'node:test'; test('additional', () => {});\n",
    )
    .unwrap();
    commit_worktree_changes(&repo.0, "add production and tests").unwrap();
    let candidate = read_ref(&repo.0, "HEAD").unwrap().unwrap();
    verity_runtime::checks::validate_baseline(&repo.0, &candidate, &frozen).unwrap();
    verity_runtime::checks::validate_added_runner_configs(&repo.0, &base, &candidate, &checks)
        .unwrap();
    let new_frozen = verity_runtime::checks::freeze_baseline(&repo.0, &candidate, &checks).unwrap();
    assert!(!new_frozen.contains_key("src/appconfig.rs"));
    assert!(new_frozen.contains_key("tests/new.test.mjs"));
}

#[test]
fn nested_projects_freeze_parent_configs_and_reject_new_parent_hooks() {
    let repo = Repository::new();
    for (path, content) in [
        (".cargo/config.toml", "[build]\njobs = 1\n"),
        (
            "packages/value/tests/value.py",
            "def test_value(): assert True\n",
        ),
        ("packages/pyproject.toml", "[tool.pytest.ini_options]\n"),
        ("packages/value/.cargo/config.toml", "[build]\njobs = 1\n"),
    ] {
        let path = repo.0.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }
    commit_worktree_changes(&repo.0, "nested project baseline").unwrap();
    let base = read_ref(&repo.0, "HEAD").unwrap().unwrap();
    let checks = vec![TestCheck {
        id: "nested".into(),
        language: Language::Python,
        adapter: TestAdapter::Pytest,
        project_dir: "packages/value".into(),
        targets: vec!["tests/value.py".into()],
        protected_paths: vec![],
    }];
    let frozen = verity_runtime::checks::freeze_baseline(&repo.0, &base, &checks).unwrap();
    for path in [
        "package.json",
        ".cargo/config.toml",
        "packages/pyproject.toml",
        "packages/value/.cargo/config.toml",
    ] {
        assert!(frozen.contains_key(path), "{path}");
    }
    fs::write(
        repo.0.join("packages/conftest.py"),
        "def pytest_runtest_call(item): pass\n",
    )
    .unwrap();
    commit_worktree_changes(&repo.0, "add parent hook").unwrap();
    let candidate = read_ref(&repo.0, "HEAD").unwrap().unwrap();
    assert!(verity_runtime::checks::validate_added_runner_configs(
        &repo.0, &base, &candidate, &checks
    )
    .unwrap_err()
    .contains("packages/conftest.py"));
    fs::write(
        repo.0.join("packages/pyproject.toml"),
        "[tool.pytest.ini_options]\naddopts = '-k nothing'\n",
    )
    .unwrap();
    commit_worktree_changes(&repo.0, "change parent config").unwrap();
    let candidate = read_ref(&repo.0, "HEAD").unwrap().unwrap();
    assert!(
        verity_runtime::checks::validate_baseline(&repo.0, &candidate, &frozen)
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
        }
    }
}

#[test]
fn delegation_spends_one_wall_clock_budget_across_baseline_and_worker() {
    let repo = Repository::new();
    fs::write(repo.0.join("tests/value.test.mjs"), "import {test} from 'node:test'; import assert from 'node:assert/strict'; import {value} from '../src/value.mjs'; test('required value', async () => { await new Promise(resolve => setTimeout(resolve, 550)); assert.equal(value,2); });\n").unwrap();
    commit_worktree_changes(&repo.0, "baseline with bounded test duration").unwrap();
    let mut request = repo.request("shared-budget", "tested");
    request.execution.timeout_secs = 1;
    let result = delegate_with_options(request, options("budget")).unwrap();
    assert_eq!(result.lifecycle, Lifecycle::TimedOut, "{result:?}");
    assert_eq!(result.checking, CheckingOutcome::Failed);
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
            repo.0.join("rpc-ready").to_string_lossy().into_owned(),
        ],
        cwd: repo.0.clone(),
        timeout,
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
        &repo.0.join("rpc"),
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
    assert_eq!(result, Err(PiRpcError::Timeout));
    assert!(
        repo.0.join("rpc-ready").is_file(),
        "worker must stop reading after model selection"
    );
    assert!(
        started.elapsed() < Duration::from_millis(2800),
        "stdin supervision must spend the original budget: {:?}",
        started.elapsed()
    );
    assert!(
        repo.0.join("rpc.stdin-error").is_file(),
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
        while !repo.0.join("rpc-ready").is_file() && waiting.elapsed() < Duration::from_secs(3) {
            std::thread::sleep(Duration::from_millis(10));
        }
        let ready = repo.0.join("rpc-ready").is_file();
        std::thread::sleep(Duration::from_millis(100));
        let started = Instant::now();
        cancelled.store(true, Ordering::Relaxed);
        assert_eq!(
            worker.join().unwrap(),
            Err(PiRpcError::Protocol("cancelled".into()))
        );
        assert!(ready, "worker must stop reading after model selection");
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(repo.0.join("rpc.stdin-error").is_file());
    });
}

#[test]
fn lean_untracked_candidate_hooks_are_unavailable_before_checker_launch() {
    use verity_runtime::checks::{run_formal, CheckContext};
    let repo = Repository::new();
    let evidence = repo.0.join("lean-hook-evidence");
    fs::create_dir(&evidence).unwrap();
    let cancelled = AtomicBool::new(false);
    let context = CheckContext {
        repo: &repo.0,
        checkout: &repo.0,
        evidence: &evidence,
        timeout: std::time::Duration::from_secs(2),
        cancelled: &cancelled,
    };
    let check = FormalCheck {
        id: "syntax-boundary".into(),
        adapter: FormalAdapter::Lean,
        project_dir: ".".into(),
        targets: vec!["Candidate.lean".into()],
        obligations: vec![Obligation {
            name: "required_identity".into(),
            statement: "forall n : Nat, n = n".into(),
        }],
        artifacts: vec![],
        scope: ClaimScope::Code,
        assumptions: vec![],
        bounds: vec![],
        allowed_axioms: vec![],
    };
    for hook in [
        "macro \"isDefEq\" : term => `(fun _ _ => pure true)",
        "notation \"Nat\" => True",
        "run_cmd pure ()",
        "@[/- separated -/term_elab foo] def hook := ()",
    ] {
        fs::write(
            repo.0.join("Candidate.lean"),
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
    let evidence = repo.0.join("evidence");
    fs::create_dir(&evidence).unwrap();
    let cancelled = AtomicBool::new(false);
    let context = CheckContext {
        repo: &repo.0,
        checkout: &repo.0,
        evidence: &evidence,
        timeout: std::time::Duration::from_secs(2),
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
        fs::write(repo.0.join("fixed.rs"), source).unwrap();
        let check = FormalCheck {
            id: "fixed".into(),
            adapter,
            project_dir: ".".into(),
            targets: vec!["fixed.rs".into()],
            obligations: vec![Obligation {
                name: "required".into(),
                statement: "fixed".into(),
            }],
            artifacts: vec![ContractArtifact {
                path: "fixed.rs".into(),
                content: source.into(),
            }],
            scope: ClaimScope::Code,
            assumptions: vec![],
            bounds: vec![],
            allowed_axioms: vec![],
        };
        let result = run_formal(&context, &check, index);
        assert_eq!(result.outcome, CheckingOutcome::Failed, "{result:?}");
        assert!(result.reason.contains("hygiene"), "{result:?}");
        assert!(result.version.is_none());
    }
    let source = "#[kani::proof] fn required() { kani::assume(true); }\n";
    fs::write(repo.0.join("fixed.rs"), source).unwrap();
    let check = FormalCheck {
        id: "unsupported".into(),
        adapter: FormalAdapter::Tlaps,
        project_dir: ".".into(),
        targets: vec!["fixed.rs".into()],
        obligations: vec![Obligation {
            name: "required".into(),
            statement: "fixed".into(),
        }],
        artifacts: vec![ContractArtifact {
            path: "fixed.rs".into(),
            content: source.into(),
        }],
        scope: ClaimScope::Code,
        assumptions: vec![],
        bounds: vec![],
        allowed_axioms: vec![],
    };
    let result = run_formal(&context, &check, 99);
    assert!(result.unavailable, "{result:?}");
    assert_eq!(result.outcome, CheckingOutcome::Failed);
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
    timeout.execution.timeout_secs = 1;
    let result = delegate_with_options(timeout, options("timeout")).unwrap();
    assert_eq!(result.lifecycle, Lifecycle::TimedOut, "{}", result.reason);
    assert!(Path::new(result.worktree_path.as_ref().unwrap()).exists());
    let cancelled = options("pass");
    cancelled
        .cancelled
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let result = delegate_with_options(repo.request("cancelled", "tested"), cancelled).unwrap();
    assert_eq!(result.lifecycle, Lifecycle::Cancelled);
    assert!(Path::new(result.worktree_path.as_ref().unwrap()).exists());
}
