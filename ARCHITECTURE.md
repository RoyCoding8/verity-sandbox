# Verity architecture

Verity pairs a pure zero-IO Rust domain core with effectful limbs for native Git and process execution, a CLI and local MCP server, and a Tauri v2 desktop app. The runtime owns delegation policy across every entry point.

## System architecture

```mermaid
flowchart LR
    UI["Desktop UI<br/>React 19 + Material Design 3"] -->|Tauri v2 IPC| Shell["Tauri v2 Shell<br/>desktop/src-tauri"]
    Shell -->|JSONL over stdio| Pi["Pi Agent RPC<br/>Sessions, skills, bash, UI extensions"]
    Shell -->|Per-turn checkpoints| Shadow["Shadow-Git Snapshots<br/>Targeted revert and redo"]
    Shell -->|Subagent lifecycle| Runtime["Verity Runtime<br/>crates/verity-runtime"]
    CLI["Verity CLI and MCP<br/>crates/verity-cli"] --> Runtime
    Runtime --> Worktree["Native Pi worker<br/>Dedicated writable worktree"]
    Runtime --> Gate["Fresh candidate checkout<br/>Test runners or formal checkers"]
    Gate --> Result["Mode-specific result<br/>Commit, verdict, and evidence"]
    Runtime --> Audit["Audit worker<br/>Read tools, no worktree"]
    Core["Pure Domain Core<br/>crates/verity-core"] -.-> Runtime
    Core -.-> Shell
```

### Desktop and runtime capabilities

| Area | Capabilities |
| --- | --- |
| Multi-project desktop | Stores workspaces in `~/.verity/projects.json` (or `$VERITY_HOME/projects.json`), opens repositories via native folder picker (`tauri-plugin-dialog`), isolates Pi sessions and archive state (`session-meta.json`) per project, and includes a live Git inspector (`git_repo_status`, `git_init_repo`, `open_in_file_explorer`). |
| Settings and providers | Unified six-section **Settings** modal (`General`, `Appearance`, `Providers`, `Session`, `Snapshots`, `Archive`) persisted in `ui-settings.json` and `providers.json` (written with `0600` permissions on Unix). Supports catalog scanning, slash commands, skills, prompt templates, `!` and `!!` bash execution, and extension dialogs, toasts, and widgets. |
| Subagent tracking and auto-backgrounding | Tracks live delegations and subagent transcripts in the desktop rail and tab view. Long-running tasks can auto-background after a configurable threshold (`auto_background_after_secs`, default `120`, max `3600`), detach parent abort, deliver FIFO batched completion wakes, and run under a monotonic inactivity and hard-cap watchdog. |
| Turn revert, redo, and recovery | Captures shadow-Git snapshots in `~/.verity/snapshots/` for conditional file restore on turn revert, file-only redo, crash-safe restore journals, and explicit interrupted-restore discard (`pi_discard_interrupted_restore`). |

## Workspace layout

Verity keeps pure decision logic in `crates/verity-core` without I/O and puts Git, process, filesystem, and UI effects in the surrounding crates and desktop packages.

