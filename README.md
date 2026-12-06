# Verity

A local-first desktop app and CLI for delegating coding tasks to Pi agents with isolated Git worktrees, required verification gates, and per-turn workspace rollback.

[Quick start](#quick-start) · [Delegation modes](#delegation-modes) · [Verification](#verification) · [Architecture](ARCHITECTURE.md) · [CLI and MCP](docs/cli-and-mcp.md) · [Security](SECURITY.md)

## Why Verity

- **Isolated worktrees and explicit integration.** Writable tasks run in a dedicated Git worktree off your chosen base commit. Your main checkout stays untouched, and Verity never merges completed tasks automatically.
- **Controller-run verification gates.** Tested and formal tasks run declared test runners or formal checkers in a fresh checkout of the submitted commit. Baseline tests and runner configs are frozen before the worker starts, and missing checkers fail closed instead of downgrading to unchecked mode.
- **Desktop workspace for multi-project sessions.** The Tauri v2 app isolates Pi chat sessions per repository, tracks live subagents and transcripts in a dedicated rail, includes a Git status inspector, and supports auto-backgrounding for long-running tasks.
- **Per-turn snapshot rollback and redo.** Shadow-Git checkpoints let you rewind a chat turn and restore only the files that changed while preserving untouched timestamps. File-only redo reverses the last revert when affected paths have not changed since.

## Delegation modes

| Mode | Workspace | Verification gate |
| --- | --- | --- |
| `audit` | Existing checkout, no worktree | Read, grep, find, and ls tools only. |
| `tested` | Dedicated Git worktree | Required test runners execute in a fresh candidate checkout (Node, Vitest, Python unittest, pytest, Cargo). |
| `formal` | Dedicated Git worktree | Candidate evidence checked against a fixed contract (Kani, Lean, Verus, TLC). |
| `unchecked` | Dedicated Git worktree | No automated checks. Requires a nonempty `exception_reason`. |

Guarded write and edit tools reject paths outside the assigned worktree, symlinks, hardlinks, and `.git` metadata. Shell commands remain cooperative and run with host user permissions. See [SECURITY.md](SECURITY.md) for the full threat model.

## Quick start

### Prerequisites

- Rust stable toolchain and Node.js 22 or newer
- Git 2.38 or newer (required for `git merge-tree --write-tree`)
- Pi CLI (`@earendil-works/pi-coding-agent`, providing `pi` on `PATH` or `%APPDATA%\npm\pi.cmd` on Windows)
- On Ubuntu or Debian, Tauri v2 packages: `libwebkit2gtk-4.1-dev`, `libappindicator3-dev`, `librsvg2-dev`, and `patchelf`
- Any test runner or formal checker required by the tasks you delegate

### Run the desktop app

Install dependencies and launch the Tauri v2 app from the repository root:

```sh
npm run setup
npm run tauri:dev
```

Build a native desktop installer with `npm run tauri:build`, or preview only the React frontend in a browser with `npm run dev`.

Configure model providers from **Settings > Providers** in the desktop sidebar, or export provider API keys in your shell. Choose **Scan for models** to fetch a provider's model catalog (Google Generative AI uses manual model IDs).

### Build the CLI and MCP server

```sh
cargo build --release -p verity-cli
./target/release/verity capabilities
```

Install `verity` onto your `PATH` with `cargo install --path crates/verity-cli`. See [docs/cli-and-mcp.md](docs/cli-and-mcp.md) for subcommands, JSON request schemas, `verity mcp`, sidecar overrides, and adapter configuration.

## Verification

Verity verifies its own core decisions and protocols across four layers:

| Layer | Scope | Source |
| --- | --- | --- |
| Verus | Unbounded `no_unwind` proofs for write scope, session transitions, delegation outcomes, approval gates, merge decisions, and restore policy | `crates/verity-core/src/` |
| Kani | 22 bounded harnesses for path validation, JSON parsing, provider URLs, Kani export gating, background handoff, wake queues, and watchdogs | `formal/src/` |
| TLA+ | Reachability, induction, liveness, and native trace replay for approval, delegation cleanup, restore journals, and the desktop session protocol | `formal/tla/` |
| Native and UI suites | Real Git worktrees, process-tree cancellation, shadow-Git restore, Tauri IPC, React store laws, Chromium isolation, and offline Pi extension tests | `crates/verity-runtime/tests/`, `desktop/` |

Read [docs/verification/obligations.md](docs/verification/obligations.md) for the guarantee-to-evidence matrix and [docs/verification/model-checks.md](docs/verification/model-checks.md) for TLC commands and Kani harness details.

## Documentation

- [ARCHITECTURE.md](ARCHITECTURE.md) explains the system diagram, workspace layout, delegation lifecycle, merge rules, and CI workflows.
- [docs/cli-and-mcp.md](docs/cli-and-mcp.md) documents CLI subcommands, `verity mcp`, `FailureKind` values, and test or formal adapters.
- [SECURITY.md](SECURITY.md) defines the threat model and vulnerability reporting process.
- [CONTRIBUTING.md](CONTRIBUTING.md) lists contribution rules and local verification commands.

## License

Licensed under [Apache-2.0](LICENSE).
