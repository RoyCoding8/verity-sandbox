use serde::{Deserialize, Serialize};
pub use verity_core::attachments::{
    validate_pending_attachment_meta, AttachmentError, ImageMimeType, MAX_BASE64_IMAGE_BYTES,
    MAX_IMAGE_BYTES,
};

/// Validated image attachment ready for Pi JSONL RPC transmission or UI preview.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingAttachment {
    pub filename: String,
    pub mime_type: String,
    pub base64_data: String,
    pub size_bytes: usize,
}

impl PendingAttachment {
    /// Validates attachment metadata against `verity_core::attachments` rules.
    pub fn validate(&self) -> Result<ImageMimeType, AttachmentError> {
        validate_pending_attachment_meta(
            &self.filename,
            &self.mime_type,
            self.size_bytes,
            self.base64_data.len(),
        )
    }
}

/// Validates a slice of incoming IPC attachments at the Tauri command boundary.
pub fn validate_pending_attachments(images: &[PendingAttachment]) -> Result<(), String> {
    for image in images {
        image
            .validate()
            .map_err(|err| format!("invalid image attachment '{}': {err}", image.filename))?;
    }
    Ok(())
}
