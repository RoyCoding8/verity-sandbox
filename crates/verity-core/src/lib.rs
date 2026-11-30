pub mod attachments;
#[cfg(not(verus_only))]
pub mod check_policy;
#[cfg(not(verus_only))]
pub mod delegation;
pub mod extension_ui_core;
pub mod git_parse;
pub mod handoff;
pub mod hygiene;
pub mod json;
pub mod kani_export;
pub mod mcp;
pub mod pi_wire;
pub mod provider;
pub mod restore_policy;
pub mod scope;
pub mod session;
pub mod types;
pub mod verdict;

pub use attachments::{
    validate_image_bytes, validate_pending_attachment_meta, validate_pending_attachment_meta_bytes,
    AttachmentError, ImageMimeType, MAX_BASE64_IMAGE_BYTES, MAX_IMAGE_BYTES,
};
#[cfg(not(verus_only))]
pub use delegation::{resolve_delegation_outcome, AbortSignal, ModeKind};
pub use git_parse::{
    decide_merge_action, is_regular_git_mode, normalize_branch_ref, parse_merge_tree_z,
    parse_raw_diff_z, MergeAction, MergeOutcome,
};
pub use handoff::{
    build_spec_handoff, can_approve, can_approve_with_digest, can_approve_with_digest_core,
    candidate_spec_digest, extract_spec_only, handoff_to_json, parse_handoff_json,
    parse_verdict_status, parse_verifier_kind, verdict_status_str, verifier_kind_str,
    HandoffApprovalError, PersistedHandoff, SpecHandoff,
};
pub use kani_export::{
    classify_kani_export_with_crate, discover_kani_proofs, extract_cover_label, is_kani_proof_attr,
    no_checker_evidence, normalize_kani_source_path, parse_kani_export,
    validate_kani_export_summary_core, KaniExport, KaniProofTarget,
};
pub use mcp::{
    is_valid_jsonrpc_number_id, parse_mcp_envelope, validate_jsonrpc_id, McpEnvelope,
    McpEnvelopeError,
};
pub use provider::{
    provider_env_key_name, validate_external_open_url, validate_external_open_url_bytes,
    validate_external_sign_in_url, validate_provider_id, validate_provider_id_bytes,
    validate_provider_url, validate_provider_url_bytes, ProviderError,
};
pub use restore_policy::{
    classify_restore_entry, select_checkpoint_index, CheckpointCandidate, CheckpointMatch,
    RestoreDiffStatus, RestoreEntryAction,
};
pub use scope::{
    check_scope, check_scope_core, within, within_str, ScopeError, ScopeViolationKind,
};
pub use session::{
    rollback_session_command, transition_session, SessionActivity, SessionCommand, SessionError,
    SessionTransition, MAX_PENDING_QUEUE,
};
pub use types::{sha256_bytes, CommitOid, RelPath, SpecDigest, TaskId, TypeError, VerifierKind};
pub use verdict::{
    can_approve_gate, can_approve_gate_core, classify_kani_core, classify_kani_report, CheckKind,
    CheckStatus, CheckView, CheckerVerdict, GateError, HygieneReport, HygieneViolation, KaniCheck,
    KaniCheckRef, KaniReport, VerdictCore, VerdictReason, VerdictStatus,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_matches_reference_at_padding_and_block_boundaries() {
        let digest = SpecDigest::of_spec("abc");
        assert_eq!(
            digest.to_hex(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        for (len, expected) in [
            (
                0,
                "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
            ),
            (
                55,
                "9f4390f8d30c2dd92ec9f095b65e2b9ae9b0a925a5258e241c9f1e910f734318",
            ),
            (
                56,
                "b35439a4ac6f0948b6d6f9e3c6af0f5f590ce20f1bde7090ef7970686ec6738a",
            ),
            (
                64,
                "ffe054fe7ae0cb6dc65c3af9b61d5209f439851db43d0ba5997337df154668eb",
            ),
            (
                65,
                "635361c48bb9eab14198e76ea8ab7f1a41685d6ad62aa9146d301d4f17eb0ae0",
            ),
        ] {
            assert_eq!(
                SpecDigest::of_spec(&"a".repeat(len)).to_hex(),
                expected,
                "{len} bytes"
            );
        }
    }
}
