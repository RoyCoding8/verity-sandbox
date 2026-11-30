#[cfg(verus_only)]
use self::proof::approval_law;
use crate::hygiene::{hygiene_lint_lean, hygiene_lint_rust};
use crate::json::{escape_json_string, parse_json, JsonValue};
use crate::mcp::MAX_SAFE_JSONRPC_ID;
use crate::types::{CommitOid, RelPath, SpecDigest, TaskId, VerifierKind};
use crate::verdict::{
    can_approve_gate_core, CheckerVerdict, GateError, HygieneReport, HygieneViolation,
    VerdictStatus,
};
#[cfg(verus_only)]
use vstd::prelude::*;
#[cfg(verus_only)]
pub(crate) mod proof;

#[cfg_attr(verus_only, verus_verify)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpecHandoff {
    pub candidate_commit: CommitOid,
    pub changed_paths: Vec<RelPath>,
    pub extracted_spec: String,
    pub back_translation: Option<String>,
    pub hygiene: HygieneReport,
    pub verdict: CheckerVerdict,
    pub spec_digest: SpecDigest,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersistedHandoff {
    pub task_id: TaskId,
    pub base_commit: CommitOid,
    pub verifier: VerifierKind,
    pub handoff: SpecHandoff,
}

#[cfg_attr(verus_only, verus_verify)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandoffApprovalError {
    DigestMismatch,
    Gate(GateError),
}

#[cfg_attr(verus_only, verus_spec(result =>
    ensures approval_law(
        expected_digest, approved_digest, hygiene_violations as nat, verdict_status, result,
    ),
))]
pub fn can_approve_with_digest_core(
    expected_digest: SpecDigest,
    approved_digest: SpecDigest,
    hygiene_violations: usize,
    verdict_status: VerdictStatus,
) -> Result<(), HandoffApprovalError> {
    if expected_digest.as_bytes() != approved_digest.as_bytes() {
        return Err(HandoffApprovalError::DigestMismatch);
    }
    match can_approve_gate_core(hygiene_violations, verdict_status) {
        Ok(()) => Ok(()),
        Err(error) => Err(HandoffApprovalError::Gate(error)),
    }
}

#[cfg_attr(verus_only, verus_spec(result =>
    ensures approval_law(
        handoff.spec_digest, *approved_digest, handoff.hygiene.violations@.len(),
        handoff.verdict.status, result,
    ),
))]
pub fn can_approve_with_digest(
    handoff: &SpecHandoff,
    approved_digest: &SpecDigest,
) -> Result<(), HandoffApprovalError> {
    can_approve_with_digest_core(
        handoff.spec_digest,
        *approved_digest,
        handoff.hygiene.violations.len(),
        handoff.verdict.status,
    )
}

/// Extracts ONLY formal definitions, public signatures, contracts, assume/unwind
/// lines, and reachability probes from changed files so the main agent reviews
/// the trust boundary without loading proof scripts or full implementation bodies.
pub fn extract_spec_only(verifier: VerifierKind, files: &[(RelPath, String)]) -> String {
    let mut sections = Vec::new();
    for (rel, content) in files {
        let mut kept = Vec::new();
        for (idx, line) in content.lines().enumerate() {
            let trimmed = line.trim();
            let include = match verifier {
                VerifierKind::RustKani => {
                    trimmed.starts_with("pub fn ")
                        || trimmed.starts_with("pub struct ")
                        || trimmed.starts_with("pub enum ")
                        || trimmed.starts_with("#[kani::")
                        || trimmed.contains("kani::assume(")
                        || trimmed.contains("kani::cover!(")
                        || trimmed.starts_with("assert!(")
                        || trimmed.starts_with("assert_eq!(")
                }
                VerifierKind::Lean4Comparator => {
                    trimmed.starts_with("structure ")
                        || trimmed.starts_with("inductive ")
                        || trimmed.starts_with("theorem ")
                        || trimmed.starts_with("lemma ")
                        || trimmed.starts_with("def ")
                        || trimmed.starts_with("axiom ")
                }
            };
            if include {
                let sanitized = match verifier {
                    VerifierKind::Lean4Comparator => {
                        if let Some(pos) = trimmed.find(":= by") {
                            trimmed[..pos].trim_end().to_string()
                        } else {
                            trimmed.to_string()
                        }
                    }
                    VerifierKind::RustKani => trimmed.to_string(),
                };
                kept.push(format!("{}: {}", idx + 1, sanitized));
            }
        }
        if !kept.is_empty() {
            sections.push(format!("// {}\n{}", rel.as_str(), kept.join("\n")));
        }
    }
    sections.join("\n\n")
}

