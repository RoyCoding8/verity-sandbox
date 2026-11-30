// Kani formal verification harnesses for desktop_core_laws.

use verity_core::attachments::{
    validate_image_bytes, validate_pending_attachment_meta_bytes, AttachmentError, ImageMimeType,
    MAX_BASE64_IMAGE_BYTES, MAX_IMAGE_BYTES,
};
use verity_core::extension_ui_core::{
    compute_deadline_ms, is_expired, parse_timeout_ms_f64, validate_dialog_answer_kind,
    DialogAnswerKind, DialogKindCore, MAX_TIMEOUT_MS,
};
use verity_core::restore_policy::{
    classify_restore_entry, is_legacy_checkpoint, paths_overlap_bytes, resolved_session_id,
    select_checkpoint_index, CheckpointCandidate, CheckpointMatch, RestoreDiffStatus,
    RestoreEntryAction,
};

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

fn any_restore_diff_status() -> RestoreDiffStatus {
    let tag: u8 = kani::any();
    kani::assume(tag < 4);
    match tag {
        0 => RestoreDiffStatus::Added,
        1 => RestoreDiffStatus::Modified,
        2 => RestoreDiffStatus::Deleted,
        _ => RestoreDiffStatus::TypeChanged,
    }
}

fn any_session_id() -> &'static str {
    let tag: u8 = kani::any();
    kani::assume(tag < 4);
    match tag {
        0 => "sess-a",
        1 => "sess-b",
        2 => "sess-other",
        _ => "default-session",
    }
}

fn any_entry_id() -> &'static str {
    let tag: u8 = kani::any();
    kani::assume(tag < 3);
    match tag {
        0 => "entry-1",
        1 => "entry-2",
        _ => "turn-0",
    }
}

