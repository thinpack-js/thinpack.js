use std::num::NonZeroU32;

use thinpack_ops::{JsBuffer, JsErrorBox, op2};

use super::cipher::cipher_error;
use super::{ShaDigest, blocking, invalid_digest};

fn pbkdf2_derive(
    digest_name: &str,
    password: &[u8],
    salt: &[u8],
    iterations: u32,
    keylen: u32,
) -> Result<Vec<u8>, JsErrorBox> {
    let algorithm = match ShaDigest::parse(digest_name) {
        Some(ShaDigest::Sha1) => ring::pbkdf2::PBKDF2_HMAC_SHA1,
        Some(ShaDigest::Sha256) => ring::pbkdf2::PBKDF2_HMAC_SHA256,
        Some(ShaDigest::Sha384) => ring::pbkdf2::PBKDF2_HMAC_SHA384,
        Some(ShaDigest::Sha512) => ring::pbkdf2::PBKDF2_HMAC_SHA512,
        None => return Err(invalid_digest(digest_name)),
    };
    let iterations = NonZeroU32::new(iterations).ok_or_else(|| cipher_error("ERR_OUT_OF_RANGE"))?;
    let mut output = vec![0u8; keylen as usize];
    ring::pbkdf2::derive(algorithm, iterations, salt, password, &mut output);
    Ok(output)
}

#[op2]
#[buffer]
pub(super) fn op_crypto_pbkdf2(
    #[string] digest_name: &str,
    #[buffer] password: &[u8],
    #[buffer] salt: &[u8],
    #[smi] iterations: u32,
    #[smi] keylen: u32,
) -> Result<Vec<u8>, JsErrorBox> {
    pbkdf2_derive(digest_name, password, salt, iterations, keylen)
}

/// The async KDF forms must not stall the event loop for the duration of the
/// derivation, so the shared implementation runs in a blocking task.
#[op2(async(lazy))]
#[buffer]
pub(super) async fn op_crypto_pbkdf2_async(
    #[string] digest_name: String,
    #[buffer] password: JsBuffer,
    #[buffer] salt: JsBuffer,
    #[smi] iterations: u32,
    #[smi] keylen: u32,
) -> Result<Vec<u8>, JsErrorBox> {
    let password = password.into_vec();
    let salt = salt.into_vec();
    blocking(move || pbkdf2_derive(&digest_name, &password, &salt, iterations, keylen)).await
}

fn scrypt_derive(
    password: &[u8],
    salt: &[u8],
    log_n: u32,
    r: u32,
    p: u32,
    keylen: u32,
) -> Result<Vec<u8>, JsErrorBox> {
    let log_n =
        u8::try_from(log_n).map_err(|_| cipher_error("ERR_CRYPTO_INVALID_SCRYPT_PARAMS"))?;
    let params = scrypt::Params::new(log_n, r, p)
        .map_err(|_| cipher_error("ERR_CRYPTO_INVALID_SCRYPT_PARAMS"))?;
    let mut output = vec![0u8; keylen as usize];
    scrypt::scrypt(password, salt, &params, &mut output)
        .map_err(|_| cipher_error("ERR_CRYPTO_INVALID_SCRYPT_PARAMS"))?;
    Ok(output)
}

#[op2]
#[buffer]
pub(super) fn op_crypto_scrypt(
    #[buffer] password: &[u8],
    #[buffer] salt: &[u8],
    #[smi] log_n: u32,
    #[smi] r: u32,
    #[smi] p: u32,
    #[smi] keylen: u32,
) -> Result<Vec<u8>, JsErrorBox> {
    scrypt_derive(password, salt, log_n, r, p, keylen)
}

#[op2(async(lazy))]
#[buffer]
pub(super) async fn op_crypto_scrypt_async(
    #[buffer] password: JsBuffer,
    #[buffer] salt: JsBuffer,
    #[smi] log_n: u32,
    #[smi] r: u32,
    #[smi] p: u32,
    #[smi] keylen: u32,
) -> Result<Vec<u8>, JsErrorBox> {
    let password = password.into_vec();
    let salt = salt.into_vec();
    blocking(move || scrypt_derive(&password, &salt, log_n, r, p, keylen)).await
}

struct HkdfLength(usize);

impl ring::hkdf::KeyType for HkdfLength {
    fn len(&self) -> usize {
        self.0
    }
}

fn hkdf_expand(
    digest_name: &str,
    ikm: &[u8],
    salt: &[u8],
    info: &[u8],
    keylen: u32,
) -> Result<Vec<u8>, JsErrorBox> {
    let algorithm = match ShaDigest::parse(digest_name) {
        Some(ShaDigest::Sha1) => ring::hkdf::HKDF_SHA1_FOR_LEGACY_USE_ONLY,
        Some(ShaDigest::Sha256) => ring::hkdf::HKDF_SHA256,
        Some(ShaDigest::Sha384) => ring::hkdf::HKDF_SHA384,
        Some(ShaDigest::Sha512) => ring::hkdf::HKDF_SHA512,
        None => return Err(invalid_digest(digest_name)),
    };
    let salt = ring::hkdf::Salt::new(algorithm, salt);
    let prk = salt.extract(ikm);
    let mut output = vec![0u8; keylen as usize];
    prk.expand(&[info], HkdfLength(keylen as usize))
        .and_then(|okm| okm.fill(&mut output))
        .map_err(|_| invalid_digest("hkdf"))?;
    Ok(output)
}

#[op2]
#[buffer]
pub(super) fn op_crypto_hkdf(
    #[string] digest_name: &str,
    #[buffer] ikm: &[u8],
    #[buffer] salt: &[u8],
    #[buffer] info: &[u8],
    #[smi] keylen: u32,
) -> Result<Vec<u8>, JsErrorBox> {
    hkdf_expand(digest_name, ikm, salt, info, keylen)
}

const HKDF_INLINE_LIMIT: usize = 1024;

#[op2(async(lazy))]
#[buffer]
pub(super) async fn op_crypto_hkdf_async(
    #[string] digest_name: String,
    #[buffer] ikm: JsBuffer,
    #[buffer] salt: JsBuffer,
    #[buffer] info: JsBuffer,
    #[smi] keylen: u32,
) -> Result<Vec<u8>, JsErrorBox> {
    let ikm = ikm.into_vec();
    let salt = salt.into_vec();
    let info = info.into_vec();
    if ikm.len() <= HKDF_INLINE_LIMIT
        && salt.len() <= HKDF_INLINE_LIMIT
        && info.len() <= HKDF_INLINE_LIMIT
        && keylen as usize <= HKDF_INLINE_LIMIT
    {
        return hkdf_expand(&digest_name, &ikm, &salt, &info, keylen);
    }
    blocking(move || hkdf_expand(&digest_name, &ikm, &salt, &info, keylen)).await
}
