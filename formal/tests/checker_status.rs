use verity_core::check_policy::{validate_tlc, validate_verus};

#[test]
fn successful_checker_reports_require_a_successful_process_exit() {
    for report in [
        "verification results:: 1 verified, 0 errors",
        "verification results:: 9 verified, 0 errors (partial verification with `--verify-*`)",
    ] {
        assert!(validate_verus(report, true).is_ok());
        assert!(validate_verus(report, false).is_err());
    }

    for report in [
        "Model checking completed. No error has been found.\n2 states generated, 1 distinct states found",
        "Model checking completed. No error has been found.\n42 states generated, 9 distinct states found",
    ] {
        assert!(validate_tlc(report, true).is_ok());
        assert!(validate_tlc(report, false).is_err());
    }
}
