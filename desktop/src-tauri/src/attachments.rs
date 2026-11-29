use serde::{Deserialize, Serialize};
#[cfg(test)]
use std::fmt;

/// Maximum allowed image attachment size in bytes (10 MiB).
#[cfg(test)]
pub const MAX_IMAGE_BYTES: usize = 10 * 1024 * 1024;

/// Allowed image MIME types parsed at the file-extension boundary.
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ImageMimeType {
    Png,
    Jpeg,
    Webp,
    Gif,
}

#[cfg(test)]
impl ImageMimeType {
    /// Returns the canonical MIME type string.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::Webp => "image/webp",
            Self::Gif => "image/gif",
        }
    }
}

/// Validated image attachment ready for Pi JSONL RPC transmission or UI preview.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingAttachment {
    pub filename: String,
    pub mime_type: String,
    pub base64_data: String,
    pub size_bytes: usize,
}

#[cfg(test)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AttachmentError {
    MissingFilename,
    TooLarge { size_bytes: u64, max_bytes: usize },
}

#[cfg(test)]
impl fmt::Display for AttachmentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingFilename => write!(f, "image path does not contain a valid filename"),
            Self::TooLarge {
                size_bytes,
                max_bytes,
            } => write!(
                f,
                "image size {} bytes exceeds maximum allowed {} bytes",
                size_bytes, max_bytes
            ),
        }
    }
}

#[cfg(test)]
impl std::error::Error for AttachmentError {}

#[cfg(test)]
const BASE64_TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Pure RFC 4648 standard Base64 encoder with `=` padding.
#[cfg(test)]
pub fn encode_base64(input: &[u8]) -> String {
    if input.is_empty() {
        return String::new();
    }

    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    let (chunks, rem) = input.as_chunks::<3>();

    for chunk in chunks {
        let n = ((chunk[0] as u32) << 16) | ((chunk[1] as u32) << 8) | (chunk[2] as u32);
        out.push(BASE64_TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(BASE64_TABLE[((n >> 12) & 0x3f) as usize] as char);
        out.push(BASE64_TABLE[((n >> 6) & 0x3f) as usize] as char);
        out.push(BASE64_TABLE[(n & 0x3f) as usize] as char);
    }

    match rem.len() {
        1 => {
            let n = (rem[0] as u32) << 16;
            out.push(BASE64_TABLE[((n >> 18) & 0x3f) as usize] as char);
            out.push(BASE64_TABLE[((n >> 12) & 0x3f) as usize] as char);
            out.push('=');
            out.push('=');
        }
        2 => {
            let n = ((rem[0] as u32) << 16) | ((rem[1] as u32) << 8);
            out.push(BASE64_TABLE[((n >> 18) & 0x3f) as usize] as char);
            out.push(BASE64_TABLE[((n >> 12) & 0x3f) as usize] as char);
            out.push(BASE64_TABLE[((n >> 6) & 0x3f) as usize] as char);
            out.push('=');
        }
        _ => {}
    }

    out
}

/// Pure validation and encoding helper for already-loaded image bytes.
#[cfg(test)]
pub fn validate_image_bytes(
    filename: impl Into<String>,
    mime: ImageMimeType,
    bytes: &[u8],
) -> Result<PendingAttachment, AttachmentError> {
    let filename = filename.into();
    if filename.trim().is_empty() {
        return Err(AttachmentError::MissingFilename);
    }
    if bytes.len() > MAX_IMAGE_BYTES {
        return Err(AttachmentError::TooLarge {
            size_bytes: bytes.len() as u64,
            max_bytes: MAX_IMAGE_BYTES,
        });
    }
    Ok(PendingAttachment {
        filename,
        mime_type: mime.as_str().to_string(),
        base64_data: encode_base64(bytes),
        size_bytes: bytes.len(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_rfc4648_vectors() {
        assert_eq!(encode_base64(b""), "");
        assert_eq!(encode_base64(b"f"), "Zg==");
        assert_eq!(encode_base64(b"fo"), "Zm8=");
        assert_eq!(encode_base64(b"foo"), "Zm9v");
        assert_eq!(encode_base64(b"foob"), "Zm9vYg==");
        assert_eq!(encode_base64(b"fooba"), "Zm9vYmE=");
        assert_eq!(encode_base64(b"foobar"), "Zm9vYmFy");
        assert_eq!(encode_base64(&[0x00, 0xff, 0x10]), "AP8Q");
    }

    #[test]
    fn enforces_max_image_size_boundary() {
        let exact = vec![0x42u8; MAX_IMAGE_BYTES];
        let ok = validate_image_bytes("exact.png", ImageMimeType::Png, &exact)
            .expect("exact 10 MiB should pass");
        assert_eq!(ok.size_bytes, MAX_IMAGE_BYTES);

        let oversize = vec![0u8; MAX_IMAGE_BYTES + 1];
        assert_eq!(
            validate_image_bytes("oversize.png", ImageMimeType::Png, &oversize),
            Err(AttachmentError::TooLarge {
                size_bytes: (MAX_IMAGE_BYTES + 1) as u64,
                max_bytes: MAX_IMAGE_BYTES,
            })
        );
    }
}
