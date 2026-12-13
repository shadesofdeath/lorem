//! Hashes through Windows CNG (BCrypt): MD5 for Last.fm request signatures (§16).

use windows::Win32::Security::Cryptography::{BCryptHash, BCRYPT_MD5_ALG_HANDLE};

use super::{SysError, SysResult};

/// MD5 digest of `data` (RFC 1321). Uses the MD5 pseudo-handle of BCrypt, so no
/// algorithm provider has to be opened or closed.
pub fn md5(data: &[u8]) -> SysResult<[u8; 16]> {
    let mut out = [0u8; 16];
    // SAFETY: the pseudo-handle needs no setup; `data` is only read and `out` is
    // exactly the 16-byte digest size of MD5. Both slices outlive the call.
    let status = unsafe { BCryptHash(BCRYPT_MD5_ALG_HANDLE, None, data, &mut out) };
    if status.is_err() {
        return Err(SysError::new(status.0, "MD5 hash failed"));
    }
    Ok(out)
}

/// MD5 of `data` as 32 lower-case hex digits; empty if CNG fails (logged), which
/// makes every signed request fail visibly instead of being sent unsigned.
pub fn md5_hex(data: &[u8]) -> String {
    match md5(data) {
        Ok(d) => d.iter().map(|b| format!("{b:02x}")).collect(),
        Err(e) => {
            crate::log_warn!("md5: {e}");
            String::new()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc_1321_test_suite() {
        // RFC 1321, appendix A.5.
        let cases: [(&str, &str); 7] = [
            ("", "d41d8cd98f00b204e9800998ecf8427e"),
            ("a", "0cc175b9c0f1b6a831c399e269772661"),
            ("abc", "900150983cd24fb0d6963f7d28e17f72"),
            ("message digest", "f96b697d7cb7938d525a2f31aaf161d0"),
            (
                "abcdefghijklmnopqrstuvwxyz",
                "c3fcd3d76192e4007dfb496cca67e13b",
            ),
            (
                "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789",
                "d174ab98d277d9f5a5611c2c9f419d9f",
            ),
            (
                "12345678901234567890123456789012345678901234567890123456789012345678901234567890",
                "57edf4a22be3c955ac49da2e2107b67a",
            ),
        ];
        for (input, want) in cases {
            assert_eq!(md5_hex(input.as_bytes()), want, "{input:?}");
        }
    }

    #[test]
    fn longer_and_binary_inputs() {
        assert_eq!(
            md5_hex(b"The quick brown fox jumps over the lazy dog"),
            "9e107d9d372bb6826bd81d3542a419d6"
        );
        assert_eq!(md5_hex(&[b'a'; 1000]), "cabe45dcc9ae5b66ba86600cca6b8ba8");
        let raw = md5(b"abc").unwrap();
        assert_eq!(raw[0], 0x90);
        assert_eq!(raw[15], 0x72);
    }

    #[test]
    fn matches_the_signature_hash_of_the_lastfm_client() {
        // The Last.fm signer takes any `Fn(&[u8]) -> String`; this one is used in
        // the app, so its signature must match the documented example format.
        let params = [("method", "auth.getToken"), ("api_key", "k")]
            .map(|(k, v)| (k.to_string(), v.to_string()));
        let sig = crate::integrations::lastfm::signature(&params, "s", &md5_hex);
        assert_eq!(sig, md5_hex(b"api_keykmethodauth.getTokens"));
        assert_eq!(sig.len(), 32);
    }
}
