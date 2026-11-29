use verity_core::{
    can_approve_gate_core, classify_kani_core, CheckKind, CheckStatus, GateError, KaniCheckRef,
    VerdictReason, VerdictStatus,
};

fn any_check_ref() -> KaniCheckRef<'static> {
    let kinds = [CheckKind::Assertion, CheckKind::Cover, CheckKind::Safety];
    let statuses = [
        CheckStatus::Success,
        CheckStatus::Failure,
        CheckStatus::Unreachable,
        CheckStatus::Undetermined,
        CheckStatus::Satisfied,
        CheckStatus::Unsatisfiable,
    ];
    let names = ["p", "c", "other"];
    let kind: usize = kani::any();
    let status: usize = kani::any();
    let name: usize = kani::any();
    kani::assume(kind < kinds.len() && status < statuses.len() && name < names.len());
    KaniCheckRef {
        kind: kinds[kind],
        description: names[name],
        status: statuses[status],
    }
}

/// All report flags and lists of up to three checks and two required probes.
/// Check names range over the two required names and one unmatched name.
#[kani::proof]
#[kani::unwind(5)]
pub fn prove_verdict_and_hygiene_gate() {
    let checks_buf = [any_check_ref(), any_check_ref(), any_check_ref()];
    let len: usize = kani::any();
    kani::assume(len <= checks_buf.len());
    let checks = &checks_buf[..len];
    let probe_names = [
        if kani::any() { "p" } else { "c" },
        if kani::any() { "p" } else { "c" },
    ];
    let probe_count: usize = kani::any();
    kani::assume(probe_count <= probe_names.len());
    let expected_probes = &probe_names[..probe_count];
    let named: bool = kani::any();
    let should_panic: bool = kani::any();
    let solver_error: bool = kani::any();
    let hygiene_violations: usize = kani::any();
    let verdict = classify_kani_core(named, should_panic, solver_error, checks, expected_probes);
    let gate = can_approve_gate_core(hygiene_violations, verdict.status);

    let successes = checks
        .iter()
        .filter(|check| {
            matches!(check.kind, CheckKind::Assertion | CheckKind::Safety)
                && check.status == CheckStatus::Success
        })
        .count();
    let all_checks_acceptable = checks.iter().all(|check| {
        matches!(
            (check.kind, check.status),
            (
                CheckKind::Assertion | CheckKind::Safety,
                CheckStatus::Success
            ) | (CheckKind::Safety, CheckStatus::Unreachable)
                | (CheckKind::Cover, CheckStatus::Satisfied)
        )
    });
    let unique_expected_covers = expected_probes.iter().all(|expected| {
        checks
            .iter()
            .filter(|check| check.kind == CheckKind::Cover && check.description == *expected)
            .count()
            == 1
    });
    let metadata_valid = named && !should_panic && !solver_error;
    let should_pass =
        metadata_valid && successes > 0 && all_checks_acceptable && unique_expected_covers;
    assert_eq!(verdict.status == VerdictStatus::Pass, should_pass);

    let first_failure = checks.iter().position(|check| {
        matches!(check.kind, CheckKind::Assertion | CheckKind::Safety)
            && check.status == CheckStatus::Failure
    });
    if !named || should_panic {
        assert_eq!(verdict.status, VerdictStatus::InvalidReport);
        assert_eq!(verdict.reason, VerdictReason::InvalidMetadataOrShouldPanic);
    } else if solver_error {
        assert_eq!(verdict.status, VerdictStatus::Inconclusive);
        assert_eq!(verdict.reason, VerdictReason::SolverError);
    } else if let Some(check_index) = first_failure {
        assert_eq!(verdict.status, VerdictStatus::Counterexample);
        assert_eq!(verdict.reason, VerdictReason::CheckFailed { check_index });
    } else if all_checks_acceptable && !unique_expected_covers && successes > 0 {
        assert_eq!(verdict.status, VerdictStatus::InvalidReport);
        assert!(matches!(
            verdict.reason,
            VerdictReason::ProbeMatchCountMismatch { .. }
        ));
    }
    if should_pass {
        assert_eq!(verdict.checks_passed, successes);
        assert_eq!(verdict.probes_satisfied, probe_count);
        assert_eq!(verdict.reason, VerdictReason::AllPassed);
    }

    if hygiene_violations > 0 {
        assert_eq!(gate, Err(GateError::HygieneFailed(hygiene_violations)));
    } else if should_pass {
        assert_eq!(gate, Ok(()));
    } else {
        assert_eq!(gate, Err(GateError::VerdictNotPass(verdict.status)));
    }

    kani::cover!(
        gate.is_ok() && probe_count == 2 && probe_names[0] != probe_names[1],
        "gate_accept_two_distinct_probes"
    );
    kani::cover!(
        metadata_valid && len == 0 && verdict.status == VerdictStatus::InvalidReport,
        "vacuous_empty_rejected"
    );
    kani::cover!(
        matches!(verdict.reason, VerdictReason::CoverUnsatisfied { .. }),
        "cover_unsatisfied_rejected"
    );
    kani::cover!(
        successes > 0 && matches!(verdict.reason, VerdictReason::CheckFailed { .. }),
        "failure_overrides_pass"
    );
    kani::cover!(
        matches!(verdict.reason, VerdictReason::AssertionUnreachable { .. }),
        "unreachable_assertion_rejected"
    );
    kani::cover!(
        matches!(
            verdict.reason,
            VerdictReason::ProbeMatchCountMismatch {
                matched_count: 0,
                ..
            }
        ) && successes > 0,
        "missing_required_probe_rejected"
    );
    kani::cover!(
        matches!(
            verdict.reason,
            VerdictReason::ProbeMatchCountMismatch {
                matched_count: 2,
                ..
            }
        ) && successes > 0,
        "duplicate_required_probe_rejected"
    );
    kani::cover!(
        matches!(gate, Err(GateError::HygieneFailed(_))) && should_pass,
        "gate_hygiene_reject_reachable"
    );
}
