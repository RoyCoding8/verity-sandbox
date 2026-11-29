// Kani formal verification harnesses for check_policy_laws.

use verity_core::check_policy::{
    accept_counts_core, validate_lean_axioms, validate_tlc, validate_verus,
};
use verity_core::delegation::Obligation;

/// Law: `accept_counts_core` accepts if and only if process succeeded, at least
/// one test executed, zero failed, and zero were skipped. Policy validators
/// never accept a failed process status.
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

    assert!(validate_verus("ok", false).is_err());
    assert!(validate_tlc("ok", false).is_err());
}

/// Law: `validate_lean_axioms` always rejects `sorryAx` even if `sorryAx` is
/// placed in the allowlist, and accepts a non-sorry axiom iff it is allowlisted.
#[kani::proof]
#[kani::unwind(16)]
pub fn prove_validate_lean_axioms_sorry_rejected() {
    let obligations = [Obligation {
        name: String::from("r"),
        statement: String::from("T"),
    }];
    let mode: u8 = kani::any();
    kani::assume(mode < 4);
    match mode {
        0 => {
            assert!(validate_lean_axioms("'r' [sorryAx]", &obligations, &[]).is_err());
        }
        1 => {
            let allowed = [String::from("sorryAx")];
            assert!(validate_lean_axioms("'r' [sorryAx]", &obligations, &allowed).is_err());
        }
        2 => {
            let allowed = [String::from("C")];
            assert!(validate_lean_axioms("'r' [C]", &obligations, &allowed).is_ok());
        }
        _ => {
            assert!(validate_lean_axioms("'r' [C]", &obligations, &[]).is_err());
        }
    }
    kani::cover!(mode == 1, "sorry_allowlisted_still_rejected");
    kani::cover!(mode == 2, "axiom_allowlisted_accepted");
    kani::cover!(mode == 3, "axiom_not_allowlisted_rejected");
}