/// Law:
/// - `validate_pending_attachment_meta_bytes` accepts iff filename is non-empty after trim with
///   no control chars, MIME is an allowed image type, `1 <= size_bytes <= MAX_IMAGE_BYTES`, and
///   `1 <= base64_len <= MAX_BASE64_IMAGE_BYTES && base64_len % 4 == 0`.
/// - `classify_restore_entry` is total over `RestoreDiffStatus x bool`, always returns
///   `RemoveOnly` when `!in_target_tree` or `Added`, `RestoreOverwrite` for `Modified`/`TypeChanged`
///   in target tree, and `RefuseIfPresent` for `Deleted` in target tree.
/// - `select_checkpoint_index` matches an independent reference oracle over a bounded symbolic
///   candidate array: never selects invalid OIDs, out-of-lineage/placeholder sessions, or legacy
///   `turn-N` entries, and reports `Ambiguous` iff >= 2 valid candidates match.
#[kani::proof]
#[kani::unwind(16)]
pub fn prove_attachment_meta_and_restore_entry_laws() {
    // 1. Symbolic attachment metadata validation across all usize size_bytes and base64_len.
    let fname_buf: [u8; 4] = kani::any();
    let fname_len: usize = kani::any();
    kani::assume(fname_len <= 4);
    let fname = &fname_buf[..fname_len];

    let mime_tag: u8 = kani::any();
    kani::assume(mime_tag < 6);
    let mime_bytes: &[u8] = match mime_tag {
        0 => b"image/png",
        1 => b"image/jpeg",
        2 => b"image/gif",
        3 => b"image/webp",
        4 => b"IMAGE/PNG",
        _ => b"image/svg+xml",
    };

    let size_bytes: usize = kani::any();
    let base64_len: usize = kani::any();

    let res = validate_pending_attachment_meta_bytes(fname, mime_bytes, size_bytes, base64_len);

    let mut has_ctrl = false;
    let mut has_non_space = false;
    let mut i = 0usize;
    while i < fname_len {
        let b = fname[i];
        if b < 0x20 || b == 0x7f {
            has_ctrl = true;
        }
        if b != b' ' {
            has_non_space = true;
        }
        i += 1;
    }
    let expected_mime_ok = mime_tag < 5;
    let expected_ok = !has_ctrl
        && has_non_space
        && expected_mime_ok
        && size_bytes > 0
        && size_bytes <= MAX_IMAGE_BYTES
        && base64_len > 0
        && base64_len <= MAX_BASE64_IMAGE_BYTES
        && base64_len % 4 == 0;

    assert_eq!(res.is_ok(), expected_ok);
    if has_ctrl {
        assert_eq!(res, Err(AttachmentError::ControlCharInFilename));
    } else if !has_non_space {
        assert_eq!(res, Err(AttachmentError::EmptyFilename));
    }

    assert_eq!(
        validate_image_bytes("image/webp", b"RIFF"),
        Ok(ImageMimeType::Webp)
    );
    assert_eq!(
        validate_image_bytes("image/webp", b""),
        Err(AttachmentError::EmptyImage)
    );

    kani::cover!(res.is_ok(), "attachment_meta_accept_reachable");
    kani::cover!(
        res == Err(AttachmentError::EmptyFilename),
        "attachment_empty_filename_reachable"
    );
    kani::cover!(
        res == Err(AttachmentError::ControlCharInFilename),
        "attachment_ctrl_filename_reachable"
    );
    kani::cover!(
        res == Err(AttachmentError::UnsupportedMimeType),
        "attachment_bad_mime_reachable"
    );
    kani::cover!(
        res == Err(AttachmentError::EmptyImage),
        "attachment_empty_image_reachable"
    );
    kani::cover!(
        res == Err(AttachmentError::TooLarge),
        "attachment_too_large_reachable"
    );
    kani::cover!(
        res == Err(AttachmentError::InvalidBase64Length),
        "attachment_bad_b64_len_reachable"
    );

    // 2. Exhaustive classify_restore_entry over RestoreDiffStatus x bool.
    let status = any_restore_diff_status();
    let in_target_tree: bool = kani::any();
    let action = classify_restore_entry(status, in_target_tree);
    let expected_action = if !in_target_tree || status == RestoreDiffStatus::Added {
        RestoreEntryAction::RemoveOnly
    } else if status == RestoreDiffStatus::Deleted {
        RestoreEntryAction::RefuseIfPresent
    } else {
        RestoreEntryAction::RestoreOverwrite
    };
    assert_eq!(action, expected_action);

    kani::cover!(
        action == RestoreEntryAction::RemoveOnly,
        "restore_action_remove_only_reachable"
    );
    kani::cover!(
        action == RestoreEntryAction::RestoreOverwrite,
        "restore_action_overwrite_reachable"
    );
    kani::cover!(
        action == RestoreEntryAction::RefuseIfPresent,
        "restore_action_refuse_if_present_reachable"
    );

    // 3. Bounded symbolic select_checkpoint_index over 3 candidates.
    let lineage = ["sess-a", "sess-b"];
    let candidates = [
        CheckpointCandidate {
            session_id: any_session_id(),
            entry_id: any_entry_id(),
            valid_tree_oid: kani::any(),
        },
        CheckpointCandidate {
            session_id: any_session_id(),
            entry_id: any_entry_id(),
            valid_tree_oid: kani::any(),
        },
        CheckpointCandidate {
            session_id: any_session_id(),
            entry_id: any_entry_id(),
            valid_tree_oid: kani::any(),
        },
    ];
    let target_tag: u8 = kani::any();
    kani::assume(target_tag < 3);
    let target_entry_id = match target_tag {
        0 => "entry-1",
        1 => "turn-0",
        _ => "",
    };

    let selected = select_checkpoint_index(&candidates, &lineage, target_entry_id);

    let mut count = 0usize;
    let mut last_idx = 0usize;
    let mut k = 0usize;
    while k < 3 {
        let c = &candidates[k];
        let in_lineage = c.session_id == "sess-a" || c.session_id == "sess-b";
        let non_legacy_target = target_entry_id == "entry-1";
        if non_legacy_target && c.valid_tree_oid && in_lineage && c.entry_id == target_entry_id {
            count += 1;
            last_idx = k;
        }
        k += 1;
    }
    let expected_match = if count == 0 {
        CheckpointMatch::None
    } else if count == 1 {
        CheckpointMatch::Matched(last_idx)
    } else {
        CheckpointMatch::Ambiguous
    };
    assert_eq!(selected, expected_match);

    kani::cover!(
        matches!(selected, CheckpointMatch::Matched(_)),
        "checkpoint_matched_reachable"
    );
    kani::cover!(
        selected == CheckpointMatch::Ambiguous,
        "checkpoint_ambiguous_reachable"
    );
    kani::cover!(
        selected == CheckpointMatch::None,
        "checkpoint_none_reachable"
    );
}
