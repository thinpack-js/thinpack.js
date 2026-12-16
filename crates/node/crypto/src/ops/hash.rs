use hmac::{Hmac, KeyInit as _, Mac as _};
use md5::{Digest as _, Md5};
use ring::{digest, hmac as ring_hmac};
use thinpack_ops::{JsErrorBox, op2};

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

fn hash(name: &str, data: &[u8]) -> Result<Vec<u8>, JsErrorBox> {
    if name.eq_ignore_ascii_case("md5") {
        return Ok(Md5::digest(data).to_vec());
    }
    let algorithm = digest_algorithm(name).ok_or_else(|| invalid_digest(name))?;
    Ok(digest::digest(algorithm, data).as_ref().to_vec())
}

fn hmac_md5(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut mac = Hmac::<Md5>::new_from_slice(key).expect("HMAC accepts keys of any length");
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

fn hmac(name: &str, key: &[u8], data: &[u8]) -> Result<Vec<u8>, JsErrorBox> {
    if name.eq_ignore_ascii_case("md5") {
        return Ok(hmac_md5(key, data));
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
}
