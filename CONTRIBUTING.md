# Contributing to Verity

## Before opening a pull request

- For bug fixes, open a pull request directly with a regression test.
- For new delegation modes, adapters, or architecture changes, open an issue first to agree on scope before writing code.
- Keep pure decision logic in `crates/verity-core` without I/O. Put Git, process, filesystem, and UI effects in `crates/verity-runtime`, `crates/verity-cli`, `desktop/src-tauri`, or `desktop/ui`.
- If you use AI tools to write code, you are responsible for reading, understanding, and verifying every line in your diff before submitting it. Unreviewed generated pull requests will be closed.

## Local verification

Install dependencies once from the repository root:

```sh
npm run setup
```

Run the checks that apply to your change:

```sh
# Rust workspace and Tauri backend tests (prepares the CLI sidecar automatically)
npm test

# Formatting and Clippy
cargo fmt --all -- --check
cargo fmt --manifest-path desktop/src-tauri/Cargo.toml -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo clippy --manifest-path desktop/src-tauri/Cargo.toml --all-targets -- -D warnings

# Desktop UI typecheck, build, and unit tests
npm --prefix desktop/ui run build
npm --prefix desktop/ui test

# Pi extension and delegation tests (requires sidecar:prepare or VERITY_TEST_CLI)
npm run sidecar:prepare
VERITY_TEST_CLI="$PWD/desktop/src-tauri/target/debug/verity" \
	npm exec --yes --package=@earendil-works/pi-coding-agent@1.5.2 -- \
	node --test desktop/ui/src/verify/piExtension.test.mjs desktop/ui/src/verify/piDelegation.test.mjs
```

If you change `crates/verity-core`, `formal/`, or verification obligations, run `npm run formal` (Kani) or verify on a pull request where `.github/workflows/formal.yml` runs Kani, Verus, Lean, and TLA+ checks.

## License

All contributions are licensed under [Apache-2.0](LICENSE).
