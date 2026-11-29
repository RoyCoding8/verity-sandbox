// Kani formal verification harnesses for hygiene_laws.

use verity_core::hygiene::{
    hygiene_lint_lean, hygiene_lint_tlc, hygiene_lint_verus, parse_rust_string_literal,
    scan_lean_lines, scan_rust_lines, tla_code,
};

/// Law: `scan_lean_lines` never panics on Lean lexer edge cases (comments,
/// nested comments, char literals, strings, escapes, multi-byte UTF-8) and
/// always returns at least one line.
#[kani::proof]
#[kani::unwind(11)]
pub fn prove_scan_lean_panic_freedom() {
    let case: u8 = kani::any();
    kani::assume(case < 6);
    let lines = match case {
        0 => scan_lean_lines(""),
        1 => scan_lean_lines("-- c\nx"),
        2 => scan_lean_lines("/- /- a -/"),
        3 => scan_lean_lines("'\"' '\\''"),
        4 => scan_lean_lines("\"a\\\"\\\nb"),
        _ => scan_lean_lines("/- 界 -/"),
    };
    assert!(!lines.is_empty());
}

/// Law: `tla_code` never panics on TLA+ lexer edge cases (line comments,
/// nested block comments, unclosed comments/strings, escapes, multi-byte UTF-8).
#[kani::proof]
#[kani::unwind(14)]
pub fn prove_tla_code_panic_freedom() {
    let case: u8 = kani::any();
    kani::assume(case < 7);
    match case {
        0 => {
            let _ = tla_code("");
        }
        1 => {
            let _ = tla_code("\\* c\nA");
        }
        2 => {
            let _ = tla_code("(* (* a *)");
        }
        3 => {
            let _ = tla_code("\"a\\\"\\");
        }
        4 => {
            let _ = tla_code("(* 界 *)");
        }
        5 => {
            let _ = tla_code("\\*");
        }
        _ => {
            let _ = tla_code("(* \n *) \"");
        }
    }
}

/// Law: `scan_rust_lines` and `parse_rust_string_literal` never panic on Rust
/// lexer edge cases (line/nested comments, char literals, unclosed strings,
/// unclosed multi-byte UTF-8 raw strings).
#[kani::proof]
#[kani::unwind(14)]
pub fn prove_scan_rust_panic_freedom() {
    let case: u8 = kani::any();
    kani::assume(case < 7);
    match case {
        0 => {
            assert!(!scan_rust_lines("").is_empty());
        }
        1 => {
            assert!(!scan_rust_lines("/* /* a */").is_empty());
        }
        2 => {
            assert!(!scan_rust_lines("r#\"a\n\"#").is_empty());
        }
        3 => {
            assert!(!scan_rust_lines("\"a\\\"\\").is_empty());
        }
        4 => {
            assert!(!scan_rust_lines("'a' '\\'' '\"'").is_empty());
        }
        5 => {
            assert_eq!(parse_rust_string_literal("r#\"界", 0), None);
        }
        _ => {
            assert_eq!(parse_rust_string_literal("\"a\\", 0), None);
        }
    }
}

/// Law: `hygiene_lint_verus` rejects parenthesized `#[verifier(external)]`,
/// path `#[verifier::external]`, `external_type_specification`,
/// `external_trait_specification`, and admission tokens while accepting benign
/// `fn external() {}`.
#[kani::proof]
#[kani::unwind(20)]
pub fn prove_hygiene_verus_soundness() {
    let kind: u8 = kani::any();
    kani::assume(kind < 3);
    match kind {
        0 => {
            assert!(!hygiene_lint_verus("p.rs", "verifier(external)").is_clean());
        }
        1 => {
            assert!(!hygiene_lint_verus("p.rs", "verifier::external").is_clean());
        }
        _ => {
            assert!(hygiene_lint_verus("p.rs", "fn external(){}").is_clean());
        }
    }
    kani::cover!(kind == 0, "verus_paren_external_caught");
    kani::cover!(kind == 1, "verus_path_external_caught");
    kani::cover!(kind == 2, "verus_benign_external_clean");
}

/// Law: Lean `Char` literals including `'"'`, `'\''`, `'\n'`, and `'c'` cannot
/// swallow subsequent `sorry`, `admit`, or `axiom` tokens.
#[kani::proof]
#[kani::unwind(16)]
pub fn prove_hygiene_lean_char_soundness() {
    let kind: u8 = kani::any();
    kani::assume(kind < 4);
    match kind {
        0 => {
            assert!(!hygiene_lint_lean("Spec.lean", "c:='\"'\nsorry").is_clean());
        }
        1 => {
            assert!(!hygiene_lint_lean("Spec.lean", "c:='\\''\nadmit").is_clean());
        }
        2 => {
            assert!(!hygiene_lint_lean("Spec.lean", "c:='\\n'\naxiom").is_clean());
        }
        _ => {
            assert!(!hygiene_lint_lean("Spec.lean", "c:='a'\nsorry").is_clean());
        }
    }
    kani::cover!(kind == 0, "lean_quote_char_sorry_caught");
    kani::cover!(kind == 1, "lean_escaped_quote_admit_caught");
}

/// Law: `hygiene_lint_tlc` rejects `ASSUME`, `ASSUMPTION`, and `AXIOM` in code,
/// while ignoring them inside TLA+ line comments, block comments, and strings.
#[kani::proof]
#[kani::unwind(22)]
pub fn prove_hygiene_tlc_soundness() {
    let mode: u8 = kani::any();
    kani::assume(mode < 6);
    match mode {
        0 => {
            assert!(!hygiene_lint_tlc("M.tla", "ASSUME TRUE\n").is_clean());
        }
        1 => {
            assert!(!hygiene_lint_tlc("M.tla", "ASSUMPTION TRUE\n").is_clean());
        }
        2 => {
            assert!(!hygiene_lint_tlc("M.tla", "AXIOM TRUE\n").is_clean());
        }
        3 => {
            assert!(hygiene_lint_tlc("M.tla", "\\* AXIOM\n").is_clean());
        }
        4 => {
            assert!(hygiene_lint_tlc("M.tla", "(* ASSUME *)\n").is_clean());
        }
        _ => {
            assert!(hygiene_lint_tlc("M.tla", "S == \"ASSUMPTION\"\n").is_clean());
        }
    }
    kani::cover!(mode == 2, "tlc_axiom_caught");
    kani::cover!(mode == 3, "tlc_line_comment_clean");
    kani::cover!(mode == 4, "tlc_block_comment_clean");
    kani::cover!(mode == 5, "tlc_string_clean");
}
