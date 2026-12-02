# Verity architecture and reference

Verity pairs a Rust domain core, a native process and Git runtime, a CLI and local MCP server, and a Tauri v2 desktop app. The runtime owns delegation policy across all entry points.

## System architecture

```mermaid
flowchart LR
    UI["Desktop UI<br/>React 19 + Material Design 3"] -->|Tauri v2 IPC| Shell["Tauri v2 Shell<br/>desktop/src-tauri"]
    Shell -->|JSONL over stdio| Pi["Pi Agent RPC<br/>Sessions, skills, bash, UI extensions"]
    Shell -->|Per-turn checkpoints| Shadow["Shadow-Git Snapshots<br/>Targeted revert and redo"]
    Shell -->|Subagent lifecycle| Runtime["Verity Runtime<br/>crates/verity-runtime"]
    CLI["Verity CLI and MCP<br/>crates/verity-cli"] --> Runtime
    Runtime --> Worktree["Native Pi worker<br/>Automatic writable worktree"]
    Runtime --> Gate["Exact candidate checkout<br/>Tests or formal contract checks"]
    Gate --> Result["Mode-specific result<br/>Candidate, verdict, and evidence"]
    Runtime --> Audit["Audit worker<br/>Read tools, no worktree"]
    Core["Pure Domain Core<br/>crates/verity-core"] -.-> Runtime
    Core -.-> Shell
```

### Feature highlights

| Area | Capabilities |
| :--- | :--- |
| Multi-project desktop | Stores workspaces in `~/.verity/projects.json` (or `$VERITY_HOME/projects.json`), opens repositories through the native folder picker (`tauri-plugin-dialog`), and isolates Pi sessions and archive state (`session-meta.json`) per project. |
| Pi RPC and providers | Supports slash commands, skills, prompt templates, `!` and `!!` bash execution, session settings and stats, and extension dialogs, toasts, and widgets. Provider settings live in `providers.json`, which Verity writes with owner-only permissions on Unix. |
| Turn revert and checkpoints | Captures shadow Git snapshots in `~/.verity/snapshots/` for conditional file restore on turn revert and file-only redo. |
| Subagents and results | Offers audit, tested, formal, and unchecked modes. Creates writable worktrees, guards dedicated editing tools, checks committed candidates, and reports evidence without automatic integration. |

## Workspace layout

Verity separates its pure zero-IO domain core (`crates/verity-core`) from its effectful limbs (`crates/verity-runtime`, `crates/verity-cli`, `desktop/src-tauri`, and `desktop/ui`).

| Path | Contents |
| :--- | :--- |
| [`crates/verity-core`](crates/verity-core) | Pure zero-IO Rust domain core: `url.rs` (provider/external URL validation), `sha256.rs`, `kani_discover.rs`, `kani_export.rs`, `hygiene/{mod,rust,lean,verus,tla}.rs`, `check_policy.rs`, `pi_wire.rs`, `json.rs`, `mcp.rs`, `attachments.rs`, `extension_ui_core.rs`, `types.rs`, `git_parse.rs`, `verdict.rs`, and co-located Verus proof submodules (`scope/proof.rs`, `session/proof.rs`, `delegation/proof.rs`, `handoff/proof.rs`, `restore_policy/proof.rs`) plus `delegation/schema.rs`. |
| [`crates/verity-runtime`](crates/verity-runtime) | Native runtime limb: `delegation/{mod,locks,storage,run}.rs` (worker lifecycle, ownership locks, durable results, explicit cleanup), `checks/{mod,baseline,test_runners,formal}.rs` (baseline freezing, test runners, formal adapters), `git.rs` and `git/approval_trace.rs`, `orchestrator.rs`, `handoff.rs`, `pi_rpc.rs`, `process.rs`, and `verifiers.rs`. |
| [`crates/verity-cli`](crates/verity-cli) | Headless delegation, result inspection, cleanup, and historical formal approval commands (`src/main.rs`), plus the local STDIO JSON-RPC 2.0 MCP server (`src/mcp/{mod,protocol}.rs`). |
| [`desktop/src-tauri`](desktop/src-tauri) | Tauri v2 Rust backend limb: `pi_ipc/{mod,parsers,workspace_stream}.rs`, `pi_session/{mod,protocol}.rs`, `snapshots/{mod,git,journal,checkpoints}.rs`, `projects/{mod,registry,scanner}.rs`, `providers/{mod,store,model_scan}.rs`, `verity_bridge.rs`, `extension_ui.rs`, `attachments.rs`, and `fs_util.rs`. |
| [`desktop/ui`](desktop/ui) | Material Design 3 React 19 frontend limb: `src/state/piStore.ts`, `src/state/piReducer.ts`, `src/hooks/useDelegationWorkspace.ts`, `src/lib/piEventParser.ts`, UI components, and verification suites in `src/verify/`. |
| [`formal/`](formal) | 19 Kani proof harnesses for `verity-core` (`formal/src/`) and TLA+ models plus trace replay scripts for approval, delegation cleanup, desktop checkpoint restore, and desktop session protocol (`formal/tla/`). |

