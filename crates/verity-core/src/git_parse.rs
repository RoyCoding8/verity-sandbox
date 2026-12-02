//! Pure Git output parsers, branch ref normalization, and merge decision logic.

use crate::types::{CommitOid, RelPath};
use std::collections::BTreeMap;
#[cfg(verus_only)]
use vstd::prelude::*;

/// Result of a 3-way `git merge-tree --write-tree` computation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MergeOutcome {
    Clean { tree_oid: CommitOid },
    Conflict { conflicted_paths: Vec<RelPath> },
}

/// Pure decision for whether an approved candidate can be merged onto a target ref.
#[cfg_attr(verus_only, verus_verify)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MergeAction {
    AlreadyMerged,
    TargetMoved,
    ProceedToMerge,
}

/// Decides the approval merge action from ancestry and base-commit equality.
/// If the candidate is already an ancestor of the target, approval is idempotent
/// regardless of whether the target has since moved.
#[cfg_attr(verus_only, verus_spec(action =>
    ensures
        (action == MergeAction::AlreadyMerged) == candidate_is_ancestor_of_target,
        (action == MergeAction::ProceedToMerge) ==
            (!candidate_is_ancestor_of_target && target_equals_base),
        (action == MergeAction::TargetMoved) ==
            (!candidate_is_ancestor_of_target && !target_equals_base),
    no_unwind
))]
pub fn decide_merge_action(
    candidate_is_ancestor_of_target: bool,
    target_equals_base: bool,
) -> MergeAction {
    if candidate_is_ancestor_of_target {
        MergeAction::AlreadyMerged
    } else if !target_equals_base {
        MergeAction::TargetMoved
    } else {
        MergeAction::ProceedToMerge
    }
}

/// Normalizes a short branch name or full `refs/heads/...` ref into canonical
/// `refs/heads/...` form. Idempotent on already-normalized refs.
pub const BRANCH_REF_PREFIX: &str = "refs/heads/";

/// Zero-allocation byte-level branch ref normalizer used by `normalize_branch_ref`.
pub fn normalize_branch_ref_bytes<'a>(raw: &[u8], buf: &'a mut [u8]) -> Option<&'a [u8]> {
    let prefix = BRANCH_REF_PREFIX.as_bytes();
    if raw.starts_with(prefix) {
        if raw.len() > buf.len() {
            return None;
        }
        buf[..raw.len()].copy_from_slice(raw);
        Some(&buf[..raw.len()])
    } else {
        let total = prefix.len().checked_add(raw.len())?;
        if total > buf.len() {
            return None;
        }
        buf[..prefix.len()].copy_from_slice(prefix);
        buf[prefix.len()..total].copy_from_slice(raw);
        Some(&buf[..total])
    }
}

/// Normalizes a short branch name or full `refs/heads/...` ref into canonical
/// `refs/heads/...` form. Idempotent on already-normalized refs.
pub fn normalize_branch_ref(target_ref: &str) -> String {
    let raw = target_ref.as_bytes();
    let mut buf = vec![0u8; BRANCH_REF_PREFIX.len() + raw.len()];
    let len = normalize_branch_ref_bytes(raw, &mut buf)
        .expect("buffer sized for prefix + target_ref always fits")
        .len();
    buf.truncate(len);
    String::from_utf8(buf).expect("prefix and target_ref are valid UTF-8")
}

/// Returns `true` iff `mode` is a regular-file Git tree mode (or absent `000000`).
/// Rejects symlinks (`120000`), gitlinks/submodules (`160000`), directories (`040000`), etc.
pub fn is_regular_git_mode(mode: &[u8]) -> bool {
    matches!(mode, b"000000" | b"100644" | b"100755")
}

/// Extracts `(old_mode, new_mode)` from a `git diff --raw -z` header line
/// (`:<old_mode> <new_mode> ...`).
pub fn parse_raw_diff_header_modes(header: &[u8]) -> Option<(&[u8], &[u8])> {
    let mut mode_fields = header.split(|&b| b == b' ');
    let old_mode = mode_fields
        .next()
        .and_then(|field| field.strip_prefix(b":"))?;
    let new_mode = mode_fields.next()?;
    Some((old_mode, new_mode))
}

