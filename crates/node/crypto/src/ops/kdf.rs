use std::num::NonZeroU32;

use hmac::{KeyInit as _, Mac as _, SimpleHmac};
use sha2::Sha224;
use thinpack_ops::{JsBuffer, JsErrorBox, op2};

use super::cipher::cipher_error;
use super::{ShaDigest, blocking, invalid_digest};

/// RFC 8018 §5.2 PBKDF2 with HMAC-SHA-224 (`ring::pbkdf2` omits SHA-224).
fn pbkdf2_sha224(password: &[u8], salt: &[u8], iterations: u32, keylen: usize) -> Vec<u8> {
    let base = SimpleHmac::<Sha224>::new_from_slice(password).expect("HMAC accepts any key length");
    let mut output = vec![0u8; keylen];
    for (index, chunk) in output.chunks_mut(28).enumerate() {
        let block = u32::try_from(index + 1).expect("PBKDF2 block index fits in u32");
        let mut mac = base.clone();
        mac.update(salt);
        mac.update(&block.to_be_bytes());
        let mut u = mac.finalize().into_bytes();
        let mut t = u;
        for _ in 1..iterations {
            let mut mac = base.clone();
            mac.update(&u);
            u = mac.finalize().into_bytes();
            for (acc, byte) in t.iter_mut().zip(&u) {
                *acc ^= *byte;
            }
        }
        chunk.copy_from_slice(&t[..chunk.len()]);
    }
    output
}

fn pbkdf2_derive(
    digest_name: &str,
    password: &[u8],
    salt: &[u8],
    iterations: u32,
    keylen: u32,
) -> Result<Vec<u8>, JsErrorBox> {
    let digest = ShaDigest::parse(digest_name).ok_or_else(|| invalid_digest(digest_name))?;
    let iterations = NonZeroU32::new(iterations).ok_or_else(|| cipher_error("ERR_OUT_OF_RANGE"))?;
    let algorithm = match digest {
        ShaDigest::Sha1 => ring::pbkdf2::PBKDF2_HMAC_SHA1,
        ShaDigest::Sha224 => {
            return Ok(pbkdf2_sha224(
                password,
                salt,
                iterations.get(),
                keylen as usize,
            ));
        }
        ShaDigest::Sha256 => ring::pbkdf2::PBKDF2_HMAC_SHA256,
        ShaDigest::Sha384 => ring::pbkdf2::PBKDF2_HMAC_SHA384,
        ShaDigest::Sha512 => ring::pbkdf2::PBKDF2_HMAC_SHA512,
    };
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

/// RFC 5869 HKDF-Extract and HKDF-Expand with HMAC-SHA-224 (`ring::hkdf` omits SHA-224).
fn hkdf_sha224(ikm: &[u8], salt: &[u8], info: &[u8], keylen: usize) -> Result<Vec<u8>, JsErrorBox> {
    if keylen > 255 * 28 {
        return Err(invalid_digest("hkdf"));
    }
    let mut extract = SimpleHmac::<Sha224>::new_from_slice(salt).expect("HMAC accepts any key");
    extract.update(ikm);
    let prk = extract.finalize().into_bytes();
    let base = SimpleHmac::<Sha224>::new_from_slice(&prk).expect("HMAC accepts any key");
    let mut output = vec![0u8; keylen];
    let mut prev = [0u8; 28];
    for (index, chunk) in output.chunks_mut(28).enumerate() {
        let mut mac = base.clone();
        if index > 0 {
            mac.update(&prev);
        }
        mac.update(info);
        let counter = u8::try_from(index + 1).expect("HKDF counter <= 255");
        mac.update(&[counter]);
        let next = mac.finalize().into_bytes();
        prev.copy_from_slice(&next);
        chunk.copy_from_slice(&prev[..chunk.len()]);
    }
    Ok(output)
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
        Some(ShaDigest::Sha224) => return hkdf_sha224(ikm, salt, info, keylen as usize),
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

#[cfg(test)]
mod tests {
    use super::{hkdf_expand, pbkdf2_derive};

    fn hex(bytes: &[u8]) -> String {
        use std::fmt::Write as _;

        bytes.iter().fold(String::new(), |mut output, byte| {
            write!(&mut output, "{byte:02x}").expect("write to String");
            output
        })
    }

    #[test]
    fn pbkdf2_and_hkdf_sha224_match_node_vectors() {
        assert_eq!(
            hex(&pbkdf2_derive("sha224", b"password", b"salt", 1, 20).expect("pbkdf2 c=1")),
            "3c198cbdb9464b7857966bd05b7bc92bc1cc4e6e"
        );
        assert_eq!(
            hex(&pbkdf2_derive("SHA-224", b"password", b"salt", 4096, 32).expect("pbkdf2 c=4096")),
            "218c453bf90635bd0a21a75d172703ff6108ef603f65bb821aedade1d6961683"
        );
        assert_eq!(
            hex(&hkdf_expand("sha224", b"ikm", b"salt", b"info", 20).expect("hkdf")),
            "907c85ca7147a0c8791edd4e386039ef23c71a3f"
        );
        assert_eq!(
            hex(&hkdf_expand("SHA-224", b"ikm", b"", b"info", 42).expect("hkdf multi-block")),
            "d56620fe6a522a53f8ff67a296b9366b9eabe63e7589bc54bc002ccd2c0b8ba716109918bc3eafb5b47c"
        );
    }
}
