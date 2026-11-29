// Kani formal verification harnesses for desktop_core_laws.

use verity_core::extension_ui_core::{
    compute_deadline_ms, is_expired, parse_timeout_ms_f64, validate_dialog_answer_kind,
    DialogAnswerKind, DialogKindCore, MAX_TIMEOUT_MS,
};
use verity_core::restore_policy::{is_legacy_checkpoint, paths_overlap_bytes, resolved_session_id};

fn any_path_array<const N: usize>() -> [u8; N] {
    let mut buf = [b'a'; N];
    for slot in &mut buf {
        let choice: u8 = kani::any();
        kani::assume(choice < 4);
        *slot = match choice {
            0 => b'a',
            1 => b'b',
            2 => b'/',
            _ => b'\\',
        };
    }
    buf
}

/// Law: `restore_policy` rejects empty/placeholder session IDs, classifies legacy checkpoints,
/// and `paths_overlap_bytes` is symmetric, reflexive for non-empty paths, separator-invariant
/// across `/` and `\`, and never overlaps empty/separator-only paths.
#[kani::proof]
pub fn prove_restore_policy_laws() {
    assert_eq!(resolved_session_id(""), None);
    assert_eq!(resolved_session_id("default-session"), None);
    assert_eq!(resolved_session_id("session-new"), None);
    assert_eq!(resolved_session_id("session-revert"), None);
    assert_eq!(resolved_session_id("sess-1"), Some("sess-1"));

    assert!(is_legacy_checkpoint("turn-0"));
    assert!(is_legacy_checkpoint("turn-42"));
    assert!(!is_legacy_checkpoint("turn-"));
    assert!(!is_legacy_checkpoint("entry-1"));

    // Fixed-length symbolic 3-byte arrays over {'a', 'b', '/', '\\'} cover all 0-, 1-, and
    // 2-segment relative paths (empty via "///", single-segment via "/a/", ancestor/descendant
    // via "/a/" vs "a/b", mixed separators via "a\\b" vs "a/b") with concrete loop bound 7.
    let buf_a = any_path_array::<3>();
    let buf_b = any_path_array::<3>();

    let ab = paths_overlap_bytes(&buf_a, &buf_b);
    let ba = paths_overlap_bytes(&buf_b, &buf_a);
    assert_eq!(ab, ba, "paths_overlap must be symmetric");

    let mut has_seg_a = false;
    let mut norm_a = buf_a;
    for i in 0..3 {
        if buf_a[i] != b'/' && buf_a[i] != b'\\' {
            has_seg_a = true;
        }
        if norm_a[i] == b'\\' {
            norm_a[i] = b'/';
        }
    }

    assert_eq!(
        paths_overlap_bytes(&buf_a, &buf_a),
        has_seg_a,
        "paths_overlap must be reflexive iff path has a non-empty segment"
    );
    if !has_seg_a {
        assert!(!ab, "empty or separator-only path must never overlap");
    }
    assert_eq!(
        paths_overlap_bytes(&norm_a, &buf_b),
        ab,
        "paths_overlap must be invariant across '/' and '\\'"
    );

    kani::cover!(ab && has_seg_a, "paths_overlap_true");
    kani::cover!(!ab && has_seg_a, "paths_overlap_false");
    kani::cover!(!has_seg_a, "paths_overlap_empty");
}

fn any_dialog_kind() -> DialogKindCore {
    let tag: u8 = kani::any();
    kani::assume(tag < 4);
    match tag {
        0 => DialogKindCore::Select,
        1 => DialogKindCore::Confirm,
        2 => DialogKindCore::Input,
        _ => DialogKindCore::Editor,
    }
}

fn any_answer_kind() -> DialogAnswerKind {
    let tag: u8 = kani::any();
    kani::assume(tag < 3);
    match tag {
        0 => DialogAnswerKind::Cancelled,
        1 => DialogAnswerKind::Confirmed,
        _ => DialogAnswerKind::Value,
    }
}

/// Law: `compute_deadline_ms` never overflows, `is_expired` is monotonic and false when `None`,
/// `validate_dialog_answer_kind` enforces exact dialog/answer compatibility across all 12 pairs,
/// and `parse_timeout_ms_f64` rejects invalid/non-positive/oversized floats.
#[kani::proof]
pub fn prove_extension_ui_deadline_and_kind_laws() {
    let now_ms: u64 = kani::any();
    let timeout_ms: u64 = kani::any();

    let deadline = compute_deadline_ms(now_ms, timeout_ms);
    match deadline {
        Some(d) => {
            assert!(timeout_ms > 0);
            assert!(d > now_ms);
            assert_eq!(d - now_ms, timeout_ms);
            assert!(!is_expired(now_ms, Some(d)));
            assert!(is_expired(d, Some(d)));
        }
        None => {
            assert!(timeout_ms == 0 || now_ms.checked_add(timeout_ms).is_none());
        }
    }

    let t1: u64 = kani::any();
    let t2: u64 = kani::any();
    assert!(!is_expired(t1, None));
    if t1 <= t2 && is_expired(t1, deadline) {
        assert!(is_expired(t2, deadline), "is_expired must be monotonic");
    }

    let kind = any_dialog_kind();
    let answer = any_answer_kind();
    let valid = validate_dialog_answer_kind(kind, answer);
    let expected = match answer {
        DialogAnswerKind::Cancelled => true,
        DialogAnswerKind::Confirmed => kind == DialogKindCore::Confirm,
        DialogAnswerKind::Value => kind != DialogKindCore::Confirm,
    };
    assert_eq!(valid, expected);

    assert_eq!(parse_timeout_ms_f64(f64::NAN), None);
    assert_eq!(parse_timeout_ms_f64(f64::INFINITY), None);
    assert_eq!(parse_timeout_ms_f64(0.0), None);
    assert_eq!(parse_timeout_ms_f64(-5.0), None);
    assert_eq!(parse_timeout_ms_f64(1e20), None);
    assert_eq!(parse_timeout_ms_f64(1500.0), Some(1500));
    assert_eq!(
        parse_timeout_ms_f64(MAX_TIMEOUT_MS as f64),
        Some(MAX_TIMEOUT_MS)
    );

    kani::cover!(deadline.is_some(), "deadline_valid");
    kani::cover!(deadline.is_none() && timeout_ms == 0, "deadline_zero");
    kani::cover!(deadline.is_none() && timeout_ms > 0, "deadline_overflow");
    kani::cover!(valid, "answer_valid");
    kani::cover!(!valid, "answer_invalid");
}
