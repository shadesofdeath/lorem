//! Hashes through Windows CNG (BCrypt): MD5 for Last.fm request signatures (§16) and,
//! incrementally ([`Md5`]), for checksums of whole audio streams (FLAC STREAMINFO);
//! SHA-1 for MusicBrainz disc IDs (Faz 39).

use windows::Win32::Security::Cryptography::{
    BCryptCreateHash, BCryptDestroyHash, BCryptFinishHash, BCryptHash, BCryptHashData,
    BCRYPT_HASH_HANDLE, BCRYPT_MD5_ALG_HANDLE, BCRYPT_SHA1_ALG_HANDLE,
};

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

/// SHA-1 digest of `data` (FIPS 180-4), through the SHA-1 pseudo-handle of BCrypt.
pub fn sha1(data: &[u8]) -> SysResult<[u8; 20]> {
    let mut out = [0u8; 20];
    // SAFETY: the pseudo-handle needs no setup; `data` is only read and `out` is
    // exactly the 20-byte digest size of SHA-1. Both slices outlive the call.
    let status = unsafe { BCryptHash(BCRYPT_SHA1_ALG_HANDLE, None, data, &mut out) };
    if status.is_err() {
        return Err(SysError::new(status.0, "SHA-1 hash failed"));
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

/// Incremental MD5: feed data in pieces with [`Md5::update`], then [`Md5::finish`].
pub struct Md5 {
    handle: BCRYPT_HASH_HANDLE,
}

// SAFETY: a CNG hash object is not bound to the thread that created it. `Md5` owns its
// handle exclusively and every use goes through `&mut self` or `self`, so the object is
// never used from two threads at the same time.
unsafe impl Send for Md5 {}

impl Md5 {
    pub fn new() -> SysResult<Md5> {
        let mut handle = BCRYPT_HASH_HANDLE::default();
        // SAFETY: the MD5 pseudo-handle needs no setup; without a hash-object buffer CNG
        // allocates the object itself (Windows 10 and later). `handle` receives it.
        let status = unsafe { BCryptCreateHash(BCRYPT_MD5_ALG_HANDLE, &mut handle, None, None, 0) };
        if status.is_err() {
            return Err(SysError::new(status.0, "MD5 hash failed"));
        }
        Ok(Md5 { handle })
    }

    /// Adds `data` to the digest.
    pub fn update(&mut self, data: &[u8]) -> SysResult<()> {
        // The length parameter is 32-bit: feed very large inputs in pieces.
        for chunk in data.chunks(1 << 30) {
            // SAFETY: `handle` is a live hash object owned by `self`; `chunk` is only read
            // and outlives the call.
            let status = unsafe { BCryptHashData(self.handle, chunk, 0) };
            if status.is_err() {
                return Err(SysError::new(status.0, "MD5 hash failed"));
            }
        }
        Ok(())
    }

    /// The digest of everything passed to [`Md5::update`].
    pub fn finish(self) -> SysResult<[u8; 16]> {
        let mut out = [0u8; 16];
        // SAFETY: `handle` is live; `out` is exactly the 16-byte digest size of MD5.
        let status = unsafe { BCryptFinishHash(self.handle, &mut out, 0) };
        if status.is_err() {
            return Err(SysError::new(status.0, "MD5 hash failed"));
        }
        Ok(out)
    }
}

impl Drop for Md5 {
    fn drop(&mut self) {
        // SAFETY: the handle came from BCryptCreateHash and is destroyed exactly once,
        // here; nothing uses it afterwards.
        let _ = unsafe { BCryptDestroyHash(self.handle) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha1_matches_the_fips_examples() {
        let hex = |d: [u8; 20]| d.iter().map(|b| format!("{b:02x}")).collect::<String>();
        assert_eq!(
            hex(sha1(b"abc").unwrap()),
            "a9993e364706816aba3e25717850c26c9cd0d89d"
        );
        assert_eq!(
            hex(sha1(b"").unwrap()),
            "da39a3ee5e6b4b0d3255bfef95601890afd80709"
        );
    }

    #[test]
    fn incremental_digest_matches_the_one_shot_digest() {
        let data: Vec<u8> = (0..100_003u32)
            .map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8)
            .collect();
        let whole = md5(&data).unwrap();
        for piece in [1usize, 7, 64, 4096, 100_003] {
            let mut h = Md5::new().unwrap();
            for chunk in data.chunks(piece) {
                h.update(chunk).unwrap();
            }
            assert_eq!(h.finish().unwrap(), whole, "pieces of {piece}");
        }
        let empty = Md5::new().unwrap().finish().unwrap();
        assert_eq!(empty, md5(b"").unwrap());
        let mut abc = Md5::new().unwrap();
        abc.update(b"a").unwrap();
        abc.update(b"").unwrap();
        abc.update(b"bc").unwrap();
        assert_eq!(abc.finish().unwrap(), md5(b"abc").unwrap());
        // Dropping an unfinished hash releases it.
        let mut dropped = Md5::new().unwrap();
        dropped.update(&data).unwrap();
        drop(dropped);
        fn assert_send<T: Send>() {}
        assert_send::<Md5>();
    }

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