/// Runs Layer 1 hygiene lints over all changed files, extracts the spec-only view,
/// computes the canonical `SpecDigest`, and returns a `SpecHandoff` bundle.
pub fn build_spec_handoff(
    candidate_commit: CommitOid,
    files: &[(RelPath, String)],
    verifier: VerifierKind,
    verdict: CheckerVerdict,
    back_translation: Option<String>,
) -> SpecHandoff {
    let mut violations = Vec::new();
    let mut changed_paths = Vec::with_capacity(files.len());

    for (rel, src) in files {
        changed_paths.push(rel.clone());
        let report = match verifier {
            VerifierKind::RustKani => hygiene_lint_rust(rel.as_str(), src),
            VerifierKind::Lean4Comparator => hygiene_lint_lean(rel.as_str(), src),
        };
        violations.extend(report.violations);
    }

    let hygiene = HygieneReport { violations };
    let extracted_spec = extract_spec_only(verifier, files);
    let spec_digest = candidate_spec_digest(
        &candidate_commit,
        verifier,
        &verdict,
        &hygiene,
        &extracted_spec,
    );

    SpecHandoff {
        candidate_commit,
        changed_paths,
        extracted_spec,
        back_translation,
        hygiene,
        verdict,
        spec_digest,
    }
}

pub fn candidate_spec_digest(
    candidate: &CommitOid,
    verifier: VerifierKind,
    verdict: &CheckerVerdict,
    hygiene: &HygieneReport,
    spec: &str,
) -> SpecDigest {
    SpecDigest::of_spec(&format!(
        "verity-handoff-v3\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{spec}",
        candidate.as_str(),
        verifier_kind_str(verifier),
        verdict_status_str(verdict.status),
        verdict.checks_passed,
        verdict.probes_satisfied,
        hygiene.is_clean(),
        hygiene.violations.len(),
    ))
}

pub fn verifier_kind_str(verifier: VerifierKind) -> &'static str {
    match verifier {
        VerifierKind::RustKani => "kani",
        VerifierKind::Lean4Comparator => "lean",
    }
}

pub fn parse_verifier_kind(raw: &str) -> Result<VerifierKind, String> {
    match raw {
        "kani" | "rust-kani" | "rust" => Ok(VerifierKind::RustKani),
        "lean" | "lean4" | "lean4-comparator" => Ok(VerifierKind::Lean4Comparator),
        other => Err(format!(
            "unsupported verifier '{}' (expected 'kani' or 'lean')",
            other
        )),
    }
}

pub fn verdict_status_str(status: VerdictStatus) -> &'static str {
    match status {
        VerdictStatus::Pass => "pass",
        VerdictStatus::Counterexample => "counterexample",
        VerdictStatus::Inconclusive => "inconclusive",
        VerdictStatus::InvalidReport => "invalid_report",
    }
}

pub fn parse_verdict_status(raw: &str) -> Result<VerdictStatus, String> {
    match raw {
        "pass" => Ok(VerdictStatus::Pass),
        "counterexample" => Ok(VerdictStatus::Counterexample),
        "inconclusive" => Ok(VerdictStatus::Inconclusive),
        "invalid_report" => Ok(VerdictStatus::InvalidReport),
        other => Err(format!("unknown verdict status '{}'", other)),
    }
}

/// Serializes a `PersistedHandoff` to deterministic JSON without external deps.
pub fn handoff_to_json(record: &PersistedHandoff) -> String {
    let h = &record.handoff;
    let paths_json: Vec<String> = h
        .changed_paths
        .iter()
        .map(|p| escape_json_string(p.as_str()))
        .collect();
    let violations_json: Vec<String> = h
        .hygiene
        .violations
        .iter()
        .map(|v| {
            format!(
                "{{\"rule\":{},\"path\":{},\"line\":{},\"detail\":{}}}",
                escape_json_string(&v.rule),
                escape_json_string(&v.path),
                v.line,
                escape_json_string(&v.detail)
            )
        })
        .collect();
    let back_translation_json = match &h.back_translation {
        Some(text) => escape_json_string(text),
        None => "null".to_string(),
    };

    format!(
        "{{\"task_id\":{},\"base_commit\":{},\"verifier\":{},\"candidate_commit\":{},\
         \"changed_paths\":[{}],\"extracted_spec\":{},\"back_translation\":{},\
         \"hygiene\":{{\"clean\":{},\"violations\":[{}]}},\
         \"verdict\":{{\"status\":{},\"reason\":{},\"checks_passed\":{},\"probes_satisfied\":{}}},\
         \"spec_digest\":{}}}",
        escape_json_string(record.task_id.as_str()),
        escape_json_string(record.base_commit.as_str()),
        escape_json_string(verifier_kind_str(record.verifier)),
        escape_json_string(h.candidate_commit.as_str()),
        paths_json.join(","),
        escape_json_string(&h.extracted_spec),
        back_translation_json,
        h.hygiene.is_clean(),
        violations_json.join(","),
        escape_json_string(verdict_status_str(h.verdict.status)),
        escape_json_string(&h.verdict.reason),
        h.verdict.checks_passed,
        h.verdict.probes_satisfied,
        escape_json_string(&h.spec_digest.to_hex()),
    )
}

