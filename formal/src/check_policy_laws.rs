// Kani formal verification harnesses for check_policy_laws.

use verity_core::check_policy::{accept_counts_core, validate_tlc, validate_verus};
use verity_core::delegation::{
    resolve_delegation_outcome, AbortSignal, CheckingOutcome, Lifecycle, ModeKind,
};

/// Law: `accept_counts_core` accepts if and only if process succeeded, at least
/// one test executed, zero failed, and zero were skipped.
#[kani::proof]
pub fn prove_accept_counts_and_policy_laws() {
    let executed: usize = kani::any();
    let failed: usize = kani::any();
    let skipped: usize = kani::any();
    let success: bool = kani::any();

    let accepted = accept_counts_core(executed, failed, skipped, success);
    let expected = success && executed > 0 && failed == 0 && skipped == 0;
    assert_eq!(accepted, expected);

    kani::cover!(accepted, "accept_counts_pass");
    kani::cover!(!accepted && !success, "accept_counts_process_fail");
    kani::cover!(
        !accepted && success && executed == 0,
        "accept_counts_zero_executed"
    );
    kani::cover!(!accepted && success && failed > 0, "accept_counts_failed");
    kani::cover!(!accepted && success && skipped > 0, "accept_counts_skipped");
}

/// A successful TLC report cannot override a failed process status.
#[kani::proof]
#[kani::unwind(56)]
pub fn prove_tlc_exit_status_gate() {
    const REPORT: &str =
        "Model checking completed. No error has been found.\n1 distinct states found";
    let success: bool = kani::any();
    assert_eq!(validate_tlc(REPORT, success).is_ok(), success);
    kani::cover!(!success, "tlc_success_summary_with_failed_exit");
}

/// Both successful Verus report formats depend on a successful process status.
#[kani::proof]
#[kani::unwind(18)]
pub fn prove_verus_exit_status_gate() {
    const REPORT: &str = "verification results:: 1 verified, 0 errors";
    const PARTIAL: &str =
        "verification results:: 9 verified, 0 errors (partial verification with `--verify-*`)";
    let success: bool = kani::any();
    assert_eq!(validate_verus(REPORT, success).is_ok(), success);
    assert_eq!(validate_verus(PARTIAL, success).is_ok(), success);
    kani::cover!(!success, "verus_success_summary_with_failed_exit");
}

/// Law: `resolve_delegation_outcome` honors the selected abort signal before applying fail-closed checking for `Tested`/`Formal`,
/// and `NotChecked` for `Audit`/`Unchecked` over all `AbortSignal × ModeKind × bool × bool`.
#[kani::proof]
pub fn prove_delegation_outcome_laws() {
    let abort_idx: u8 = kani::any();
    let mode_idx: u8 = kani::any();
    kani::assume(abort_idx < 3 && mode_idx < 4);
    let abort = match abort_idx {
        0 => AbortSignal::None,
        1 => AbortSignal::Cancelled,
        _ => AbortSignal::TimedOut,
    };
    let mode = match mode_idx {
        0 => ModeKind::Audit,
        1 => ModeKind::Unchecked,
        2 => ModeKind::Tested,
        _ => ModeKind::Formal,
    };
    let worker_ok: bool = kani::any();
    let checks_passed: bool = kani::any();

    let (lifecycle, checking) = resolve_delegation_outcome(abort, mode, worker_ok, checks_passed);
    let checked_mode = matches!(mode, ModeKind::Tested | ModeKind::Formal);

    match abort {
        AbortSignal::Cancelled => assert_eq!(lifecycle, Lifecycle::Cancelled),
        AbortSignal::TimedOut => assert_eq!(lifecycle, Lifecycle::TimedOut),
        AbortSignal::None => {
            let expected_completed = worker_ok && (!checked_mode || checks_passed);
            assert_eq!(lifecycle == Lifecycle::Completed, expected_completed);
            assert_eq!(lifecycle == Lifecycle::Failed, !expected_completed);
        }
    }

    if checked_mode {
        let should_pass = abort == AbortSignal::None && worker_ok && checks_passed;
        assert_eq!(checking == CheckingOutcome::Passed, should_pass);
        assert_eq!(checking == CheckingOutcome::Failed, !should_pass);
    } else {
        assert_eq!(checking, CheckingOutcome::NotChecked);
    }

    kani::cover!(lifecycle == Lifecycle::Cancelled, "delegation_cancelled");
    kani::cover!(lifecycle == Lifecycle::TimedOut, "delegation_timed_out");
    kani::cover!(
        checked_mode && checking == CheckingOutcome::Passed,
        "delegation_checked_pass"
    );
    kani::cover!(
        checked_mode && checking == CheckingOutcome::Failed,
        "delegation_checked_fail"
    );
    kani::cover!(
        !checked_mode && checking == CheckingOutcome::NotChecked,
        "delegation_unchecked_mode"
    );
}
