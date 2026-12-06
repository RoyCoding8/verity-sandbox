use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use verity_core::json::{escape_json_string, parse_json, JsonValue};
use verity_core::{CheckerVerdict, RelPath, TaskId, VerdictStatus, VerifierKind};
use verity_runtime::git::{
    commit_worktree_changes, create_worktree, read_ref, remove_worktree, run_git,
};
use verity_runtime::handoff::build_spec_handoff;
use verity_runtime::orchestrator::{handoff_path_for, handoff_to_json, PersistedHandoff};

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let root = std::env::temp_dir().join(format!("verity-cli-{label}-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        Self(root)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn verity(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_verity"))
        .args(args)
        .output()
        .unwrap()
}

fn git(repo: &Path, args: &[&str]) {
    let out = run_git(repo, args).unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn expect_failure(out: Output, exit_code: i32, diagnostic: &str) {
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(exit_code), "{stderr}");
    assert!(stderr.contains(diagnostic), "{stderr}");
    assert!(out.stdout.is_empty());
}

fn stdout_json(out: Output) -> JsonValue {
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    parse_json(std::str::from_utf8(&out.stdout).unwrap()).unwrap()
}

#[test]
fn cli_rejects_legacy_execution_and_exposes_shared_schema() {
    expect_failure(verity(&["spawn"]), 1, "legacy execution command retired");
    expect_failure(
        verity(&["run-readonly"]),
        1,
        "legacy execution command retired",
    );
    let capabilities = stdout_json(verity(&["capabilities"]));
    assert_eq!(
        capabilities.get("schema_version"),
        Some(&JsonValue::Number(1.0))
    );
    let schema = stdout_json(verity(&["schema"]));
    assert!(schema.get("properties").unwrap().get("mode").is_some());

    // BrokenPipe on closed stdout exits cleanly without panicking (V120).
    let mut pipe_child = Command::new(env!("CARGO_BIN_EXE_verity"))
        .arg("schema")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    drop(pipe_child.stdout.take());
    let pipe_out = pipe_child.wait_with_output().unwrap();
    let pipe_stderr = String::from_utf8_lossy(&pipe_out.stderr);
    assert!(pipe_out.status.success(), "{pipe_stderr}");
    assert!(!pipe_stderr.contains("panicked"), "{pipe_stderr}");
    expect_failure(verity(&["delegate", "{}"]), 1, "missing field");

    let temp = TempDir::new("delegate-size-cap");
    let huge_file = temp.0.join("huge.json");
    fs::write(&huge_file, vec![b' '; 4 * 1024 * 1024 + 1]).unwrap();
    expect_failure(
        verity(&["delegate", &format!("@{}", huge_file.display())]),
        1,
        "exceeds maximum size",
    );
    let mut stdin_child = Command::new(env!("CARGO_BIN_EXE_verity"))
        .args(["delegate", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let mut stdin = stdin_child.stdin.take().unwrap();
        let _ = stdin.write_all(&vec![b' '; 4 * 1024 * 1024 + 64]);
    }
    expect_failure(
        stdin_child.wait_with_output().unwrap(),
        1,
        "exceeds maximum size",
    );
}

#[test]
fn cli_log_on_clean_repo_does_not_create_verity_dir() {
    let temp = TempDir::new("clean-log");
    let log = verity(&["log", temp.0.to_str().unwrap()]);
    assert!(log.status.success());
    assert!(log.stdout.is_empty());
    assert!(!temp.0.join(".verity").exists());

    // Missing path and regular file must fail with non-zero exit (V119).
    let missing = temp.0.join("does-not-exist");
    expect_failure(
        verity(&["log", missing.to_str().unwrap()]),
        1,
        "does not exist",
    );
    let file = temp.0.join("not-a-dir");
    fs::write(&file, "x").unwrap();
    expect_failure(
        verity(&["log", file.to_str().unwrap()]),
        1,
        "not a directory",
    );
}

#[test]
fn cli_routes_review_approval_and_checkout_errors() {
    let temp = TempDir::new("approval");
    let repo = temp.0.join("repo");
    fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-b", "main"]);
    git(&repo, &["config", "user.name", "Test"]);
    git(&repo, &["config", "user.email", "test@local"]);
    fs::write(repo.join("math.rs"), "pub fn zero() -> u8 { 0 }\n").unwrap();
    let base = commit_worktree_changes(&repo, "base").unwrap();

    let task = "fixture-review";
    let task_id = TaskId::parse(task).unwrap();
    let worktree = temp.0.join("candidate");
    create_worktree(&repo, &worktree, &task_id, &base).unwrap();
    let source = "pub fn one() -> u8 { 1 }\n";
    fs::write(worktree.join("math.rs"), source).unwrap();
    let candidate = commit_worktree_changes(&worktree, "candidate").unwrap();
    remove_worktree(&repo, &worktree).unwrap();
    let verifier = VerifierKind::RustKani;
    let handoff = build_spec_handoff(
        candidate.clone(),
        &[(RelPath::parse("math.rs").unwrap(), source.into())],
        verifier,
        CheckerVerdict {
            status: VerdictStatus::Pass,
            reason: "fixture controller verdict".into(),
            checks_passed: 1,
            probes_satisfied: 0,
        },
        None,
    );
    let digest = handoff.spec_digest.to_hex();
    let path = handoff_path_for(&repo, &task_id);
    let record = PersistedHandoff {
        task_id,
        base_commit: base.clone(),
        verifier,
        handoff,
    };
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, handoff_to_json(&record)).unwrap();
    let repo_arg = repo.to_str().unwrap();

    expect_failure(verity(&["review", repo_arg]), 2, "verity review");
    expect_failure(
        verity(&["review", repo_arg, "absent"]),
        1,
        "handoff not found",
    );
    let reviewed = stdout_json(verity(&["review", repo_arg, task]));
    assert_eq!(
        reviewed.get("spec_digest").and_then(JsonValue::as_str),
        Some(digest.as_str())
    );
    assert_eq!(
        reviewed.get("candidate_commit").and_then(JsonValue::as_str),
        Some(candidate.as_str())
    );

    let merge = |branch: &str, approved: &str| verity(&["merge", repo_arg, task, branch, approved]);
    expect_failure(merge("main", "bad-digest"), 1, "invalid spec digest");
    expect_failure(
        merge("main", &"0".repeat(64)),
        1,
        "approved digest mismatch",
    );
    expect_failure(merge("missing", &digest), 1, "git ref not found");
    git(&repo, &["branch", "other-checkout"]);
    let other = temp.0.join("other");
    git(
        &repo,
        &["worktree", "add", other.to_str().unwrap(), "other-checkout"],
    );
    expect_failure(merge("other-checkout", &digest), 1, "checked out elsewhere");
    git(&repo, &["checkout", "--detach", "HEAD"]);
    expect_failure(merge("other-checkout", &digest), 1, "checked out elsewhere");
    git(&repo, &["checkout", "main"]);
    assert_eq!(read_ref(&other, "HEAD").unwrap(), Some(base.clone()));
    remove_worktree(&repo, &other).unwrap();

    let dirty = "pub fn two() -> u8 { 2 }\n";
    fs::write(repo.join("math.rs"), dirty).unwrap();
    expect_failure(merge("main", &digest), 1, "contains tracked changes");
    assert_eq!(fs::read_to_string(repo.join("math.rs")).unwrap(), dirty);
    assert_eq!(read_ref(&repo, "HEAD").unwrap(), Some(base));
    git(&repo, &["restore", "math.rs"]);

    git(&repo, &["checkout", "--detach", "HEAD"]);
    expect_failure(merge("HEAD", &digest), 1, "detached");
    git(&repo, &["checkout", "main"]);

    let merged = stdout_json(merge("HEAD", &digest));
    let commit = read_ref(&repo, "HEAD").unwrap().unwrap();
    assert_eq!(
        merged.get("commit").and_then(JsonValue::as_str),
        Some(commit.as_str())
    );
    assert_eq!(
        merged.get("already_merged").and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(fs::read_to_string(repo.join("math.rs")).unwrap(), source);

    let reply = mcp_exchange(&[call(
        1,
        "verity_merge_approved",
        &format!(
            r#"{{"repo":{},"task_id":"{task}","ref_name":"main","approved_digest":"{digest}"}}"#,
            escape_json_string(repo_arg)
        ),
    )]);
    let result = tool_text(&reply[0], false);
    let retry = parse_json(result).unwrap();
    assert_eq!(
        retry.get("already_merged").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        retry.get("commit").and_then(JsonValue::as_str),
        Some(commit.as_str())
    );
    let log = verity(&["log", repo_arg]);
    assert!(log.status.success());
    let lines = String::from_utf8(log.stdout).unwrap();
    assert_eq!(lines.lines().count(), 1);
    let event = parse_json(lines.trim()).unwrap();
    assert_eq!(
        event.get("kind").and_then(JsonValue::as_str),
        Some("merged")
    );

    // Corrupt delegation result is reported by both CLI `results` and MCP `verity_results` (V116).
    let corrupt_dir = repo.join(".git/verity-delegations/corrupt-entry");
    fs::create_dir_all(&corrupt_dir).unwrap();
    fs::write(corrupt_dir.join("result.json"), "{bad json").unwrap();
    let cli_results = verity(&["results", repo_arg]);
    assert!(cli_results.status.success());
    assert_eq!(
        parse_json(std::str::from_utf8(&cli_results.stdout).unwrap()).unwrap(),
        JsonValue::Array(vec![])
    );
    let cli_stderr = String::from_utf8_lossy(&cli_results.stderr);
    assert!(cli_stderr.contains("corrupt-entry"), "{cli_stderr}");
    let mcp_results = mcp_exchange(&[call(
        2,
        "verity_results",
        &format!(r#"{{"repo_path":{}}}"#, escape_json_string(repo_arg)),
    )]);
    let mcp_payload = parse_json(tool_text(&mcp_results[0], false)).unwrap();
    assert_eq!(
        mcp_payload
            .get("results")
            .and_then(JsonValue::as_array)
            .map(|a| a.len()),
        Some(0)
    );
    let unreadable = mcp_payload
        .get("unreadable")
        .and_then(JsonValue::as_array)
        .unwrap();
    assert_eq!(unreadable.len(), 1);
    assert_eq!(
        unreadable[0].get("task_id").and_then(JsonValue::as_str),
        Some("corrupt-entry")
    );
}

fn call(id: i32, name: &str, arguments: &str) -> String {
    format!(
        r#"{{"jsonrpc":"2.0","id":{id},"method":"tools/call","params":{{"name":"{name}","arguments":{arguments}}}}}"#
    )
}

fn mcp_exchange(requests: &[String]) -> Vec<JsonValue> {
    let mut child = Command::new(env!("CARGO_BIN_EXE_verity"))
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let mut input = child.stdin.take().unwrap();
        for request in requests {
            writeln!(input, "{request}").unwrap();
        }
    }
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .map(|line| parse_json(line).unwrap())
        .collect()
}

fn tool_text(reply: &JsonValue, is_error: bool) -> &str {
    let result = reply.get("result").unwrap();
    assert_eq!(
        result.get("isError").and_then(JsonValue::as_bool),
        Some(is_error)
    );
    result.get("content").unwrap().as_array().unwrap()[0]
        .get("text")
        .and_then(JsonValue::as_str)
        .unwrap()
}

#[test]
fn current_mcp_delegate_refuses_executable_and_checker_command_before_launch() {
    let temp = TempDir::new("mcp-delegate-reject");
    git(&temp.0, &["init", "-b", "main"]);
    fs::write(temp.0.join("index.mjs"), "export {};\n").unwrap();
    let base = commit_worktree_changes(&temp.0, "base").unwrap();
    let repo = escape_json_string(temp.0.to_str().unwrap());
    let requests = [
        ("pi_bin", r#","pi_bin":"unexpected-worker""#, ""),
        ("command", "", r#","command":["unexpected-checker"]"#),
    ]
    .map(|(field, request_extra, check_extra)| {
        let id = if field == "pi_bin" { 1 } else { 2 };
        call(id, "verity_delegate", &format!(
            r#"{{"repo_path":{repo},"task_id":"refused-{id}","goal":"verify the committed fixture",
            "execution":{{"provider":"openai","model":"fixture","max_tool_calls":1,"timeout_secs":5}},
            "mode":{{"kind":"tested","base_ref":"HEAD","write_scope":["index.mjs"],"forbidden":[],
            "acceptance":"fixed Node check","checks":[{{"id":"check","language":"javascript","adapter":"node",
            "project_dir":".","targets":["index.mjs"]{check_extra}}}]}}{request_extra}}}"#
        ))
        .replace('\n', "")
    });
    let replies = mcp_exchange(&requests);
    assert_eq!(replies.len(), 2);
    for (id, field) in [(1.0, "pi_bin"), (2.0, "command")] {
        let reply = replies
            .iter()
            .find(|reply| reply.get("id") == Some(&JsonValue::Number(id)))
            .unwrap();
        let message = tool_text(reply, true);
        assert!(
            message.contains(&format!("unknown field `{field}`")),
            "{message}"
        );
    }
    assert!(!temp.0.join(".git/verity-delegations").exists());
    assert!(!temp.0.join(".verity/worktrees").exists());
    assert_eq!(read_ref(&temp.0, "HEAD").unwrap(), Some(base));
}

#[test]
fn mcp_stdio_routes_protocol_and_tool_errors_and_continues_after_invalid_input() {
    let temp = TempDir::new("mcp");
    let repo = escape_json_string(temp.0.to_str().unwrap());
    let requests = [
        r#"{"jsonrpc":"2.0","method":"initialize","id":"init"}"#.into(),
        r#"{"jsonrpc":"2.0","method":"notifications/cancelled"}"#.into(),
        "{".into(),
        r#"{"jsonrpc":"1.0","method":"ping","id":1}"#.into(),
        r#"{"jsonrpc":"2.0","method":"ping","id":null}"#.into(),
        r#"{"jsonrpc":"2.0","method":"ping","id":9007199254740993}"#.into(),
        r#"{"jsonrpc":"2.0","method":"tools/call","params":{"name":"verity_delegate","arguments":{}},"id":null}"#.into(),
        r#"{"jsonrpc":"2.0","method":"other","id":2}"#.into(),
        call(3, "verity_run_readonly", "[]"),
        call(
            4,
            "verity_run_readonly",
            r#"{"goal":"summarize","pi_bin":"other-pi"}"#,
        ),
        call(5, "verity_spawn_write", r#"{"goal":"verify","pi_args":[]}"#),
        call(
            6,
            "verity_spawn_write",
            &format!(
                r#"{{"repo":{repo},"task_id":"fixture","write_scope":["src"],"verifier":"kani","goal":"verify","base_ref":null}}"#
            ),
        ),
        call(
            7,
            "verity_merge_approved",
            &format!(
                r#"{{"repo":{repo},"task_id":"absent","target_ref":"main","approved_digest":"{}"}}"#,
                "0".repeat(64)
            ),
        ),
        r#"{"jsonrpc":"2.0","method":"tools/list","id":8}"#.into(),
        r#"{"jsonrpc":"2.0","method":"ping","id":"check"}"#.into(),
    ];
    let replies = mcp_exchange(&requests);
    assert_eq!(replies.len(), requests.len() - 1);
    assert_eq!(
        replies[0].get("id").and_then(JsonValue::as_str),
        Some("init")
    );
    assert_eq!(
        replies[0]
            .get("result")
            .unwrap()
            .get("serverInfo")
            .unwrap()
            .get("version")
            .and_then(JsonValue::as_str),
        Some(env!("CARGO_PKG_VERSION"))
    );
    assert!(replies[0]
        .get("result")
        .unwrap()
        .get("capabilities")
        .unwrap()
        .get("tools")
        .is_some());
    for (reply, expected) in replies[1..8]
        .iter()
        .zip([-32700, -32600, -32600, -32600, -32600, -32601, -32602])
    {
        assert_eq!(
            reply.get("error").unwrap().get("code"),
            Some(&JsonValue::Number(f64::from(expected)))
        );
    }
    assert_eq!(replies[5].get("id"), Some(&JsonValue::Null));
    for (reply, expected) in replies[8..12].iter().zip([
        "legacy execution tool retired",
        "legacy execution tool retired",
        "legacy execution tool retired",
        "handoff not found",
    ]) {
        let message = tool_text(reply, true);
        assert!(message.contains(expected), "{message}");
    }
    let tools = replies[12]
        .get("result")
        .unwrap()
        .get("tools")
        .unwrap()
        .as_array()
        .unwrap();
    let names: Vec<_> = tools
        .iter()
        .map(|tool| tool.get("name").unwrap().as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "verity_delegate",
            "verity_results",
            "verity_review",
            "verity_cleanup",
            "verity_cancel",
            "verity_capabilities",
            "verity_merge_approved"
        ]
    );
    let merge_schema = tools[6].get("inputSchema").unwrap();
    assert_eq!(
        merge_schema.get("additionalProperties"),
        Some(&JsonValue::Bool(false))
    );
    assert_eq!(
        replies[13].get("id").and_then(JsonValue::as_str),
        Some("check")
    );
    assert!(replies[13].get("result").is_some());
}

#[cfg(unix)]
#[test]
fn cli_and_mcp_delegate_return_error_status_with_full_receipt_on_non_completed_lifecycles() {
    use std::os::unix::fs::PermissionsExt;

    let temp = TempDir::new("delegate-exit-contract");
    let repo = temp.0.join("repo");
    fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-b", "main"]);
    git(&repo, &["config", "user.name", "Test"]);
    git(&repo, &["config", "user.email", "test@local"]);
    fs::write(repo.join("README.md"), "fixture\n").unwrap();
    commit_worktree_changes(&repo, "base").unwrap();

    let pi_script = temp.0.join("fake-pi.sh");
    fs::write(
        &pi_script,
        r#"#!/bin/sh
read -r m
printf '%s\n' '{"type":"response","id":"verity-model","success":true}'
read -r s
printf '%s\n' '{"type":"response","id":"verity-state","success":true,"data":{"model":{"provider":"openai","id":"gpt-5"}}}'
read -r p
case "$p" in
  *MODE_PASS*)
    printf '%s\n' '{"type":"agent_settled","summary":"audit ok"}'
    ;;
  *MODE_FAIL*)
    printf '%s\n' '{"type":"message_end","message":{"role":"assistant","stopReason":"error","errorMessage":"simulated worker failure"}}'
    printf '%s\n' '{"type":"agent_end","willRetry":false}'
    printf '%s\n' '{"type":"agent_settled"}'
    ;;
  *MODE_TIMEOUT*)
    sleep 5
    ;;
