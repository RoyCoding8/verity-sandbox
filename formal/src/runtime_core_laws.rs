#[cfg(kani)]
use verity_core::git_parse::{
    decide_merge_action, is_regular_git_mode, normalize_branch_ref_bytes,
    raw_diff_header_is_regular, MergeAction, BRANCH_REF_PREFIX,
};
#[cfg(kani)]
use verity_core::json::JsonValue;
#[cfg(kani)]
use verity_core::mcp::{is_valid_jsonrpc_number_id, validate_jsonrpc_id, MAX_SAFE_JSONRPC_ID};
#[cfg(kani)]
use verity_core::pi_wire::check_record_depth_bytes;

/// Exhaustive merge decision truth table + zero-allocation branch ref normalization laws:
/// - `decide_merge_action` returns `AlreadyMerged` iff `candidate_is_ancestor_of_target`.
/// - Otherwise returns `TargetMoved` iff `!target_equals_base`, and `ProceedToMerge` iff `target_equals_base`.
/// - `normalize_branch_ref_bytes` always starts with `"refs/heads/"`, is idempotent,
///   preserves inputs that already start with `"refs/heads/"`, handles empty refs,
///   and returns `None` iff the output buffer is too small.
#[cfg(kani)]
#[kani::proof]
#[kani::unwind(20)]
pub fn prove_merge_decision_and_ref_laws() {
    let is_ancestor: bool = kani::any();
    let target_eq_base: bool = kani::any();
    let action = decide_merge_action(is_ancestor, target_eq_base);

    if is_ancestor {
        assert_eq!(action, MergeAction::AlreadyMerged);
    } else if !target_eq_base {
        assert_eq!(action, MergeAction::TargetMoved);
    } else {
        assert_eq!(action, MergeAction::ProceedToMerge);
    }

    kani::cover!(
        action == MergeAction::AlreadyMerged,
        "merge_already_merged_reachable"
    );
    kani::cover!(
        action == MergeAction::TargetMoved,
        "merge_target_moved_reachable"
    );
    kani::cover!(
        action == MergeAction::ProceedToMerge,
        "merge_proceed_reachable"
    );

    let prefix = BRANCH_REF_PREFIX.as_bytes();
    let already_prefixed: bool = kani::any();
    let suffix_len: usize = kani::any();
    kani::assume(suffix_len <= 2);
    let b0: u8 = kani::any();
    let b1: u8 = kani::any();

    let mut input = [0u8; 16];
    let input_len = if already_prefixed {
        input[..11].copy_from_slice(prefix);
        input[11] = b0;
        input[12] = b1;
        11 + suffix_len
    } else {
        input[0] = b0;
        input[1] = b1;
        suffix_len
    };
    let raw = &input[..input_len];

    let mut buf1 = [0u8; 16];
    let norm = normalize_branch_ref_bytes(raw, &mut buf1).expect("buffer fits");
    assert!(norm.starts_with(prefix));
    if already_prefixed {
        assert_eq!(norm, raw);
    } else {
        assert_eq!(&norm[prefix.len()..], raw);
    }

    // Idempotence law: normalizing an already-normalized ref is a no-op.
    let mut buf2 = [0u8; 16];
    let norm2 = normalize_branch_ref_bytes(norm, &mut buf2).expect("buffer fits");
    assert_eq!(norm2, norm);

    // Small-buffer law: returns None iff buffer capacity is smaller than normalized length.
    let small_len: usize = kani::any();
    kani::assume(small_len <= 16);
    let mut small_buf = [0u8; 16];
    let small_res = normalize_branch_ref_bytes(raw, &mut small_buf[..small_len]);
    let expected_len = if already_prefixed {
        input_len
    } else {
        prefix.len() + input_len
    };
    assert_eq!(small_res.is_some(), small_len >= expected_len);

    kani::cover!(already_prefixed, "ref_already_prefixed_reachable");
    kani::cover!(
        !already_prefixed && suffix_len == 0,
        "ref_empty_unprefixed_reachable"
    );
    kani::cover!(
        !already_prefixed && suffix_len > 0,
        "ref_short_unprefixed_reachable"
    );
    kani::cover!(small_res.is_none(), "ref_small_buffer_none_reachable");
}