/// Validates that both old and new modes in a raw diff header are regular files.
pub fn raw_diff_header_is_regular(header: &[u8]) -> bool {
    matches!(
        parse_raw_diff_header_modes(header),
        Some((old_mode, new_mode))
            if is_regular_git_mode(old_mode) && is_regular_git_mode(new_mode)
    )
}

/// Parses `git diff --raw --no-renames --no-abbrev -z` stdout into validated
/// regular-file `RelPath`s. Rejects non-regular entries (symlinks, submodules, etc.).
pub fn parse_raw_diff_z(bytes: &[u8]) -> Result<Vec<RelPath>, String> {
    let mut out = Vec::new();
    if bytes.is_empty() {
        return Ok(out);
    }
    let records = bytes
        .strip_suffix(&[0])
        .ok_or_else(|| "unterminated raw git diff".to_string())?;
    let mut fields = records.split(|&b| b == 0);
    while let Some(header) = fields.next() {
        let name = fields
            .next()
            .ok_or_else(|| "missing path in raw git diff".to_string())?;
        let s = std::str::from_utf8(name).map_err(|_| "non-utf8 path in git diff".to_string())?;
        let rel = RelPath::parse(s).map_err(|e| e.to_string())?;
        if !raw_diff_header_is_regular(header) {
            return Err(format!(
                "non-regular file in committed diff: {}",
                rel.as_str()
            ));
        }
        out.push(rel);
    }
    Ok(out)
}

/// Parses `git merge-tree --write-tree --name-only --no-messages -z` stdout.
/// Rejects an empty conflict path list when `conflicted` (exit status 1) is true.
pub fn parse_merge_tree_z(conflicted: bool, stdout: &[u8]) -> Result<MergeOutcome, String> {
    let text =
        std::str::from_utf8(stdout).map_err(|_| "non-UTF-8 merge-tree output".to_string())?;
    let mut fields = text.split_terminator('\0');
    let first = fields
        .next()
        .ok_or_else(|| "empty merge-tree output".to_string())?;
    let tree_oid = CommitOid::parse(first).map_err(|e| format!("bad tree oid: {e}"))?;
    if !conflicted {
        return Ok(MergeOutcome::Clean { tree_oid });
    }
    let conflicted_paths: Vec<RelPath> = fields
        .map(|path| RelPath::parse(path).map_err(|e| e.to_string()))
        .collect::<Result<_, _>>()?;
    if conflicted_paths.is_empty() {
        return Err("merge-tree reported conflict without conflicted paths".to_string());
    }
    Ok(MergeOutcome::Conflict { conflicted_paths })
}

