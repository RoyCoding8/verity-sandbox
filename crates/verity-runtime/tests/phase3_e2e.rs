use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::time::Duration;
use verity_core::delegation::Execution;
use verity_core::{CheckerVerdict, CommitOid, RelPath, TaskId, VerdictStatus, VerifierKind};
use verity_runtime::git::{
    commit_tree, commit_worktree_changes, create_worktree, read_ref, remove_worktree, run_git,
    update_ref_cas,
};
use verity_runtime::handoff::{build_spec_handoff, extract_spec_only, RunLog};
use verity_runtime::orchestrator::{
    approve_and_merge, handoff_path_for, handoff_to_json, worktree_path_for, MergeResult,
    OrchestratorError, PersistedHandoff,
};
use verity_runtime::pi_rpc::{run_selected_pi_prompt, PiRpcConfig, PiRpcError};

fn temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("verity_p3_{}_{}", label, std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn init_git_repo(dir: &Path) {
    assert!(Command::new("git")
        .current_dir(dir)
        .args(["init", "-b", "main"])
        .status()
        .unwrap()
        .success());
    assert!(Command::new("git")
        .current_dir(dir)
        .args(["config", "user.name", "Test"])
        .status()
        .unwrap()
        .success());
    assert!(Command::new("git")
        .current_dir(dir)
        .args(["config", "user.email", "test@local"])
        .status()
        .unwrap()
        .success());
    fs::create_dir_all(dir.join("src")).unwrap();
    fs::write(dir.join("src/lib.rs"), "pub fn base() -> u32 { 0 }\n").unwrap();
    fs::write(dir.join("Cargo.toml"), "[package]\nname = \"demo\"\n").unwrap();
    assert!(Command::new("git")
        .current_dir(dir)
        .args(["add", "-A"])
        .status()
        .unwrap()
        .success());
    assert!(Command::new("git")
        .current_dir(dir)
        .args(["commit", "-m", "initial"])
        .status()
        .unwrap()
        .success());
}

#[test]
fn pi_rpc_handles_jsonl_stream_and_enforces_tool_budget_and_timeout() {
    let dir = temp_dir("pi_rpc");
    let execution = Execution {
        provider: "openai".into(),
        model: "gpt-5".into(),
        thinking: None,
        timeout_secs: 5,
        max_tool_calls: 5,
    };
    let cancelled = AtomicBool::new(false);
    let handshake = r#"read -r m
printf '{"type":"response","id":"verity-model","success":true}\n'
read -r s
printf '{"type":"response","id":"verity-state","success":true,"data":{"model":{"provider":"openai","id":"gpt-5"}}}\n'"#;

    // 1. Happy path mock Pi RPC responder.
    let ok_cfg = PiRpcConfig {
        program: "sh".to_string(),
        args: vec![
            "-c".to_string(),
            format!(
                r#"{handshake}
read line
printf '{{"type":"message_update","delta":"Found 2 invariants."}}\n'
printf '{{"type":"tool_call","name":"read"}}\n'
printf '{{"type":"agent_settled"}}\n'"#
            ),
        ],
        cwd: dir.clone(),
        timeout: Duration::from_secs(5),
        max_tool_calls: 5,
    };
    let res = run_selected_pi_prompt(
        &ok_cfg,
        &execution,
        &[],
        "inspect src/",
        &cancelled,
        &dir.join("ok"),
    )
    .unwrap();
    assert!(res.settled);
    assert_eq!(res.tool_calls, 1);
    assert_eq!(res.final_text, "Found 2 invariants.");

    // 2. Tool call cap enforcement kills runaway worker.
    let cap_cfg = PiRpcConfig {
        program: "sh".to_string(),
        args: vec![
            "-c".to_string(),
            format!(
                r#"{handshake}
read line
printf '{{"type":"tool_call","name":"read"}}\n'
printf '{{"type":"tool_call","name":"read"}}\n'
printf '{{"type":"tool_call","name":"read"}}\n'"#
            ),
        ],
        cwd: dir.clone(),
        timeout: Duration::from_secs(5),
        max_tool_calls: 2,
    };
    let err = run_selected_pi_prompt(
        &cap_cfg,
        &execution,
        &[],
        "loop",
        &cancelled,
        &dir.join("cap"),
    )
    .unwrap_err();
    assert_eq!(
        err,
        PiRpcError::ToolCallBudgetExceeded { used: 3, limit: 2 }
    );

    // 3. Hard wall-clock timeout kills hung worker.
    let timeout_cfg = PiRpcConfig {
        program: "sh".to_string(),
        args: vec![
            "-c".to_string(),
            format!("{handshake}\nread line; sleep 10"),
        ],
        cwd: dir.clone(),
        timeout: Duration::from_millis(200),
        max_tool_calls: 5,
    };
    assert_eq!(
        run_selected_pi_prompt(
            &timeout_cfg,
            &execution,
            &[],
            "hang",
            &cancelled,
            &dir.join("timeout"),
        )
        .unwrap_err(),
        PiRpcError::Timeout
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn spec_only_handoff_preserves_contract_and_records_candidate_digest() {
    let dir = temp_dir("handoff");
    let src = r#"
pub fn safe_sub(a: u32, b: u32) -> u32 {
    let secret_internal_body = a.saturating_sub(b);
    secret_internal_body
}
#[kani::proof]
fn verify_safe_sub() {
    let a: u32 = kani::any();
    let b: u32 = kani::any();
    let r = safe_sub(a, b);
    assert!(r <= a);
    kani::cover!(a > b, "positive_diff");
}
"#;
    let files = vec![(RelPath::parse("src/math.rs").unwrap(), src.to_string())];
    let spec = extract_spec_only(VerifierKind::RustKani, &files);
    assert!(spec.contains("pub fn safe_sub"));
    assert!(spec.contains("assert!(r <= a);"));
    assert!(spec.contains("kani::cover!(a > b"));
    // Implementation body line must NOT leak into the main agent's spec view.
    assert!(!spec.contains("secret_internal_body"));

    let oid_b = CommitOid::parse(&"b".repeat(40)).unwrap();

    let handoff = build_spec_handoff(
        oid_b,
        &files,
        VerifierKind::RustKani,
        CheckerVerdict {
            status: VerdictStatus::Pass,
            reason: "ok".to_string(),
            checks_passed: 2,
            probes_satisfied: 1,
        },
        Some("safe_sub never exceeds its first argument.".to_string()),
    );
    let digest = handoff.spec_digest;

    assert_eq!(handoff.extracted_spec, spec);
    assert_eq!(handoff.candidate_commit.as_str(), "b".repeat(40));

    let log = RunLog::open(&dir).unwrap();
    log.append_event("math-1", "merged", &digest.to_hex())
        .unwrap();
    let lines = log.read_lines().unwrap();
    let [line] = lines.as_slice() else {
        panic!("expected one run-log entry: {lines:?}");
    };
    let event = verity_core::json::parse_json(line).unwrap();
    assert_eq!(
        event
            .get("kind")
            .and_then(verity_core::json::JsonValue::as_str),
        Some("merged")
    );
    assert_eq!(
        event
            .get("detail")
            .and_then(verity_core::json::JsonValue::as_str),
        Some(digest.to_hex().as_str())
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn approval_rejects_changed_candidate_and_advances_clean_checkout_once() {
    let repo = temp_dir("approve");
    init_git_repo(&repo);
    let task_id = TaskId::parse("approve").unwrap();
    let base_oid = read_ref(&repo, "HEAD").unwrap().unwrap();
    let worktree = worktree_path_for(&repo, &task_id);
    create_worktree(&repo, &worktree, &task_id, &base_oid).unwrap();
    let source = "pub fn safe_add(a: u32, b: u32) -> u32 { a.saturating_add(b) }\n";
    fs::write(worktree.join("src/math.rs"), source).unwrap();
    let candidate = commit_worktree_changes(&worktree, "verified candidate").unwrap();
    remove_worktree(&repo, &worktree).unwrap();
    let verifier = VerifierKind::RustKani;
    let handoff = build_spec_handoff(
        candidate,
        &[(RelPath::parse("src/math.rs").unwrap(), source.to_string())],
        verifier,
        CheckerVerdict {
            status: VerdictStatus::Pass,
            reason: "simulated controller verdict".to_string(),
            checks_passed: 1,
            probes_satisfied: 0,
        },
        None,
    );
    let digest_hex = handoff.spec_digest.to_hex();
    let mut verified = PersistedHandoff {
        task_id: task_id.clone(),
        base_commit: base_oid.clone(),
        verifier,
        handoff,
    };
    let handoff_path = handoff_path_for(&repo, &task_id);
    fs::create_dir_all(handoff_path.parent().unwrap()).unwrap();
    let verified_json = handoff_to_json(&verified);
    verified.handoff.candidate_commit = base_oid.clone();
    fs::write(&handoff_path, handoff_to_json(&verified)).unwrap();
    assert!(matches!(
        approve_and_merge(&repo, &task_id, "refs/heads/main", &digest_hex),
        Err(OrchestratorError::CorruptHandoff(ref msg)) if msg.contains("spec_digest integrity check failed")
    ));
    assert_eq!(
        read_ref(&repo, "refs/heads/main").unwrap().as_ref(),
        Some(&base_oid)
    );

    fs::write(&handoff_path, verified_json).unwrap();
    let base_tree = read_ref(&repo, "HEAD^{tree}").unwrap().unwrap();
    let advanced = commit_tree(&repo, &base_tree, &[&base_oid], "advanced target").unwrap();
    update_ref_cas(&repo, "refs/heads/advanced", &advanced, None).unwrap();
    assert!(matches!(
        approve_and_merge(&repo, &task_id, "advanced", &digest_hex),
        Err(OrchestratorError::TargetMoved)
    ));
    assert_eq!(
        read_ref(&repo, "refs/heads/advanced").unwrap(),
        Some(advanced)
    );
    let MergeResult::Merged {
        commit,
        already_merged: false,
    } = approve_and_merge(&repo, &task_id, "refs/heads/main", &digest_hex).unwrap()
    else {
        panic!("expected clean merge");
    };
    let show = run_git(&repo, &["show", "refs/heads/main:src/math.rs"]).unwrap();
    assert!(show.status.success());
    assert!(String::from_utf8_lossy(&show.stdout).contains("pub fn safe_add"));
    assert_eq!(
        fs::read_to_string(repo.join("src/math.rs"))
            .unwrap()
            .lines()
            .next()
            .unwrap(),
        source.trim_end()
    );
    assert_eq!(
        approve_and_merge(&repo, &task_id, "refs/heads/main", &digest_hex).unwrap(),
        MergeResult::Merged {
            commit,
            already_merged: true
        }
    );

    let _ = fs::remove_dir_all(&repo);
}

#[test]
fn approve_and_merge_rejects_tampered_verdict_and_hygiene_on_disk() {
    let repo = temp_dir("tamper_handoff");
    init_git_repo(&repo);
    let base_oid = read_ref(&repo, "refs/heads/main").unwrap().unwrap();

    // 1. Write a handoff with VerdictStatus::Counterexample, tamper on disk to flip status -> "pass".
    let task_id = TaskId::parse("tampered-verdict").unwrap();
    let worktree = worktree_path_for(&repo, &task_id);
    create_worktree(&repo, &worktree, &task_id, &base_oid).unwrap();
    let source = "pub fn safe_add(a: u32, b: u32) -> u32 { a.saturating_add(b) }\n";
    fs::write(worktree.join("src/math.rs"), source).unwrap();
    let candidate = commit_worktree_changes(&worktree, "candidate with counterexample").unwrap();
    remove_worktree(&repo, &worktree).unwrap();

    let handoff = build_spec_handoff(
        candidate.clone(),
        &[(RelPath::parse("src/math.rs").unwrap(), source.to_string())],
        VerifierKind::RustKani,
        CheckerVerdict {
            status: VerdictStatus::Counterexample,
            reason: "assertion failed".to_string(),
            checks_passed: 0,
            probes_satisfied: 0,
        },
        None,
    );
    let digest_hex = handoff.spec_digest.to_hex();
    let persisted = PersistedHandoff {
        task_id: task_id.clone(),
        base_commit: base_oid.clone(),
        verifier: VerifierKind::RustKani,
        handoff,
    };
    let handoff_path = handoff_path_for(&repo, &task_id);
    fs::create_dir_all(handoff_path.parent().unwrap()).unwrap();
    let raw_json = handoff_to_json(&persisted);
    let tampered_json = raw_json.replacen(r#""status":"counterexample""#, r#""status":"pass""#, 1);
    assert_ne!(raw_json, tampered_json);
    fs::write(&handoff_path, tampered_json).unwrap();

    let err = approve_and_merge(&repo, &task_id, "refs/heads/main", &digest_hex).unwrap_err();
    assert!(
        matches!(err, OrchestratorError::CorruptHandoff(ref msg) if msg.contains("spec_digest integrity check failed")),
        "expected CorruptHandoff integrity error, got: {err:?}"
    );
    assert_eq!(
        read_ref(&repo, "refs/heads/main").unwrap().as_ref(),
        Some(&base_oid)
    );

    // 2. Write a handoff with a hygiene violation, tamper on disk to clear violations & set clean=true.
    let hygiene_task = TaskId::parse("tampered-hygiene").unwrap();
    let dirty_source = "pub fn cheat(x: u32) -> u32 { kani::assume(false); x }\n";
    let dirty_handoff = build_spec_handoff(
        candidate,
        &[(
            RelPath::parse("src/cheat.rs").unwrap(),
            dirty_source.to_string(),
        )],
        VerifierKind::RustKani,
        CheckerVerdict {
            status: VerdictStatus::Pass,
            reason: "passed".to_string(),
            checks_passed: 1,
            probes_satisfied: 0,
        },
        None,
    );
    assert!(!dirty_handoff.hygiene.is_clean());
    let dirty_digest = dirty_handoff.spec_digest.to_hex();
    let dirty_persisted = PersistedHandoff {
        task_id: hygiene_task.clone(),
        base_commit: base_oid.clone(),
        verifier: VerifierKind::RustKani,
        handoff: dirty_handoff,
    };
    let dirty_path = handoff_path_for(&repo, &hygiene_task);
    let dirty_json = handoff_to_json(&dirty_persisted);
    let start = dirty_json.find(r#""hygiene":{"clean":false,"#).unwrap();
    let end = dirty_json[start..].find(r#","verdict":"#).unwrap() + start;
    let tampered_hygiene = format!(
        "{}{}{}",
        &dirty_json[..start],
        r#""hygiene":{"clean":true,"violations":[]}"#,
        &dirty_json[end..]
    );
    fs::write(&dirty_path, tampered_hygiene).unwrap();

    let err =
        approve_and_merge(&repo, &hygiene_task, "refs/heads/main", &dirty_digest).unwrap_err();
    assert!(
        matches!(err, OrchestratorError::CorruptHandoff(ref msg) if msg.contains("spec_digest integrity check failed")),
        "expected CorruptHandoff integrity error, got: {err:?}"
    );
    assert_eq!(
        read_ref(&repo, "refs/heads/main").unwrap().as_ref(),
        Some(&base_oid)
    );

    let _ = fs::remove_dir_all(&repo);
}
