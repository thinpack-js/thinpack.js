use hmac::{Hmac, KeyInit as _, Mac as _};
use md5::{Digest as _, Md5};
use ring::{digest, hmac as ring_hmac};
use thinpack_ops::{JsErrorBox, op2};

use super::blake2::{blake2b512, blake2s256};
use super::{ShaDigest, blocking, invalid_digest};

fn digest_algorithm(name: &str) -> Option<&'static digest::Algorithm> {
    Some(match ShaDigest::parse(name)? {
        ShaDigest::Sha1 => &digest::SHA1_FOR_LEGACY_USE_ONLY,
        ShaDigest::Sha256 => &digest::SHA256,
        ShaDigest::Sha384 => &digest::SHA384,
        ShaDigest::Sha512 => &digest::SHA512,
    })
}

fn hmac_algorithm(name: &str) -> Option<ring_hmac::Algorithm> {
    Some(match ShaDigest::parse(name)? {
        ShaDigest::Sha1 => ring_hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY,
        ShaDigest::Sha256 => ring_hmac::HMAC_SHA256,
        ShaDigest::Sha384 => ring_hmac::HMAC_SHA384,
        ShaDigest::Sha512 => ring_hmac::HMAC_SHA512,
    })
}

const fn is_blake2b512(name: &str) -> bool {
    name.eq_ignore_ascii_case("blake2b512") || name.eq_ignore_ascii_case("blake2b-512")
}

const fn is_blake2s256(name: &str) -> bool {
    name.eq_ignore_ascii_case("blake2s256") || name.eq_ignore_ascii_case("blake2s-256")
}

pub(super) fn digest_len(name: &str) -> Option<usize> {
    if name.eq_ignore_ascii_case("md5") {
        Some(16)
    } else if is_blake2b512(name) {
        Some(64)
    } else if is_blake2s256(name) {
        Some(32)
    } else {
        ShaDigest::parse(name).map(|algorithm| match algorithm {
            ShaDigest::Sha1 => 20,
            ShaDigest::Sha256 => 32,
            ShaDigest::Sha384 => 48,
            ShaDigest::Sha512 => 64,
        })
    }
}

pub(super) fn hash(name: &str, data: &[u8]) -> Result<Vec<u8>, JsErrorBox> {
    if name.eq_ignore_ascii_case("md5") {
        return Ok(Md5::digest(data).to_vec());
    }
    if is_blake2b512(name) {
        return Ok(blake2b512(data).to_vec());
    }
    if is_blake2s256(name) {
        return Ok(blake2s256(data).to_vec());
    }
    let algorithm = digest_algorithm(name).ok_or_else(|| invalid_digest(name))?;
    Ok(digest::digest(algorithm, data).as_ref().to_vec())
}

