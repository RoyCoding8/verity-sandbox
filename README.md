# Verity

Verity is a desktop app and command-line tool for delegating work to Pi coding agents. Choose a read-only audit, tested changes, formally checked changes, or an explicitly unchecked task.

[![License: Apache-2.0](https://img.shields.io/badge/License-Apache--2.0-blue)](https://www.apache.org/licenses/LICENSE-2.0)

Verity creates a Git worktree for each writable task and tells the worker where to work and commit. Checked tasks run against the submitted commit in a fresh checkout. Results include the worktree, candidate commit, checks, and failure reasons. Your main checkout stays separate, and task completion never merges changes automatically.

| Mode | Workspace | Acceptance |
| --- | --- | --- |
| Audit | Existing repository, no worktree | Read, grep, find, and ls tools only. |
| Tested | Automatic worktree | Required tests run by the controller. Initial adapters cover JavaScript, TypeScript, Python, and Rust. |
| Formal | Automatic worktree | Candidate evidence checked against a fixed main-owned contract. |
| Unchecked | Automatic worktree | No checks. Requires an exception reason and is discouraged when a checked mode applies. |

Writable workers have guarded write and edit tools that reject paths outside their assigned worktree. Shell commands remain cooperative. These restrictions are not an OS filesystem sandbox.

## Quick start

### Prerequisites

Install these tools before building or running Verity:

- Rust (stable toolchain) and Node.js 22 or newer
- Git 2.38 or newer (required for `git merge-tree --write-tree`)
- Pi CLI (`@earendil-works/pi-coding-agent`, providing `pi` on your `PATH`, or `%APPDATA%\npm\pi.cmd` on Windows)
- On Ubuntu or Debian, Tauri v2 packages: `libwebkit2gtk-4.1-dev`, `libappindicator3-dev`, `librsvg2-dev`, and `patchelf`
- The test runner or formal checker required by your selected task. Worker execution does not require bubblewrap, containers, or WSL.

### Run the desktop app

Clone the repository, install dependencies, and start the Tauri v2 app from the repository root:

```sh
npm run setup
npm run tauri:dev
```

Run `npm run tauri:build` to build a release bundle, or `npm run dev` to preview only the React UI in a browser without Tauri.

The desktop dev and release builds automatically build and bundle the Verity CLI, which enables delegation tools in Pi chat sessions. Configure model providers from **Provider settings** in the desktop sidebar, or set provider API keys in your shell environment. To use a different CLI, set `VERITY_MCP_BIN` to its absolute path. An invalid explicit path disables delegation without falling back to another binary. Pi reports a startup warning and persistent status when the CLI is missing or cannot run, and keeps the Verity tools inactive until a session starts with a working CLI. Built-in chat tools remain available. Set `VERITY_DISABLE_SUBAGENT_TOOLS=1` to intentionally disable delegation without warnings.

Before running desktop Cargo commands directly, run `npm run sidecar:prepare` from the repository root. Use `-- --release` for a release CLI or `-- --target <triple>` for a cross build. The helper also honors Tauri's target and debug settings and Cargo's `CARGO_BUILD_TARGET` and `CARGO_TARGET_DIR` environment variables.

In **Provider settings**, choose **Scan for models** to fetch the configured endpoint's model catalog, select an ID, and add it to the provider. Scanning does not save the provider. Google Generative AI requires manual model IDs.

## Limitations

- **Checker availability depends on your host.** Workers run natively on Linux, macOS, and Windows. An unavailable checker fails the required check with its reason. Verity does not switch the task to unchecked mode.
- **Checks have a defined scope.** Passing tests establish the results of those tests. Formal results state their obligations, assumptions, bounds, and whether they concern code or a model. A model proof does not automatically verify production code.
- **Workers cannot delegate further.** Subagent delegation tools are disabled in worker sessions.
- **Kani checks bounded properties.** Verity requires at least one passing assertion check rather than implicit safety or `cover!` checks alone. Review the extracted spec, unwind bounds, and any `kani::assume` lines in the handoff before approving.
- **Branch changes affect approval.** A new merge requires the target branch to still point to the task's base commit. If the target already includes the candidate, approval reports that it was merged earlier. Otherwise, rerun against the new base.
- **Turn revert and redo are separate.** Reverting a turn restores files only when a matching snapshot checkpoint exists. Redo restores only the files from the last revert in that session and refuses to run if affected paths changed afterward.

## Architecture and documentation

Read [ARCHITECTURE.md](ARCHITECTURE.md) for the system diagram, feature overview, and detailed reference:

- [System architecture](ARCHITECTURE.md#system-architecture): component diagram and desktop feature summary
- [Workspace layout](ARCHITECTURE.md#workspace-layout): crates, Tauri shell, UI, and formal verification directories
- [Write task lifecycle and merge approval](ARCHITECTURE.md#write-task-lifecycle-and-merge-approval): automatic worktrees, tool restrictions, checked candidates, branch merge rules, and desktop snapshots
- [CLI and MCP usage](ARCHITECTURE.md#cli-and-mcp-usage): subcommands, `verity mcp` tools, and example workflows
- [Test and formal adapters](ARCHITECTURE.md#test-and-formal-adapters): supported runners, checker configuration, evidence limits, and hygiene scanners
- [Project verification and CI](ARCHITECTURE.md#project-verification-and-ci): local test, lint, Kani, Verus, and TLA+ checks for Verity itself

## License

Licensed under [Apache-2.0](https://www.apache.org/licenses/LICENSE-2.0).