## Write task lifecycle and merge approval

A request selects its provider, model, thinking setting, budgets, and one of four modes. Audit has no worktree and exposes only read, grep, find, and ls. Every writable mode supplies a base ref, write scope, and forbidden paths.

1. Verity freezes the request and required check artifacts before launching a worker. Tested mode declares its runners and targets. Formal mode supplies an authoritative contract, statements, assumptions, and bounds. Unchecked mode requires an exception reason.
2. For a writable mode, the runtime creates the worktree and tells both agents its path. The worker starts natively with the selected model and a trusted tool-policy extension. Neither agent needs to create another worktree.
3. The worker edits and commits inside that worktree. Verity stops the worker, checks submission cleanliness and committed diff scope, and pins the candidate commit.
4. Tested and formal modes run their required checks in a fresh checkout of the candidate. A missing checker, empty suite, skipped required check, changed contract, or invalid report cannot pass. Results identify the exact commit and request digest.
5. The runtime persists the outcome and diagnostics. Worker worktrees remain available after success or failure. Cleanup is explicit and refuses active or changed work. A retry uses a new task ID. No mode merges automatically.

### Tool restrictions and checked Git diff scope

Audit disables write and edit everywhere. Tested, formal, and unchecked workers use stock Pi editing tools with guarded filesystem operations. Paths must resolve inside the assigned worktree. Traversal, links, hardlinks, ambiguous platform paths, and Git or controller metadata are rejected. The initial prompt also instructs workers to use and commit only in the assigned worktree.

These restrictions apply to dedicated tools. Shell commands remain cooperative and can access the host filesystem. Native worker and checker processes have no OS sandbox, and worktree separation is not a security boundary against hostile commands.

The committed candidate diff is checked independently with the existing Git scope policy. Forbidden paths override allowed scope. Tests and formal checks operate on a fresh candidate checkout rather than mutable worker files. Required baseline test artifacts and runner configuration cannot be weakened to obtain a pass.

New mode-specific results remain separate from historical formal handoffs. Historical approval still requires the approved spec digest, passing formal evidence, clean hygiene, and a valid target branch state.

### Branch integration and expected-OID updates

When approving a handoff for `target_ref`, Verity first checks whether `candidate_commit` is already an ancestor of `target_ref`. If it is, approval succeeds as `already_merged: true` without creating a new merge commit. Otherwise `target_ref` must still point to `base_commit`; if the branch moved elsewhere, Verity rejects the merge and you must rerun the task against the new base.

After `git merge-tree --write-tree` and `git commit-tree` produce the merge commit, Verity inspects `git for-each-ref --format=%(worktreepath)` on `refs/heads/<target_ref>` and branches on whether a worktree has it checked out:

