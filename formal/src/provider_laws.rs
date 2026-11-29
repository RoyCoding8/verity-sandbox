use verity_core::provider::{
    is_loopback_host_bytes, validate_external_sign_in_url_bytes, validate_provider_url_bytes,
    ProviderError,
};

fn spec_is_valid_ipv4_octet(part: &[u8]) -> bool {
    match part {
        [d] => d.is_ascii_digit(),
        [d0, d1] => *d0 != b'0' && d0.is_ascii_digit() && d1.is_ascii_digit(),
        [d0, d1, d2] => {
            d0.is_ascii_digit()
                && d1.is_ascii_digit()
                && d2.is_ascii_digit()
                && (*d0 == b'1' || (*d0 == b'2' && (*d1 < b'5' || (*d1 == b'5' && *d2 <= b'5'))))
        }
        _ => false,
    }
}

/// Independent loopback host specification (does not call `is_loopback_host_bytes`).
fn spec_is_loopback_host(host: &[u8]) -> bool {
    if host.eq_ignore_ascii_case(b"localhost") || host == b"[::1]" {
        return true;
    }
    if host.len() < 9 || host.len() > 15 || !host.starts_with(b"127.") {
        return false;
    }
    let mut dot1 = 0usize;
    let mut dot2 = 0usize;
    let mut dots = 0usize;
    let mut i = 4usize;
    while i < host.len() {
        if host[i] == b'.' {
            if dots == 0 {
                dot1 = i;
            } else if dots == 1 {
                dot2 = i;
            } else {
                return false;
            }
            dots += 1;
        }
        i += 1;
    }
    if dots != 2 {
        return false;
    }
    spec_is_valid_ipv4_octet(&host[4..dot1])
        && spec_is_valid_ipv4_octet(&host[dot1 + 1..dot2])
        && spec_is_valid_ipv4_octet(&host[dot2 + 1..])
}

/// External sign-in URL injection and scheme laws over all slices of length <= 10.
///
/// Proves panic-freedom, strict `https://` enforcement, and rejection of embedded credentials
/// (`@`), query (`?`), fragment (`#`), whitespace/control bytes, and non-`https://` schemes.
#[kani::proof]
#[kani::unwind(12)]
pub fn prove_provider_url_injection_and_scheme_laws() {
    let buf: [u8; 10] = kani::any();
    let len: usize = kani::any();
    kani::assume(len <= 10);
    let slice = &buf[..len];

    let signin_res = validate_external_sign_in_url_bytes(slice);

    let mut has_at = false;
    let mut has_ws = false;
    let mut has_ctrl = false;
    let mut has_query = false;
    let mut has_fragment = false;
    let mut i = 0usize;
    while i < len {
        let b = slice[i];
        if b == b'@' {
            has_at = true;
        }
        if matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c) {
            has_ws = true;
        }
        if b < 0x20 || b == 0x7f {
            has_ctrl = true;
        }
        if b == b'?' {
            has_query = true;
        }
        if b == b'#' {
            has_fragment = true;
        }
        i += 1;
    }

    let is_https = slice.starts_with(b"https://");
    let is_http = slice.starts_with(b"http://");
    let is_file = slice.starts_with(b"file:");
    let is_data = slice.starts_with(b"data:");

    if has_at || has_ws || has_ctrl || has_query || has_fragment || is_file || is_data || !is_https
    {
        assert!(signin_res.is_err());
    }

    if is_http && !has_ws && !has_ctrl {
        assert_eq!(signin_res, Err(ProviderError::HttpsRequired));
    }

    if signin_res.is_ok() {
        assert!(len >= 9);
        assert!(is_https);
    }

    kani::cover!(signin_res.is_ok(), "https_accept_reachable");
    kani::cover!(
        signin_res == Err(ProviderError::HttpsRequired),
        "http_reject_reachable"
    );
    kani::cover!(
        matches!(
            signin_res,
            Err(ProviderError::EmbeddedCredentials
                | ProviderError::QueryNotAllowed
                | ProviderError::FragmentNotAllowed)
        ),
        "injection_chars_reject_reachable"
    );
    kani::cover!(
        matches!(
            signin_res,
            Err(ProviderError::WhitespaceNotAllowed | ProviderError::ControlCharNotAllowed)
        ),
        "ws_or_ctrl_reject_reachable"
    );
    kani::cover!(
        signin_res == Err(ProviderError::EmptyHost),
        "empty_host_reject_reachable"
    );
}

/// Loopback host oracle equivalence (host_len <= 15) and `http://` loopback-only enforcement.
#[kani::proof]
#[kani::unwind(17)]
pub fn prove_provider_loopback_host_laws() {
    let host_buf: [u8; 15] = kani::any();
    let host_len: usize = kani::any();
    kani::assume(host_len <= 15);
    let host = &host_buf[..host_len];

    let is_loopback = is_loopback_host_bytes(host);
    let spec_loopback = spec_is_loopback_host(host);
    assert_eq!(is_loopback, spec_loopback);

    kani::cover!(
        is_loopback && host.eq_ignore_ascii_case(b"localhost"),
        "loopback_localhost_reachable"
    );
    kani::cover!(is_loopback && host == b"[::1]", "loopback_ipv6_reachable");
    kani::cover!(
        is_loopback && host.starts_with(b"127."),
        "loopback_ipv4_reachable"
    );

    // Bounded `http://` loopback enforcement:
    // 1. Symbolic IPv4 `http://127.0.0.X` vs non-loopback `http://128.0.0.X` (constant non-'[' host).
    let is_127: bool = kani::any();
    let last_byte: u8 = kani::any();
    let url = [
        b'h',
        b't',
        b't',
        b'p',
        b':',
        b'/',
        b'/',
        b'1',
        b'2',
        if is_127 { b'7' } else { b'8' },
        b'.',
        b'0',
        b'.',
        b'0',
        b'.',
        last_byte,
    ];
    let http_res = validate_provider_url_bytes(&url, false);
    assert_eq!(http_res.is_ok(), is_127 && last_byte.is_ascii_digit());
    if !is_127 && last_byte.is_ascii_digit() {
        assert_eq!(http_res, Err(ProviderError::HttpsRequired));
    }
    kani::cover!(http_res.is_ok(), "loopback_http_accept_reachable");
    kani::cover!(
        http_res == Err(ProviderError::HttpsRequired),
        "remote_http_reject_reachable"
    );

    // 2. Concrete loopback `http://localhost` and `http://[::1]` accepted.
    assert!(validate_provider_url_bytes(b"http://localhost", false).is_ok());
    assert!(validate_provider_url_bytes(b"http://[::1]", false).is_ok());
}