fn require_str<'a>(obj: &'a JsonValue, key: &str) -> Result<&'a str, String> {
    obj.get(key)
        .and_then(|v| v.as_str())
        .ok_or_else(|| format!("missing string field '{}'", key))
}

fn require_usize(obj: &JsonValue, key: &str) -> Result<usize, String> {
    match obj.get(key) {
        Some(JsonValue::Number(n))
            if n.is_finite()
                && *n >= 0.0
                && n.fract() == 0.0
                && *n <= MAX_SAFE_JSONRPC_ID
                && (*n as u64) <= (usize::MAX as u64) =>
        {
            Ok(*n as usize)
        }
        _ => Err(format!("missing or invalid integer field '{}'", key)),
    }
}

pub fn parse_handoff_json(raw: &str) -> Result<PersistedHandoff, String> {
    let root = parse_json(raw).map_err(|e| e.to_string())?;
    let task_id = TaskId::parse(require_str(&root, "task_id")?).map_err(|e| e.to_string())?;
    let base_commit =
        CommitOid::parse(require_str(&root, "base_commit")?).map_err(|e| e.to_string())?;
    let verifier = parse_verifier_kind(require_str(&root, "verifier")?)?;
    let candidate_commit =
        CommitOid::parse(require_str(&root, "candidate_commit")?).map_err(|e| e.to_string())?;

    let paths_arr = root
        .get("changed_paths")
        .and_then(|v| v.as_array())
        .ok_or_else(|| "missing changed_paths array".to_string())?;
    let mut changed_paths = Vec::with_capacity(paths_arr.len());
    for item in paths_arr {
        let s = item
            .as_str()
            .ok_or_else(|| "non-string entry in changed_paths".to_string())?;
        changed_paths.push(RelPath::parse(s).map_err(|e| e.to_string())?);
    }

    let extracted_spec = require_str(&root, "extracted_spec")?.to_string();
    let back_translation = match root.get("back_translation") {
        Some(JsonValue::String(s)) => Some(s.clone()),
        Some(JsonValue::Null) | None => None,
        _ => return Err("invalid back_translation field".into()),
    };

    let hygiene_obj = root
        .get("hygiene")
        .ok_or_else(|| "missing hygiene object".to_string())?;
    let viol_arr = hygiene_obj
        .get("violations")
        .and_then(|v| v.as_array())
        .ok_or_else(|| "missing hygiene.violations array".to_string())?;
    let mut violations = Vec::with_capacity(viol_arr.len());
    for v in viol_arr {
        violations.push(HygieneViolation {
            rule: require_str(v, "rule")?.to_string(),
            path: require_str(v, "path")?.to_string(),
            line: require_usize(v, "line")?,
            detail: require_str(v, "detail")?.to_string(),
        });
    }
    let hygiene = HygieneReport { violations };
    if let Some(clean_val) = hygiene_obj.get("clean").and_then(JsonValue::as_bool) {
        if clean_val != hygiene.is_clean() {
            return Err("handoff hygiene.clean disagrees with hygiene.violations".into());
        }
    }

    let verdict_obj = root
        .get("verdict")
        .ok_or_else(|| "missing verdict object".to_string())?;
    let verdict = CheckerVerdict {
        status: parse_verdict_status(require_str(verdict_obj, "status")?)?,
        reason: require_str(verdict_obj, "reason")?.to_string(),
        checks_passed: require_usize(verdict_obj, "checks_passed")?,
        probes_satisfied: require_usize(verdict_obj, "probes_satisfied")?,
    };

    let spec_digest =
        SpecDigest::parse_hex(require_str(&root, "spec_digest")?).map_err(|e| e.to_string())?;

    if candidate_spec_digest(
        &candidate_commit,
        verifier,
        &verdict,
        &hygiene,
        &extracted_spec,
    ) != spec_digest
    {
        return Err("handoff spec_digest integrity check failed".into());
    }

    Ok(PersistedHandoff {
        task_id,
        base_commit,
        verifier,
        handoff: SpecHandoff {
            candidate_commit,
            changed_paths,
            extracted_spec,
            back_translation,
            hygiene,
            verdict,
            spec_digest,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_oid(ch: char) -> CommitOid {
        CommitOid::parse(&ch.to_string().repeat(40)).expect("valid oid")
    }

    fn sample_verdict() -> CheckerVerdict {
        CheckerVerdict {
            status: VerdictStatus::Pass,
            reason: "all checks passed".into(),
            checks_passed: 3,
            probes_satisfied: 2,
        }
    }

    #[test]
    fn extract_spec_only_filters_kani_and_strips_lean_proof_bodies() {
        let rust_files = vec![(
            RelPath::parse("src/lib.rs").unwrap(),
            "fn private() {}\npub fn ok(x: u8) -> u8 {\n    assert!(x <= 10);\n    kani::cover!(x == 0);\n    x\n}\n".into(),
        )];
        let rust_spec = extract_spec_only(VerifierKind::RustKani, &rust_files);
        assert!(rust_spec.contains("// src/lib.rs"));
        assert!(rust_spec.contains("2: pub fn ok(x: u8) -> u8 {"));
        assert!(rust_spec.contains("3: assert!(x <= 10);"));
        assert!(rust_spec.contains("4: kani::cover!(x == 0);"));
        assert!(!rust_spec.contains("private"));

        let lean_files = vec![(
            RelPath::parse("Spec.lean").unwrap(),
            "theorem add_comm (a b : Nat) : a + b = b + a := by omega\n-- comment\n".into(),
        )];
        let lean_spec = extract_spec_only(VerifierKind::Lean4Comparator, &lean_files);
        assert_eq!(
            lean_spec,
            "// Spec.lean\n1: theorem add_comm (a b : Nat) : a + b = b + a"
        );
    }

    #[test]
    fn handoff_json_round_trips_and_detects_tampering() {
        let files = vec![(
            RelPath::parse("src/lib.rs").unwrap(),
            "pub fn ok() { assert!(true); }\n".into(),
        )];
        let handoff = build_spec_handoff(
            sample_oid('b'),
            &files,
            VerifierKind::RustKani,
            sample_verdict(),
            Some("plain summary".into()),
        );
        let record = PersistedHandoff {
            task_id: TaskId::parse("task-1").unwrap(),
            base_commit: sample_oid('a'),
            verifier: VerifierKind::RustKani,
            handoff,
        };
        let encoded = handoff_to_json(&record);
        let decoded = parse_handoff_json(&encoded).expect("round-trip succeeds");
        assert_eq!(decoded, record);

        let tampered_spec = encoded.replace("assert!(true);", "assert!(false);");
        assert!(parse_handoff_json(&tampered_spec).is_err());

        let tampered_checks = encoded.replace("\"checks_passed\":3", "\"checks_passed\":4");
        assert!(parse_handoff_json(&tampered_checks).is_err());

        let tampered_clean = encoded.replace("\"clean\":true", "\"clean\":false");
        assert!(parse_handoff_json(&tampered_clean).is_err());
    }

    #[test]
    fn parse_handoff_json_rejects_non_integer_and_out_of_range_counts() {
        let files = vec![(
            RelPath::parse("src/lib.rs").unwrap(),
            "pub fn ok() { assert!(true); }\n".into(),
        )];
        let handoff = build_spec_handoff(
            sample_oid('b'),
            &files,
            VerifierKind::RustKani,
            sample_verdict(),
            None,
        );
        let record = PersistedHandoff {
            task_id: TaskId::parse("task-2").unwrap(),
            base_commit: sample_oid('a'),
            verifier: VerifierKind::RustKani,
            handoff,
        };
        let encoded = handoff_to_json(&record);

        for bad in ["1.5", "-1", "9007199254740992", "1e20"] {
            let mutated =
                encoded.replace("\"checks_passed\":3", &format!("\"checks_passed\":{bad}"));
            assert!(
                parse_handoff_json(&mutated).is_err(),
                "expected rejection for checks_passed={bad}"
            );
        }
    }

    #[test]
    fn can_approve_with_digest_enforces_digest_hygiene_and_verdict() {
        let files = vec![(
            RelPath::parse("src/lib.rs").unwrap(),
            "pub fn ok() { assert!(true); }\n".into(),
        )];
        let handoff = build_spec_handoff(
            sample_oid('b'),
            &files,
            VerifierKind::RustKani,
            sample_verdict(),
            None,
        );
        assert_eq!(
            can_approve_with_digest(&handoff, &handoff.spec_digest),
            Ok(())
        );
        let wrong = SpecDigest::of_spec("other");
        assert_eq!(
            can_approve_with_digest(&handoff, &wrong),
            Err(HandoffApprovalError::DigestMismatch)
        );
    }
}