- **Branch with no checkout.** Verity updates the branch atomically with an expected-OID compare-and-swap via `git update-ref --no-deref -- <branch> <merged> <expected>`.
- **Checked-out branch.** Verity assumes the active checkout stays stable on that branch. It checks that `HEAD` symbolically points to `<branch>` at `<expected>`, requires `git status --porcelain --untracked-files=no` to be empty, and runs `git merge --ff-only --no-autostash --no-overwrite-ignore`. Serialize approval with any Git command that switches branches or modifies tracked files in the active checkout.

### Desktop turn checkpoints, conditional restore, and file-only redo

The desktop app stores per-project state under `~/.verity/` (or `$VERITY_HOME` if set), including `projects.json`, `session-meta.json`, `providers.json`, and shadow Git repositories under `snapshots/<project-hash>/`:

- **Conditional file restore on turn revert.** Reverting a chat turn rewinds the Pi session to that turn (forking on the resolved entry ID, or falling back to a new session at turn 0 when no fork entries exist). When code revert is requested, Verity checks `checkpoints.json` for a snapshot matching the active session lineage and target turn. If a matching checkpoint exists, Verity saves a pre-revert `redo_tree_oid`, runs preflight collision checks against symlinks, `.git`, ignored files, and non-empty directories, and updates only the files that differ from the checkpoint tree (preserving mtimes on untouched files). If no matching checkpoint exists, only the chat turn rewinds.
- **File-only redo.** Redo restores only the files from the most recent code revert recorded in `last_redo`. It does not restore or advance the chat turn. Redo requires the active Pi session to match the session that performed the revert (when recorded), checks that no affected path or its ancestors or descendants changed after the revert, and clears `last_redo` only after the file restore succeeds.

## CLI and MCP usage

Build the `verity` CLI binary from the repository root:

```sh
cargo build --release -p verity-cli
```

Cargo writes `./target/release/verity` without adding it to your `PATH`. Run `./target/release/verity` directly, or install it onto your `PATH` with `cargo install --path crates/verity-cli`.

The desktop app locates `verity` beside its own executable or on `PATH`. Set `VERITY_MCP_BIN` to an absolute executable path to override discovery.

### CLI subcommands

- `verity delegate <request-json|@request-file|->` runs one explicitly configured delegation. Use `@request-file` or standard input to avoid shell quoting limits.
- `verity results <repo>` lists persisted mode-specific results.
- `verity review <repo> <task-id>` reads a delegation result or historical formal handoff.
- `verity cancel <repo> <task-id>` requests cancellation. The running controller stops its worker or checker process tree and preserves the result and worker worktree.
- `verity cleanup <repo> <task-id> <expected-candidate>` removes a matching clean, inactive worker worktree and candidate ref. Evidence and a cleanup record remain available.
- `verity capabilities` lists supported adapters and their limits. `verity schema` prints the delegation request schema.
- `verity merge <repo> <task-id> <target-ref> <approved-digest>` applies the historical formal approval gate. New delegation results do not authorize this command.
- `verity log <repo>` reads the historical run log. `verity mcp` starts the local STDIO MCP server.

A delegation request names `repo_path`, `task_id`, `goal`, `execution`, and a tagged `mode`. Execution contains the provider, model, thinking setting, timeout, and tool-call budget. Retries use a new task ID and may identify the previous task in `retry_of`.

An audit request has this shape:

```json
{
  "repo_path": "/path/to/repo",
  "task_id": "audit-validation",
  "goal": "Summarize request validation without changing files.",
  "execution": {
    "provider": "your-configured-provider",
    "model": "your-configured-model",
    "thinking": "off",
    "timeout_secs": 120,
    "max_tool_calls": 20
  },
  "mode": { "kind": "audit" }
}
```

Save the request as `request.json` and run `verity delegate @request.json`. The runtime confirms the selected worker model before prompting. An unavailable selection fails instead of substituting another model.