/// Git raw diff mode laws over all 6-byte modes:
/// - `is_regular_git_mode` accepts ONLY `000000`, `100644`, `100755`.
/// - Symlinks (`120000`), gitlinks/submodules (`160000`), and trees (`040000`) are rejected.
/// - `raw_diff_header_is_regular` accepts `:old new` iff both `old` and `new` are regular modes.
#[cfg(kani)]
#[kani::proof]
#[kani::unwind(16)]
pub fn prove_git_raw_diff_mode_laws() {
    let old_mode: [u8; 6] = kani::any();
    let new_mode: [u8; 6] = kani::any();

    let old_ok = old_mode == *b"000000" || old_mode == *b"100644" || old_mode == *b"100755";
    let new_ok = new_mode == *b"000000" || new_mode == *b"100644" || new_mode == *b"100755";

    assert_eq!(is_regular_git_mode(&old_mode), old_ok);
    assert_eq!(is_regular_git_mode(&new_mode), new_ok);
    assert!(!is_regular_git_mode(b"120000"));
    assert!(!is_regular_git_mode(b"160000"));
    assert!(!is_regular_git_mode(b"040000"));

    // Construct header ":<old_mode> <new_mode>" without spaces inside modes.
    kani::assume(!old_mode.contains(&b' ') && !new_mode.contains(&b' '));
    let mut header = [0u8; 14];
    header[0] = b':';
    header[1..7].copy_from_slice(&old_mode);
    header[7] = b' ';
    header[8..14].copy_from_slice(&new_mode);
    assert_eq!(raw_diff_header_is_regular(&header), old_ok && new_ok);
}

/// Pi RPC record nesting depth checker laws over bounded symbolic byte streams:
/// - Never panics or underflows on unmatched closing brackets.
/// - Brackets inside quoted strings (including escaped quotes/backslashes) never exceed depth 0.
/// - Unquoted nesting of depth `k` is accepted iff `k <= max_depth`.
#[cfg(kani)]
#[kani::proof]
#[kani::unwind(8)]
pub fn prove_check_record_depth_laws() {
    let max_depth: usize = kani::any();
    kani::assume(max_depth <= 3);

    // 1. Symbolic 4-byte sequence drawn from JSON structural + string characters.
    let mut buf = [0u8; 4];
    let mut i = 0;
    while i < 4 {
        let tag: u8 = kani::any();
        kani::assume(tag <= 6);
        buf[i] = match tag {
            0 => b'[',
            1 => b']',
            2 => b'{',
            3 => b'}',
            4 => b'"',
            5 => b'\\',
            _ => b'a',
        };
        i += 1;
    }
    let len: usize = kani::any();
    kani::assume(len <= 4);
    let ok = check_record_depth_bytes(&buf[..len], max_depth);

    // Independent reference specification:
    let mut depth = 0usize;
    let mut peak = 0usize;
    let mut in_str = false;
    let mut esc = false;
    let mut j = 0;
    while j < len {
        let b = buf[j];
        if esc {
            esc = false;
        } else if in_str {
            if b == b'\\' {
                esc = true;
            } else if b == b'"' {
                in_str = false;
            }
        } else {
            match b {
                b'"' => in_str = true,
                b'[' | b'{' => {
                    depth += 1;
                    if depth > peak {
                        peak = depth;
                    }
                }
                b']' | b'}' => depth = depth.saturating_sub(1),
                _ => {}
            }
        }
        j += 1;
    }
    assert_eq!(ok, peak <= max_depth);

    // 2. Quoted brackets never trigger depth failure even at max_depth == 0.
    let quoted = [b'"', b'[', b'{', b'\\', b'"', b'[', b'"'];
    assert!(check_record_depth_bytes(&quoted, 0));
}

/// MCP JSON-RPC 2.0 request ID validation laws:
/// - `Null` and `Bool` are always rejected.
/// - Safe integers `|i| <= 2^53 - 1` are accepted by `is_valid_jsonrpc_number_id`.
/// - `NaN`, `+/-Infinity`, fractional floats, and integers with `|n| > 2^53 - 1` are rejected.
#[cfg(kani)]
#[kani::proof]
pub fn prove_mcp_id_validation_laws() {
    assert!(validate_jsonrpc_id(&JsonValue::Null).is_err());
    let b: bool = kani::any();
    assert!(validate_jsonrpc_id(&JsonValue::Bool(b)).is_err());

    // Safe integer range law:
    let safe_int: i64 = kani::any();
    kani::assume(safe_int >= -9_007_199_254_740_991 && safe_int <= 9_007_199_254_740_991);
    assert!(is_valid_jsonrpc_number_id(safe_int as f64));

    // Unsafe / non-integer / non-finite rejections:
    assert!(!is_valid_jsonrpc_number_id(f64::NAN));
    assert!(!is_valid_jsonrpc_number_id(f64::INFINITY));
    assert!(!is_valid_jsonrpc_number_id(f64::NEG_INFINITY));
    assert!(!is_valid_jsonrpc_number_id(MAX_SAFE_JSONRPC_ID + 1.0));
    assert!(!is_valid_jsonrpc_number_id(-(MAX_SAFE_JSONRPC_ID + 1.0)));

    let frac_base: i16 = kani::any();
    let frac = (frac_base as f64) + 0.5;
    assert!(!is_valid_jsonrpc_number_id(frac));
}