| Path | Contents |
| --- | --- |
| [`crates/verity-core`](crates/verity-core) | Pure zero-IO Rust domain core: `url.rs`, `sha256.rs`, `kani_discover.rs`, `kani_export.rs`, `hygiene/{mod,rust,lean,verus,tla}.rs`, `check_policy.rs`, `pi_wire.rs`, `json.rs`, `mcp.rs`, `attachments.rs`, `extension_ui_core.rs`, `types.rs`, `git_parse.rs`, `verdict.rs`, `background.rs`, `watchdog.rs`, `provider.rs`, `delegation/schema.rs`, and co-located Verus proofs (`scope/proof.rs`, `session/proof.rs`, `delegation/proof.rs`, `handoff/proof.rs`, `restore_policy/proof.rs`). |
| [`crates/verity-runtime`](crates/verity-runtime) | Native runtime: `delegation/{mod,locks,storage,run}.rs` (worker lifecycle, ownership locks, durable results, explicit cleanup), `checks/{mod,baseline,test_runners,formal}.rs` (baseline freezing, test runners, formal adapters), `git.rs`, `git/approval_trace.rs`, `orchestrator.rs`, `handoff.rs`, `pi_rpc.rs`, `process.rs`, and `verifiers.rs`. |
| [`crates/verity-cli`](crates/verity-cli) | Headless delegation, result inspection, cleanup, and historical formal approval commands (`src/main.rs`), plus the local STDIO JSON-RPC 2.0 MCP server (`src/mcp/{mod,protocol}.rs`). |
| [`desktop/src-tauri`](desktop/src-tauri) | Tauri v2 Rust backend: `pi_ipc/{mod,parsers,workspace_stream}.rs`, `pi_session/{mod,protocol}.rs`, `snapshots/{mod,git,journal,checkpoints}.rs`, `projects/{mod,registry,scanner,inspector}.rs`, `providers/{mod,store,model_scan}.rs`, `ui_settings.rs`, `verity_bridge.rs`, `extension_ui.rs`, `attachments.rs`, and `fs_util.rs`. |
| [`desktop/ui`](desktop/ui) | Material Design 3 React 19 frontend: `src/state/piStore.ts`, `src/state/piReducer.ts`, `src/hooks/useDelegationWorkspace.ts`, `src/lib/piEventParser.ts`, UI components (including `settings/`, `InspectorPanel.tsx`, `SubagentRail.tsx`, `SubagentTabView.tsx`), and verification suites in `src/verify/`. |
| [`formal/`](formal) | 22 Kani proof harnesses for `verity-core` (`formal/src/`) and TLA+ models plus trace replay scripts for approval, delegation cleanup, desktop checkpoint restore, and desktop session protocol (`formal/tla/`). |

## Write task lifecycle and merge approval

A delegation request selects a provider, model, thinking setting, budgets, and one of four modes (`audit`, `tested`, `formal`, or `unchecked`). Audit has no worktree and exposes only read, grep, find, and ls. Every writable mode supplies `base_ref`, `write_scope`, and `forbidden`.

1. Verity freezes the request and required check artifacts before launching a worker. Tested mode declares its runners and targets. Formal mode supplies an authoritative contract, statements, assumptions, and bounds. Unchecked mode requires a nonempty `exception_reason`.
2. For a writable mode, the runtime creates a Git worktree and tells both agents its path. The worker starts natively with the selected model and a trusted tool-policy extension.
3. The worker edits and commits inside that worktree. Verity stops the worker, checks submission cleanliness and committed diff scope, and pins the candidate commit.
4. Tested and formal modes run their required checks in a fresh checkout of the candidate. A missing checker, empty suite, skipped required check, changed contract, or invalid report cannot pass.
5. The runtime persists the outcome and diagnostics. Worker worktrees remain available after success or failure. Cleanup is explicit and refuses active or changed work. Retries use a new task ID, and no mode merges automatically.

### Tool restrictions and Git diff scope

Audit disables write and edit tools everywhere. Writable workers use stock Pi editing tools wrapped with guarded filesystem operations that reject path traversal, symlinks, hardlinks, ambiguous platform paths, and Git or controller metadata. These restrictions apply to dedicated file tools; shell commands remain cooperative and run with host user permissions.

Verity independently checks the committed candidate diff against the Git scope policy. Forbidden paths override allowed scope. Tests and formal checks run on a fresh candidate checkout rather than mutable worker files, and required baseline tests or runner configs cannot be weakened to obtain a pass.

### Branch integration and expected-OID updates

When approving a historical formal handoff for `target_ref`, Verity first checks whether `candidate_commit` is already an ancestor of `target_ref`. If it is, approval returns `already_merged: true` without writing a ref. Otherwise `target_ref` must still point to `base_commit`; if the branch moved, Verity rejects the merge and you must rerun the task against the new base.

After `git merge-tree --write-tree` and `git commit-tree` produce the merge commit, Verity inspects `git for-each-ref --format=%(worktreepath)` on `refs/heads/<target_ref>`:

- **Branch with no checkout.** Verity updates the branch atomically with `git update-ref --no-deref -- <branch> <merged> <expected>`.
- **Checked-out branch.** Verity verifies that `HEAD` symbolically points to `<branch>` at `<expected>`, requires `git status --porcelain --untracked-files=no` to be empty, and runs `git merge --ff-only --no-autostash --no-overwrite-ignore`.

### Desktop turn checkpoints, conditional restore, and redo

The desktop app stores per-project state under `~/.verity/` (or `$VERITY_HOME`), including `projects.json`, `session-meta.json`, `providers.json`, `ui-settings.json`, and shadow-Git repositories under `snapshots/<project-hash>/`:

- **Conditional file restore on turn revert.** Reverting a chat turn rewinds the Pi session to that turn (forking on the resolved entry ID, or starting a new session at turn 0 when no fork entries exist). When code revert is requested and `checkpoints.json` has a matching checkpoint for the active session lineage and turn, Verity saves a pre-revert `redo_tree_oid`, runs collision preflight against symlinks, `.git`, ignored files, and non-empty directories, and updates only differing files while preserving mtimes on untouched files.
- **Crash-safe restore journal.** File restore writes a SHA-256-authenticated `restore.journal`. Startup, prompt, bash, and project switch recover an interrupted restore before Pi traffic starts, or refuse Pi access if affected files changed externally. Users can unblock Pi without modifying project files via explicit discard (`pi_discard_interrupted_restore`).
- **File-only redo.** Redo restores only the files from the most recent code revert recorded in `last_redo`. It does not advance the chat turn, requires the active Pi session to match the reverting session, refuses if any affected path or ancestor or descendant changed afterward, and clears `last_redo` only after the file restore succeeds.

## CLI, MCP, and adapters

See [docs/cli-and-mcp.md](docs/cli-and-mcp.md) for CLI subcommands, JSON request schemas, `FailureKind` classifications, MCP and Pi extension tools, sidecar discovery (`VERITY_MCP_BIN`), and test or formal adapter configuration.

## Project verification and CI

Verity verifies its own codebase across three GitHub Actions workflows:

- [`.github/workflows/tests.yml`](.github/workflows/tests.yml) runs on pull requests, pushes to `main`, and manual dispatch. It runs native Rust and Pi delegation harnesses on Linux, macOS, and Windows, the desktop UI typecheck, build, and Chromium suites, and the `desktop-tauri` job on Linux (`cargo fmt`, `sidecar:prepare`, `cargo clippy`, `cargo test`, `cargo build`, `piExtension.test.mjs`, and `piDelegation.test.mjs`).
- [`.github/workflows/formal.yml`](.github/workflows/formal.yml) runs on pull requests and pushes to `main` touching `crates/**`, `formal/**`, `desktop/src-tauri/**`, `.github/workflows/formal.yml`, `Cargo.toml`, or `Cargo.lock`, plus daily schedule and manual dispatch. It runs Verus proofs on `verity-core`, all 22 Kani `0.68.0` harnesses in `formal/src/`, live Linux Lean checks, and TLA+ reachability, induction, liveness, and native trace replay for approval, delegation, restore, and session models.
- [`.github/workflows/desktop.yml`](.github/workflows/desktop.yml) runs on `v*` tag pushes and manual dispatch. It builds and payload-verifies native installers (`.deb`, macOS `.app` zip, Windows NSIS `.exe`) on all three OSes, and creates or updates a draft GitHub Release on `v*` tags.

### Running project checks locally

Prepare the bundled `verity` sidecar binary with `npm run sidecar:prepare` before running standalone desktop Rust or Pi extension checks (`npm test` runs this step automatically between workspace and desktop tests):

```sh
npm test
npm run sidecar:prepare
cargo fmt --all -- --check
cargo fmt --manifest-path desktop/src-tauri/Cargo.toml -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo clippy --manifest-path desktop/src-tauri/Cargo.toml --all-targets -- -D warnings
```

Run the frontend build, unit tests, Chromium project-switch test (requires Chrome or `VERITY_TEST_BROWSER`; skipped by `npm --prefix desktop/ui test`), and offline Pi extension tests after `npm run setup` and `npm run sidecar:prepare`:

```sh
npm --prefix desktop/ui run build
npm --prefix desktop/ui test
node --test desktop/ui/src/verify/projectSwitch.test.mjs
VERITY_TEST_CLI="$PWD/desktop/src-tauri/target/debug/verity" \
	npm exec --yes --package=@earendil-works/pi-coding-agent@1.5.2 -- \
	node --test desktop/ui/src/verify/piExtension.test.mjs desktop/ui/src/verify/piDelegation.test.mjs
```

Run the 22 Kani proofs in `formal/`:

```sh
npm run formal
```

To install TLC locally with Java available, run `bash formal/tla/install-tool.sh /tmp/tla2tools.jar`. See [docs/verification/obligations.md](docs/verification/obligations.md) and [docs/verification/model-checks.md](docs/verification/model-checks.md) for the full obligation matrix and TLC commands.