fn hmac_md5(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut mac = Hmac::<Md5>::new_from_slice(key).expect("HMAC accepts keys of any length");
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

fn hmac_blake2(key: &[u8], data: &[u8], block: usize, digest: fn(&[u8]) -> Vec<u8>) -> Vec<u8> {
    let mut key_block = vec![0u8; block];
    if key.len() > block {
        let hashed = digest(key);
        key_block[..hashed.len()].copy_from_slice(&hashed);
    } else {
        key_block[..key.len()].copy_from_slice(key);
    }

    let mut inner = Vec::with_capacity(block + data.len());
    inner.extend(key_block.iter().map(|byte| byte ^ 0x36));
    inner.extend_from_slice(data);
    let inner_digest = digest(&inner);

    let mut outer = Vec::with_capacity(block + inner_digest.len());
    outer.extend(key_block.iter().map(|byte| byte ^ 0x5c));
    outer.extend_from_slice(&inner_digest);
    digest(&outer)
}

pub(super) fn hmac(name: &str, key: &[u8], data: &[u8]) -> Result<Vec<u8>, JsErrorBox> {
    if name.eq_ignore_ascii_case("md5") {
        return Ok(hmac_md5(key, data));
    }
    if is_blake2b512(name) {
        return Ok(hmac_blake2(key, data, 128, |data| {
            blake2b512(data).to_vec()
        }));
    }
    if is_blake2s256(name) {
        return Ok(hmac_blake2(key, data, 64, |data| blake2s256(data).to_vec()));
    }
    let algorithm = hmac_algorithm(name).ok_or_else(|| invalid_digest(name))?;
    let key = ring_hmac::Key::new(algorithm, key);
    Ok(ring_hmac::sign(&key, data).as_ref().to_vec())
}

#[op2]
#[buffer]
pub(super) fn op_crypto_hash(
    #[string] name: &str,
    #[buffer] data: &[u8],
) -> Result<Vec<u8>, JsErrorBox> {
    hash(name, data)
}

#[op2(async(lazy))]
#[buffer]
pub(super) async fn op_crypto_hash_async(
    #[string] name: String,
    #[buffer(copy)] data: Vec<u8>,
) -> Result<Vec<u8>, JsErrorBox> {
    blocking(move || hash(&name, &data)).await
}

#[op2]
#[buffer]
pub(super) fn op_crypto_hmac(
    #[string] name: &str,
    #[buffer] key: &[u8],
    #[buffer] data: &[u8],
) -> Result<Vec<u8>, JsErrorBox> {
    hmac(name, key, data)
}

#[op2(async(lazy))]
#[buffer]
pub(super) async fn op_crypto_hmac_async(
    #[string] name: String,
    #[buffer(copy)] key: Vec<u8>,
    #[buffer(copy)] data: Vec<u8>,
) -> Result<Vec<u8>, JsErrorBox> {
    blocking(move || hmac(&name, &key, &data)).await
}

#[cfg(test)]
mod tests {
    use super::{hash, hmac};

    fn hex(bytes: &[u8]) -> String {
        use std::fmt::Write as _;

        bytes.iter().fold(String::new(), |mut output, byte| {
            write!(&mut output, "{byte:02x}").expect("write to String");
            output
        })
    }

    #[test]
    fn hmac_md5_matches_rfc2202_vector() {
        // RFC 2202 test case 2: key = "Jefe", data = "what do ya want for nothing?"
        let mac = hmac("md5", b"Jefe", b"what do ya want for nothing?").expect("hmac md5");
        assert_eq!(
            mac,
            [
                0x75, 0x0c, 0x78, 0x3e, 0x6a, 0xb0, 0xb5, 0x03, 0xea, 0xa8, 0x6e, 0x31, 0x0a, 0x5d,
                0xb7, 0x38,
            ]
        );
    }

    #[test]
    fn hash_accepts_mixed_case_names() {
        let a = hash("SHA-256", b"abc").expect("SHA-256");
        let b = hash("sha256", b"abc").expect("sha256");
        assert_eq!(a, b);
        assert_eq!(a.len(), 32);
    }

    #[test]
    fn blake2_hashes_and_hmac_match_node_vectors() {
        let digest = hash("blake2b-512", b"abc").expect("blake2b512");
        assert_eq!(
            digest,
            [
                0xba, 0x80, 0xa5, 0x3f, 0x98, 0x1c, 0x4d, 0x0d, 0x6a, 0x27, 0x97, 0xb6, 0x9f, 0x12,
                0xf6, 0xe9, 0x4c, 0x21, 0x2f, 0x14, 0x68, 0x5a, 0xc4, 0xb7, 0x4b, 0x12, 0xbb, 0x6f,
                0xdb, 0xff, 0xa2, 0xd1, 0x7d, 0x87, 0xc5, 0x39, 0x2a, 0xab, 0x79, 0x2d, 0xc2, 0x52,
                0xd5, 0xde, 0x45, 0x33, 0xcc, 0x95, 0x18, 0xd3, 0x8a, 0xa8, 0xdb, 0xf1, 0x92, 0x5a,
                0xb9, 0x23, 0x86, 0xed, 0xd4, 0x00, 0x99, 0x23,
            ]
        );
        let digest = hash("BLAKE2S256", b"abc").expect("blake2s256");
        assert_eq!(
            digest,
            [
                0x50, 0x8c, 0x5e, 0x8c, 0x32, 0x7c, 0x14, 0xe2, 0xe1, 0xa7, 0x2b, 0xa3, 0x4e, 0xeb,
                0x45, 0x2f, 0x37, 0x45, 0x8b, 0x20, 0x9e, 0xd6, 0x3a, 0x29, 0x4d, 0x99, 0x9b, 0x4c,
                0x86, 0x67, 0x59, 0x82,
            ]
        );

        let mac = hmac("blake2b512", b"key", b"abc").expect("hmac blake2b512");
        assert_eq!(
            hex(&mac),
            "05cc4815438d5cfe68fff446b8df57828cc96189de4b4e928e3f06d815d64e5b\
             c15124a02ffd39859b3e2476da03bc0235ca86df623af2a5631779809e9fd04a"
        );
        let mac = hmac("blake2s-256", b"key", b"abc").expect("hmac blake2s256");
        assert_eq!(
            hex(&mac),
            "0018bfddc0c878b3e270c6e59b35af01e164a42d89499c9447a90b58a4d60eb3"
        );
    }
}