esac
"#,
    )
    .unwrap();
    fs::set_permissions(&pi_script, fs::Permissions::from_mode(0o755)).unwrap();

    let repo_json = escape_json_string(repo.to_str().unwrap());
    let make_req = |task_id: &str, goal: &str, timeout_secs: u64| {
        format!(
            r#"{{"repo_path":{repo_json},"task_id":"{task_id}","goal":"{goal}","execution":{{"provider":"openai","model":"gpt-5","max_tool_calls":2,"timeout_secs":{timeout_secs}}},"mode":{{"kind":"audit"}}}}"#
        )
    };

    for (label, goal, timeout_secs, expected_lifecycle, expect_ok) in [
        ("pass", "MODE_PASS", 5, "completed", true),
        ("fail", "MODE_FAIL", 5, "failed", false),
        ("timeout", "MODE_TIMEOUT", 1, "timed_out", false),
    ] {
        // CLI boundary
        let cli_req = make_req(&format!("cli-{label}"), goal, timeout_secs);
        let out = Command::new(env!("CARGO_BIN_EXE_verity"))
            .args(["delegate", &cli_req])
            .env("VERITY_PI_BIN", &pi_script)
            .env("OPENAI_API_KEY", "test-key")
            .output()
            .unwrap();
        assert_eq!(
            out.status.success(),
            expect_ok,
            "cli {label}: {:?}",
            out.status
        );
        let receipt = parse_json(std::str::from_utf8(&out.stdout).unwrap()).unwrap();
        assert_eq!(
            receipt.get("task_id").and_then(JsonValue::as_str),
            Some(format!("cli-{label}").as_str())
        );
        assert_eq!(
            receipt.get("lifecycle").and_then(JsonValue::as_str),
            Some(expected_lifecycle)
        );

        // MCP boundary (keep stdin open until response arrives so EOF does not cancel the delegate)
        let mcp_req = make_req(&format!("mcp-{label}"), goal, timeout_secs);
        let mut child = Command::new(env!("CARGO_BIN_EXE_verity"))
            .arg("mcp")
            .env("VERITY_PI_BIN", &pi_script)
            .env("OPENAI_API_KEY", "test-key")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let mut stdout = std::io::BufReader::new(child.stdout.take().unwrap());
        writeln!(stdin, "{}", call(1, "verity_delegate", &mcp_req)).unwrap();
        stdin.flush().unwrap();
        let mut line = String::new();
        std::io::BufRead::read_line(&mut stdout, &mut line).unwrap();
        drop(stdin);
        let status = child.wait().unwrap();
        assert!(status.success());
        let reply = parse_json(line.trim()).unwrap();
        let text = tool_text(&reply, !expect_ok);
        let mcp_receipt = parse_json(text).unwrap();
        assert_eq!(
            mcp_receipt.get("task_id").and_then(JsonValue::as_str),
            Some(format!("mcp-{label}").as_str())
        );
        assert_eq!(
            mcp_receipt.get("lifecycle").and_then(JsonValue::as_str),
            Some(expected_lifecycle)
        );
    }

    // Cancelled lifecycle via MCP notifications/cancelled also returns isError: true with receipt.
    let cancel_req = make_req("mcp-cancel", "MODE_TIMEOUT", 10);
    let mut child = Command::new(env!("CARGO_BIN_EXE_verity"))
        .arg("mcp")
        .env("VERITY_PI_BIN", &pi_script)
        .env("OPENAI_API_KEY", "test-key")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = std::io::BufReader::new(child.stdout.take().unwrap());
    writeln!(stdin, "{}", call(42, "verity_delegate", &cancel_req)).unwrap();
    stdin.flush().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(200));
    writeln!(
        stdin,
        r#"{{"jsonrpc":"2.0","method":"notifications/cancelled","params":{{"requestId":42}}}}"#
    )
    .unwrap();
    stdin.flush().unwrap();
    let mut cancel_line = String::new();
    std::io::BufRead::read_line(&mut stdout, &mut cancel_line).unwrap();
    drop(stdin);
    assert!(child.wait().unwrap().success());
    let cancel_reply = parse_json(cancel_line.trim()).unwrap();
    let cancel_text = tool_text(&cancel_reply, true);
    let cancel_receipt = parse_json(cancel_text).unwrap();
    assert_eq!(
        cancel_receipt.get("lifecycle").and_then(JsonValue::as_str),
        Some("cancelled")
    );
}