/// Parses `git cat-file --batch` stdout into a map of object ID to raw bytes.
/// Skips `missing` entries and fails closed if any header or body is truncated,
/// malformed, or exceeds `max_blob_bytes`.
pub fn parse_cat_file_batch(
    stdout: &[u8],
    max_blob_bytes: usize,
) -> Result<BTreeMap<String, Vec<u8>>, String> {
    let mut cursor = 0usize;
    let mut contents = BTreeMap::new();
    while cursor < stdout.len() {
        let nl = stdout[cursor..]
            .iter()
            .position(|&b| b == b'\n')
            .ok_or_else(|| "truncated cat-file header".to_string())?;
        let header =
            std::str::from_utf8(&stdout[cursor..cursor + nl]).map_err(|e| e.to_string())?;
        cursor += nl + 1;
        let mut parts = header.split(' ');
        let oid = parts
            .next()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "missing oid in cat-file header".to_string())?;
        let kind = parts
            .next()
            .ok_or_else(|| "missing type in cat-file header".to_string())?;
        if kind == "missing" {
            continue;
        }
        let size: usize = parts
            .next()
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| "invalid size in cat-file header".to_string())?;
        if size > max_blob_bytes {
            return Err(format!(
                "cat-file blob {oid} exceeds supported limit ({size} bytes > {max_blob_bytes} bytes)"
            ));
        }
        let Some(end) = cursor.checked_add(size) else {
            return Err("truncated cat-file body".to_string());
        };
        if end > stdout.len() {
            return Err("truncated cat-file body".to_string());
        }
        contents.insert(oid.to_string(), stdout[cursor..end].to_vec());
        cursor = end;
        if stdout.get(cursor) == Some(&b'\n') {
            cursor += 1;
        }
    }
    Ok(contents)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_branch_ref_is_idempotent() {
        assert_eq!(normalize_branch_ref("main"), "refs/heads/main");
        assert_eq!(normalize_branch_ref("refs/heads/main"), "refs/heads/main");
        assert_eq!(
            normalize_branch_ref(&normalize_branch_ref("feat/x")),
            "refs/heads/feat/x"
        );
    }

    #[test]
    fn decide_merge_action_truth_table() {
        assert_eq!(decide_merge_action(true, true), MergeAction::AlreadyMerged);
        assert_eq!(decide_merge_action(true, false), MergeAction::AlreadyMerged);
        assert_eq!(decide_merge_action(false, false), MergeAction::TargetMoved);
        assert_eq!(
            decide_merge_action(false, true),
            MergeAction::ProceedToMerge
        );
    }

    #[test]
    fn parse_raw_diff_z_accepts_regular_and_rejects_symlink_and_submodule() {
        let ok = b":100644 100755 aaa bbb M\0src/lib.rs\0";
        assert_eq!(
            parse_raw_diff_z(ok).unwrap(),
            vec![RelPath::parse("src/lib.rs").unwrap()]
        );

        let symlink = b":000000 120000 000 aaa A\0link\0";
        assert_eq!(
            parse_raw_diff_z(symlink).unwrap_err(),
            "non-regular file in committed diff: link"
        );

        let submodule = b":160000 000000 aaa 000 D\0sub\0";
        assert_eq!(
            parse_raw_diff_z(submodule).unwrap_err(),
            "non-regular file in committed diff: sub"
        );
    }

    #[test]
    fn parse_merge_tree_z_rejects_empty_conflict_list_on_exit_1() {
        let oid = "a".repeat(40);
        let clean = format!("{oid}\0");
        assert_eq!(
            parse_merge_tree_z(false, clean.as_bytes()).unwrap(),
            MergeOutcome::Clean {
                tree_oid: CommitOid::parse(&oid).unwrap()
            }
        );

        assert!(parse_merge_tree_z(true, clean.as_bytes()).is_err());

        let conflict = format!("{oid}\0src/lib.rs\0");
        assert_eq!(
            parse_merge_tree_z(true, conflict.as_bytes()).unwrap(),
            MergeOutcome::Conflict {
                conflicted_paths: vec![RelPath::parse("src/lib.rs").unwrap()]
            }
        );
    }

    #[test]
    fn parse_cat_file_batch_parses_blobs_skips_missing_and_enforces_limits() {
        let stream = b"oid1 blob 5\nhello\noid2 missing\noid3 blob 6\na\nb\x00c\n\noid4 blob 0\n\n";
        let parsed = parse_cat_file_batch(stream, 64).unwrap();
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed["oid1"], b"hello");
        assert_eq!(parsed["oid3"], b"a\nb\x00c\n");
        assert_eq!(parsed["oid4"], b"");
        assert!(!parsed.contains_key("oid2"));

        assert_eq!(
            parse_cat_file_batch(b"oid1 blob 5", 64).unwrap_err(),
            "truncated cat-file header"
        );
        assert_eq!(
            parse_cat_file_batch(b"oid1 blob 10\nshort", 64).unwrap_err(),
            "truncated cat-file body"
        );
        assert_eq!(
            parse_cat_file_batch(b"oid1 blob nope\n", 64).unwrap_err(),
            "invalid size in cat-file header"
        );
        assert!(parse_cat_file_batch(b"oid1 blob 5\nhello\n", 4)
            .unwrap_err()
            .contains("exceeds supported limit"));
    }
}
