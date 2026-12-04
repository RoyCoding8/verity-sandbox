# Delegation runtime notes

## Security boundary

Worktree separation and dedicated edit/write tool guards are cooperative controls, not an OS sandbox. Native shell commands run with the host user's permissions, and Verity does not isolate the filesystem or network at the OS level.

## Pi package setup

Install optional Pi extensions (such as context-mode) using Pi's package manager, reload the active session, and verify installation:

```sh
pi install npm:context-mode@2.2.6
```

Inside a Pi session, run `/reload` to load newly installed packages, and run `pi list` to confirm installed packages.

## Delegation result failure classification

`DelegationResult` includes an optional `failure_kind` field (omitted when absent) with values:

- `upstream_unavailable`: transient upstream provider/auth failures (`503`, `429`, `auth_unavailable`, `overloaded` / `overload`, `service unavailable`)
- `worker_error`: worker spawn, I/O, or non-transient protocol errors
- `budget_exceeded`: worker exceeded `max_tool_calls` (observed `tool_calls` is preserved on the result)
- `controller_rejected`: pre-launch or post-worker controller validation rejected the request or candidate
- `checker_failed`: required test or formal checks failed
- `timeout`: wall-clock or inactivity timeout

## Tested and formal pre-launch invariants

- **Baseline freeze (`tested` mode)**: `freeze_baseline` respects `write_scope` and scopes `baseline_file` seeding and external dependency scanning to each check's adapter language. An imported production module inside `write_scope` is not frozen unless it is an explicit test target, `protected_paths` entry, runner config, or baseline test file.
- **Node adapter case identity**: `test-node.mjs` tracks files that emit only synthetic file-level events. Files without named `node:test` cases fail with `no named node:test cases found in <target>; wrap assertions in test('name', () => { ... })`.
- **Formal pre-launch validation**: `DelegationRequest::validate()` rejects non-empty `assumptions`, non-empty `bounds` for non-TLC adapters, non-`model` scope or invalid target extensions for TLC, and `.lean` artifacts violating Lean hygiene or elaboration boundaries. Before spawning a formal worker, the controller verifies every `check.artifacts` entry already exists in `base_ref` with matching content (`artifacts` pins existing Git-tracked files rather than creating them).
- **Lean formal execution**: Lean paths are normalized for native Windows invocation, `ELAN_HOME`/`LAKE_HOME`/`LEAN_PATH` are preserved in cleaned environments, compiled `VerityTrustedCheck.olean` is cached per Lean version and source digest under the system temp directory, and each subprocess logs structured start/end/timeout phase records to `<stem>.phase.jsonl`.
