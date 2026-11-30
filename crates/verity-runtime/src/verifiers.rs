use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::{env, fs};
#[cfg(test)]
use verity_core::hygiene::hygiene_lint_verus;
pub use verity_core::hygiene::{hygiene_lint_lean, hygiene_lint_rust};
pub use verity_core::kani_export::{
    classify_kani_export_with_crate, discover_kani_proofs, extract_cover_label, is_kani_proof_attr,
    no_checker_evidence, normalize_kani_source_path, parse_kani_export,
    validate_kani_export_summary_core, KaniExport, KaniProofTarget,
};
#[cfg(test)]
use verity_core::RelPath;
use verity_core::{CheckerVerdict, VerdictStatus};

pub(crate) type KaniTarget = KaniProofTarget;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VerifierError {
    NotAvailable(String),
    Io(String),
}
impl std::fmt::Display for VerifierError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotAvailable(reason) => write!(f, "unavailable: {reason}"),
            Self::Io(reason) => write!(f, "checker execution failed: {reason}"),
        }
    }
}
impl std::error::Error for VerifierError {}

const KANI_CRATE: &str = "verity_candidate";
static NEXT_KANI_RUN: AtomicUsize = AtomicUsize::new(0);

pub(crate) fn run_kani_proof_native(
    worktree_dir: &Path,
    target: &KaniTarget,
    evidence: &Path,
    timeout: std::time::Duration,
    cancelled: &std::sync::atomic::AtomicBool,
) -> Result<CheckerVerdict, VerifierError> {
    let worktree_dir = canonical_path(worktree_dir)?;
    let program = configured_checker_path("VERITY_KANI", &worktree_dir)?;
    let source_path = worktree_dir.join(target.source.as_str());
    if canonical_path(&source_path)? != source_path || !source_path.is_file() {
        return Ok(no_checker_evidence(
            VerdictStatus::InvalidReport,
            "Kani proof source must be a regular file in the worktree",
        ));
    }

    let run_dir = evidence.join(format!(
        "formal-kani-{}-{}",
        std::process::id(),
        NEXT_KANI_RUN.fetch_add(1, Ordering::Relaxed),
    ));
    fs::create_dir(&run_dir).map_err(checker_io)?;
    capture_kani_verdict(
        &program,
        &worktree_dir,
        &source_path,
        &run_dir,
        target,
        timeout,
        cancelled,
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KaniMode {
    Standalone,
    Cargo,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct KaniInvocation {
    mode: KaniMode,
    program: PathBuf,
    args: Vec<String>,
}

fn binary_name_matches(path: &Path, name: &str) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|base| {
            base.eq_ignore_ascii_case(name) || base.eq_ignore_ascii_case(&format!("{name}.exe"))
        })
}

fn build_kani_invocation(
    worktree_dir: &Path,
    source_path: &Path,
    run_dir: &Path,
    report_path: &Path,
    target: &KaniTarget,
    kani_program: &Path,
    cargo_kani_env: Option<&str>,
) -> Result<KaniInvocation, VerifierError> {
    let manifest_path = worktree_dir.join("Cargo.toml");
    let has_cargo_manifest = manifest_path.is_file();
    let in_src =
        target.source.as_str().starts_with("src/") || target.source.as_str().starts_with("tests/");
    let is_cargo_kani_bin = binary_name_matches(kani_program, "cargo-kani");
    let cargo_env_enabled = cargo_kani_env
        .is_some_and(|v| !v.is_empty() && v != "0" && !v.eq_ignore_ascii_case("false"));

    if has_cargo_manifest && in_src && (cargo_env_enabled || is_cargo_kani_bin) {
        let program = if let Some(raw_path) = cargo_kani_env
            .filter(|v| cargo_env_enabled && *v != "1" && !v.eq_ignore_ascii_case("true"))
        {
            independent_checker_file(Path::new(raw_path), worktree_dir, "VERITY_CARGO_KANI")?
        } else if is_cargo_kani_bin || binary_name_matches(kani_program, "cargo") {
            kani_program.to_path_buf()
        } else if let Some(sibling) = kani_program
            .parent()
            .map(|dir| dir.join("cargo-kani"))
            .filter(|p| p.is_file())
        {
            independent_checker_file(&sibling, worktree_dir, "VERITY_CARGO_KANI")?
        } else {
            return Err(VerifierError::NotAvailable(
                "VERITY_CARGO_KANI must be an absolute path to a regular file outside the candidate worktree"
                    .into(),
            ));
        };

        let mut args = Vec::new();
        if binary_name_matches(&program, "cargo") {
            args.push("kani".to_string());
        }
        args.extend([
            "--manifest-path".to_string(),
            path_arg(&manifest_path)?.to_string(),
            "-Z".to_string(),
            "unstable-options".to_string(),
            "--harness".to_string(),
            target.name.clone(),
            "--target-dir".to_string(),
            path_arg(run_dir)?.to_string(),
            "--export-json".to_string(),
            path_arg(report_path)?.to_string(),
        ]);
        if target.source.as_str().starts_with("tests/") {
            args.push("--tests".into());
        }
        return Ok(KaniInvocation {
            mode: KaniMode::Cargo,
            program,
            args,
        });
    }

    Ok(KaniInvocation {
        mode: KaniMode::Standalone,
        program: kani_program.to_path_buf(),
        args: vec![
            "-Z".to_string(),
            "unstable-options".to_string(),
            "--harness".to_string(),
            target.name.clone(),
            "--crate-name".to_string(),
            KANI_CRATE.to_string(),
            "--target-dir".to_string(),
            path_arg(run_dir)?.to_string(),
            "--export-json".to_string(),
            path_arg(report_path)?.to_string(),
            path_arg(source_path)?.to_string(),
        ],
    })
}

fn capture_kani_verdict(
    program: &Path,
    worktree_dir: &Path,
    source_path: &Path,
    run_dir: &Path,
    target: &KaniTarget,
    timeout: std::time::Duration,
    cancelled: &std::sync::atomic::AtomicBool,
) -> Result<CheckerVerdict, VerifierError> {
    let report_path = run_dir.join("report.json");
    let cargo_kani_env = env::var("VERITY_CARGO_KANI").ok();
    let invocation = build_kani_invocation(
        worktree_dir,
        source_path,
        run_dir,
        &report_path,
        target,
        program,
        cargo_kani_env.as_deref(),
    )?;
    let arg_refs: Vec<&str> = invocation.args.iter().map(String::as_str).collect();
    let mut command = std::process::Command::new(&invocation.program);
    command.args(&arg_refs).current_dir(worktree_dir);
    crate::process::clean_environment(&mut command);
    let captured =
        crate::process::capture(&mut command, &run_dir.join("checker"), timeout, cancelled)
            .map_err(|reason| match reason.strip_prefix("unavailable: ") {
                Some(reason) => VerifierError::NotAvailable(reason.into()),
                None => VerifierError::Io(reason),
            })?;
    let out = Output {
        status: captured.status,
        stdout: captured.stdout.into_bytes(),
        stderr: captured.stderr.into_bytes(),
    };
    let expected_crate = match invocation.mode {
        KaniMode::Standalone => Some(KANI_CRATE),
        KaniMode::Cargo => None,
    };
    let worktree_native = crate::checks::external_native_path(worktree_dir);
    let worktree_str = worktree_native.to_string_lossy();
    match fs::symlink_metadata(&report_path) {
        Ok(metadata) if metadata.is_file() => {
            let raw = fs::read_to_string(&report_path).map_err(checker_io)?;
            Ok(classify_kani_export_with_crate(
                &raw,
                out.status.code(),
                &worktree_str,
                target,
                expected_crate,
            ))
        }
        Ok(_) => Ok(no_checker_evidence(
            VerdictStatus::InvalidReport,
            "Kani report is not a regular file",
        )),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(no_checker_evidence(
            VerdictStatus::Inconclusive,
            format!(
                "Kani produced no report (exit {:?}): {}",
                out.status.code(),
                checker_diagnostic(&out),
            ),
        )),
        Err(error) => Err(checker_io(error)),
    }
}

fn checker_diagnostic(out: &Output) -> String {
    let stderr = String::from_utf8_lossy(&out.stderr);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let output = if stderr.trim().is_empty() {
        &stdout
    } else {
        &stderr
    };
    output.trim().chars().take(1024).collect()
}

fn checker_io(error: std::io::Error) -> VerifierError {
    VerifierError::Io(error.to_string())
}

fn canonical_path(path: &Path) -> Result<PathBuf, VerifierError> {
    path.canonicalize()
        .map_err(|error| VerifierError::Io(format!("{}: {error}", path.display())))
}

fn path_arg(path: &Path) -> Result<&str, VerifierError> {
    path.to_str()
        .ok_or_else(|| VerifierError::Io("checker path is not UTF-8".to_string()))
}

pub(crate) fn independent_checker_file(
    path: &Path,
    worktree_dir: &Path,
    role: &str,
) -> Result<PathBuf, VerifierError> {
    if path.is_absolute() {
        let canonical = path.canonicalize().map_err(|error| {
            VerifierError::NotAvailable(format!("{role} {}: {error}", path.display()))
        })?;
        if canonical.is_file() && !canonical.starts_with(worktree_dir) {
            return Ok(canonical);
        }
    }
    Err(VerifierError::NotAvailable(format!(
        "{role} must be an absolute path to a regular file outside the candidate worktree"
    )))
}

fn configured_checker_path(variable: &str, worktree_dir: &Path) -> Result<PathBuf, VerifierError> {
    let path = env::var_os(variable)
        .ok_or_else(|| VerifierError::NotAvailable(format!("{variable} is unset")))?;
    independent_checker_file(Path::new(&path), worktree_dir, variable)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checker_files_require_independent_absolute_paths() {
        let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        let worktree = canonical_path(&manifest_dir.join("src")).unwrap();
        assert!(independent_checker_file(Path::new("Cargo.toml"), &worktree, "checker").is_err());
        assert!(
            independent_checker_file(&worktree.join("verifiers.rs"), &worktree, "checker").is_err()
        );
        let independent = manifest_dir.join("Cargo.toml");
        assert_eq!(
            independent_checker_file(&independent, &worktree, "checker").unwrap(),
            canonical_path(&independent).unwrap(),
        );
    }

    #[test]
    fn rust_scanner_ignores_comments_and_strings_but_catches_smuggled_code() {
        let clean = r##"
// kani::assume(false); kani::stub(a, b);
/* nested /* kani::assume(false) */ still comment: kani::should_panic */
pub fn msg<'a, 'b>(_a: &'a str, _b: &'b str) -> &'static str {
    let _s = "kani::assume(false) \" kani::stub";
    let _r = r#"kani::should_panic and kani::assume(false)"#;
    let _c = '"';
    "ok"
}
"##;
        assert!(hygiene_lint_rust("src/clean.rs", clean).is_clean());

        let smuggled = "/* harmless /* nested */ */ kani::assume(false);\n\
                        let s = \"verity:trusted-assume\"; kani::assume(x > 0);\n";
        let report = hygiene_lint_rust("src/smuggled.rs", smuggled);
        assert_eq!(report.violations.len(), 2);
        assert_eq!(report.violations[0].line, 1);
        assert_eq!(report.violations[0].rule, "unreviewed-kani-assume");
        assert_eq!(report.violations[1].line, 2);
        assert_eq!(report.violations[1].rule, "unreviewed-kani-assume");
    }

    #[test]
    fn lean_scanner_ignores_nested_comments_and_strings_but_catches_smuggling() {
        let clean = r#"
-- sorry axiom partial def
/- outer /- inner sorry -/ still comment: unsafe native_decide -/
def note : String := "sorry and partial def"
"#;
        assert!(hygiene_lint_lean("Spec.lean", clean).is_clean());

        let smuggled = "/- ok /- nested -/ -/ sorry\n\
                        partial /- gap -/ def loop (n : Nat) : Nat := loop n\n";
        let report = hygiene_lint_lean("Bad.lean", smuggled);
        assert_eq!(report.violations.len(), 2);
        assert_eq!(report.violations[0].line, 1);
        assert_eq!(report.violations[0].rule, "no-sorry");
        assert_eq!(report.violations[1].line, 2);
        assert_eq!(report.violations[1].rule, "no-partial");
    }

    #[test]
    fn hygiene_lint_rust_catches_whitespace_split_and_imported_assume() {
        let split_src = "fn harness() {
    kani :: assume(false);
}
";
        let split_report = hygiene_lint_rust("src/split.rs", split_src);
        assert_eq!(split_report.violations.len(), 1);
        assert_eq!(split_report.violations[0].rule, "unreviewed-kani-assume");
        assert_eq!(split_report.violations[0].line, 2);

        let imported_src = "use kani::assume;
fn harness() {
    assume(false);
}
";
        let imported_report = hygiene_lint_rust("src/imported.rs", imported_src);
        assert_eq!(imported_report.violations.len(), 2);
        assert_eq!(imported_report.violations[0].rule, "no-kani-assume-import");
        assert_eq!(imported_report.violations[1].rule, "unreviewed-kani-assume");
        assert_eq!(imported_report.violations[1].line, 3);

        let grouped_import_src = "use kani::{any, assume};
fn harness() {
    let _x: u8 = any();
    assume(false);
}
";
        let grouped_report = hygiene_lint_rust("src/grouped.rs", grouped_import_src);
        assert_eq!(grouped_report.violations.len(), 2);
        assert_eq!(grouped_report.violations[0].rule, "no-kani-assume-import");
        assert_eq!(grouped_report.violations[1].rule, "unreviewed-kani-assume");
        assert_eq!(grouped_report.violations[1].line, 4);
    }

    #[test]
    fn hygiene_rejects_aliases_multiline_tokens_and_worker_trust_comments() {
        for source in [
            "fn required() { kani::\nassume\n(false); }",
            "use kani::assume as restrict; fn required() { restrict(false); }",
            "use kani::assume; fn required() { let restrict = assume; restrict(false); }",
            "use kani as k; fn required() { k::assume(false); }",
            "use kani as k; use k as alias; fn required() { alias::assume(false); }",
            "use kani::{self as k, any}; fn required() { k::assume(false); }",
            "pub use kani::assume as restrict;",
            "pub use kani::*;",
            "fn required() { kani::r#assume(false); }",
            "fn required() { kani::assume(false); } // verity:trusted-assume",
            "#[kani::\nstub(real, fake)] fn required() {}",
            "#[kani::\nshould_panic] fn required() {}",
            "use kani as k; #[k::stub(real, fake)] fn required() {}",
            "use kani::{stub as s}; #[s(real, fake)] fn required() {}",
        ] {
            assert!(
                !hygiene_lint_rust("proof.rs", source).is_clean(),
                "{source}"
            );
        }
        assert!(hygiene_lint_rust(
            "proof.rs",
            "// kani::assume(false)\nfn required() { let _ = \"kani::assume(false)\"; }"
        )
        .is_clean());
    }

    #[test]
    fn formal_hygiene_uses_tokens_across_lines_without_matching_substrings() {
        for source in [
            "verus! { proof fn required() { assume /* gap */ (false); } }",
            "verus! { #[verifier ::\n external] proof fn required() {} }",
            "verus! { #[verifier::\n external_body] proof fn required() {} }",
            "verus! { proof fn required() { r#assume(false); } }",
        ] {
            assert!(
                !hygiene_lint_verus("proof.rs", source).is_clean(),
                "{source}"
            );
        }
        assert!(hygiene_lint_verus(
            "proof.rs",
            "fn reassume() { let _ = \"assume(false)\"; } // verifier::external\n"
        )
        .is_clean());
        for source in [
            "axiom\n bad : False",
            "partial\n def required : Nat := required",
            "@[\n implemented_by fake]\ndef required := 1",
            "unsafe\n def required : Nat := 1",
        ] {
            assert!(
                !hygiene_lint_lean("Proof.lean", source).is_clean(),
                "{source}"
            );
        }
        assert!(
            hygiene_lint_lean("Proof.lean", "theorem not_sorry : True := True.intro\n").is_clean()
        );
    }

    #[test]
    fn kani_invocation_selects_cargo_or_standalone_mode() {
        let base = env::temp_dir().join(format!("verity-kani-inv-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let wt = base.join("wt");
        let bin_dir = base.join("bin");
        fs::create_dir_all(wt.join("src")).unwrap();
        fs::create_dir_all(&bin_dir).unwrap();
        fs::write(wt.join("Cargo.toml"), "[package]\nname = \"demo\"\n").unwrap();
        let src_file = wt.join("src/lib.rs");
        fs::write(&src_file, "#[kani::proof] fn verify_ok() {}\n").unwrap();
        let root_file = wt.join("proof.rs");
        fs::write(&root_file, "#[kani::proof] fn verify_ok() {}\n").unwrap();
        let fake_cargo = bin_dir.join("cargo");
        fs::write(&fake_cargo, "#!/bin/sh\n").unwrap();

        let run_dir = wt.join(".verity-kani-0");
        let report_path = run_dir.join("report.json");
        let src_target = KaniTarget {
            name: "verify_ok".to_string(),
            source: RelPath::parse("src/lib.rs").unwrap(),
            line: 1,
            probes: Vec::new(),
        };
        let root_target = KaniTarget {
            name: "verify_ok".to_string(),
            source: RelPath::parse("proof.rs").unwrap(),
            line: 1,
            probes: Vec::new(),
        };

        // 1. Standalone kani without VERITY_CARGO_KANI uses standalone mode.
        let standalone = build_kani_invocation(
            &wt,
            &src_file,
            &run_dir,
            &report_path,
            &src_target,
            Path::new("/usr/local/bin/kani"),
            None,
        )
        .unwrap();
        assert_eq!(standalone.mode, KaniMode::Standalone);
        assert!(standalone.args.contains(&"--crate-name".to_string()));
        assert!(standalone
            .args
            .contains(&src_file.to_string_lossy().into_owned()));

        // 2. cargo-kani binary with Cargo.toml and src/ proof selects Cargo mode.
        let cargo_bin = build_kani_invocation(
            &wt,
            &src_file,
            &run_dir,
            &report_path,
            &src_target,
            Path::new("/usr/local/bin/cargo-kani"),
            None,
        )
        .unwrap();
        assert_eq!(cargo_bin.mode, KaniMode::Cargo);
        assert_eq!(
            cargo_bin.program,
            PathBuf::from("/usr/local/bin/cargo-kani")
        );
        assert!(cargo_bin.args.contains(&"--manifest-path".to_string()));
        assert!(!cargo_bin.args.contains(&"--crate-name".to_string()));
        assert!(!cargo_bin.args.contains(&"kani".to_string()));

        // 3. VERITY_CARGO_KANI pointing at cargo prepends `kani` subcommand.
        let cargo_env = build_kani_invocation(
            &wt,
            &src_file,
            &run_dir,
            &report_path,
            &src_target,
            Path::new("/usr/local/bin/kani"),
            Some(fake_cargo.to_str().unwrap()),
        )
        .unwrap();
        assert_eq!(cargo_env.mode, KaniMode::Cargo);
        assert_eq!(cargo_env.args.first().map(String::as_str), Some("kani"));
        assert!(cargo_env.args.contains(&"--manifest-path".to_string()));

        // 3b. Non-absolute VERITY_CARGO_KANI is rejected rather than falling back to bare `cargo`.
        let non_abs = build_kani_invocation(
            &wt,
            &src_file,
            &run_dir,
            &report_path,
            &src_target,
            Path::new("/usr/local/bin/kani"),
            Some("cargo"),
        );
        assert!(non_abs.is_err());

        // 4. Proof outside src/ stays in standalone mode even with cargo-kani.
        let outside_src = build_kani_invocation(
            &wt,
            &root_file,
            &run_dir,
            &report_path,
            &root_target,
            Path::new("/usr/local/bin/cargo-kani"),
            Some("1"),
        )
        .unwrap();
        assert_eq!(outside_src.mode, KaniMode::Standalone);

        // 5. Repo without Cargo.toml stays in standalone mode.
        fs::remove_file(wt.join("Cargo.toml")).unwrap();
        let no_manifest = build_kani_invocation(
            &wt,
            &src_file,
            &run_dir,
            &report_path,
            &src_target,
            Path::new("/usr/local/bin/cargo-kani"),
            Some("1"),
        )
        .unwrap();
        assert_eq!(no_manifest.mode, KaniMode::Standalone);

        let _ = fs::remove_dir_all(&base);
    }
}