Writable modes additionally require `base_ref`, `write_scope`, and `forbidden`. Tested mode requires `acceptance` and explicit `checks`. Each check names its language, adapter, project directory, targets, and any additional protected baseline paths. Mixed-language repositories supply multiple check entries. Formal mode requires a fixed contract with named obligations and authoritative artifacts. Unchecked mode requires a nonempty `exception_reason`.

### MCP tools

`verity mcp` reads newline-delimited JSON-RPC 2.0 requests on standard input. It exposes `verity_delegate`, `verity_results`, `verity_review`, `verity_cancel`, `verity_cleanup`, `verity_capabilities`, and `verity_merge_approved`. Use `tools/list` for their schemas. Delegation uses the same request shape as the CLI and cannot supply arbitrary worker executables or checker commands.

The desktop Pi extension exposes `verity_delegate`, `verity_list_results`, `verity_cancel`, and `verity_cleanup`. It takes the selected provider, model, and thinking setting from the main Pi session and passes them to the same runtime controller.

## Test and formal adapters

Tested checks support Node's test runner for JavaScript, Vitest for JavaScript and TypeScript, Python unittest and pytest, and Cargo's standard Rust unit and integration tests. The request explicitly selects each runner. The runtime does not guess a repository's language or execute arbitrary worker-supplied commands. Custom Cargo test harnesses and doctests are not qualified adapters.

Required baseline tests and runner configuration are fixed before launch. Candidates may add tests, but cannot remove required tests, replace them with empty suites, or skip required targets. Missing binaries, malformed reports, crashes, and timeouts produce failed checks with diagnostic reasons. A missing checker is reported as unavailable.

Baseline protection freezes whole files. Tested mode therefore rejects changes to production files that also contain baseline tests, including Rust modules with embedded tests.

Formal checks name the adapter, project directory, targets, obligations, authoritative artifact contents, claim scope, assumptions, bounds, and allowed axioms. The controller checks an exact committed candidate and records those limits with the verdict. Kani checks bounded Rust properties, Lean checks the requested statements and allowed axioms, Verus checks named proof obligations, and TLC checks named operators in the frozen model configuration. TLC evidence concerns the model. Production-code verification requires a code claim or a checked correspondence. TLAPS is unavailable until its acceptance policy is qualified.

Configure trusted checker paths outside worker worktrees:

- **Kani:** set `VERITY_KANI` to the checker executable. For Cargo targets, also set `VERITY_CARGO_KANI` to the absolute `cargo-kani` executable path, or point `VERITY_KANI` itself at `cargo-kani`.
- **Lean:** provide trusted `lake` and `lean` executables on `PATH`.
- **Verus:** set `VERITY_VERUS` to the executable, or provide `verus` on `PATH`.
- **TLC:** set `VERITY_TLC_JAR` to the TLA+ tools JAR and provide `java` on `PATH`.

`verity capabilities` lists supported adapter types and test-runner requirements. It does not probe installed checkers; a required tool that is missing at execution time produces an unavailable check.

The hygiene scanners reject recognized admissions and bypasses. A worker comment cannot authorize `kani::assume`. Lean admissions and unauthorized axioms cannot pass. The initial Lean adapter supports declarations importing only `Init`, `Lean`, or `Std`; custom syntax, elaborator hooks, attributes, precompiled candidate modules, and local-module imports return unavailable. Its statement and axiom comparator is compiled before candidate imports. Hygiene checks supplement the actual checker and fixed contract; they do not establish security against hostile native processes.

## Project verification and CI

Project proof CI verifies Verity's own codebase independently of the app checkers that run on user write tasks. Verity's verification suite has three layers:

1. **Formal verification.** Co-located Verus proofs in [`crates/verity-core/src/`](crates/verity-core/src) verify core decisions unboundedly with `no_unwind` across write scope (`scope`), Pi session transitions and rollback (`session`), delegation outcome resolution (`delegation`), handoff/approval gates (`handoff`, `verdict`), merge decisions (`git_parse`), and restore checkpoint selection/classification (`restore_policy`). 19 Kani `0.68.0` harnesses in [`formal/src/`](formal/src) check bounded bit-level, byte-slice, and scalar properties for path/ID validation, Kani verdict classification and export summary gating, provider URLs, restore path overlap, attachment metadata, extension UI deadlines, MCP/Pi wire checks, and JSON number/escape/surrogate helpers. CI checks reachability and finite-domain inductiveness for approval (`Competing.cfg`, `RepeatTask.cfg`, and single-attempt projection `ApprovalInduction.tla`), delegation cleanup (`Delegation.tla`), desktop restore (including `RestoreJournal.tla`), and the desktop session protocol (including connected-state child exit and dialog liveness). Path-filtered jobs on pull requests replay recorded Git approval and native restore traces. The [verification obligations](docs/verification/obligations.md) document the scope of each check.
2. **Runtime and desktop backend tests.** Tests in [`crates/verity-runtime/tests/`](crates/verity-runtime/tests) and [`desktop/src-tauri/`](desktop/src-tauri) exercise real Git worktrees and `merge-tree`, native worker lifecycle and dedicated editing restrictions, handoff digests, Kani and Lean export parsing, targeted snapshot restore and redo, and Pi JSONL commands.
3. **Frontend and Pi extension tests.** Tests in [`desktop/ui/src/verify/`](desktop/ui/src/verify) check the TypeScript event parser and store laws, render approval and merge views, exercise project switching and delegation/merge isolation in Chromium (`desktop/ui/src/verify/projectSwitch.test.mjs`), and test the bundled Pi extension offline.

### Running project checks locally

Prepare the bundled `verity` sidecar binary with `npm run sidecar:prepare` before running standalone desktop Rust checks (`npm test` runs this step automatically between workspace and desktop tests). Run the Rust workspace and Tauri backend tests, formatting checks, and Clippy lints from the repository root:

```sh
npm test
npm run sidecar:prepare
cargo fmt --all -- --check
cargo fmt --manifest-path desktop/src-tauri/Cargo.toml -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo clippy --manifest-path desktop/src-tauri/Cargo.toml --all-targets -- -D warnings
```

Run the frontend build, unit tests, Chromium project-switch test (requires Chrome or `VERITY_TEST_BROWSER`), and offline Pi extension tests (after `npm run setup`):

```sh
npm --prefix desktop/ui run build
npm --prefix desktop/ui test
node --test desktop/ui/src/verify/projectSwitch.test.mjs
cd desktop/ui
npm exec --yes --package=@earendil-works/pi-coding-agent@1.5.2 -- node --test src/verify/piExtension.test.mjs src/verify/piDelegation.test.mjs
cd ../..
```

Run the Kani `0.68.0` proofs in `formal/`:

```sh
npm run formal
```

The workflows in [`.github/workflows/formal.yml`](.github/workflows/formal.yml), [`.github/workflows/desktop.yml`](.github/workflows/desktop.yml), and [`.github/workflows/tests.yml`](.github/workflows/tests.yml) run Verus on `verity-core` proofs, live Linux Kani, Lean, Verus, and TLC adapter checks, and the approval, delegation, restore, and session TLA+ models. Native harness jobs exercise Pi delegation, supported test runners, cancellation, and worktree retention on Linux, Windows, and macOS. To install TLC locally with Java available, run `bash formal/tla/install-tool.sh /tmp/tla2tools.jar`.

### Validate a local branch on GitHub

Repository workflows run on pull requests and on pushes to `main`. Open a pull request from your branch to run the native harness, desktop builds, and formal gates. Check results for the pull request's current commit; pushing a branch alone does not trigger these workflows. The formal workflow also supports manual dispatch and runs daily.
