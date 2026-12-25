use getrandom::SysRng;
use pkcs8::DecodePrivateKey as _;
use ring::digest as ring_digest;
use ring::rand::SystemRandom;
use ring::signature;
use rsa::Pkcs1v15Sign;
use spki::DecodePublicKey as _;
use subtle::ConstantTimeEq as _;
use thinpack_ops::{JsErrorBox, OpState, op2};

use super::keys::PssRestrictions;
use super::{ShaDigest, blocking, hash, keys, rsa_cipher};

/// RFC 8017 §9.2 Note 1 `DigestInfo` DER prefixes for PKCS#1 v1.5 signatures.
fn pkcs1v15_scheme(digest: ShaDigest) -> Pkcs1v15Sign {
    const SHA1: &[u8] = &[
        0x30, 0x21, 0x30, 0x09, 0x06, 0x05, 0x2b, 0x0e, 0x03, 0x02, 0x1a, 0x05, 0x00, 0x04, 0x14,
    ];
    const SHA224: &[u8] = &[
        0x30, 0x2d, 0x30, 0x0d, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x04,
        0x05, 0x00, 0x04, 0x1c,
    ];
    const SHA256: &[u8] = &[
        0x30, 0x31, 0x30, 0x0d, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x01,
        0x05, 0x00, 0x04, 0x20,
    ];
    const SHA384: &[u8] = &[
        0x30, 0x41, 0x30, 0x0d, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x02,
        0x05, 0x00, 0x04, 0x30,
    ];
    const SHA512: &[u8] = &[
        0x30, 0x51, 0x30, 0x0d, 0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x03,
        0x05, 0x00, 0x04, 0x40,
    ];

    let prefix = match digest {
        ShaDigest::Sha1 => SHA1,
        ShaDigest::Sha224 => SHA224,
        ShaDigest::Sha256 => SHA256,
        ShaDigest::Sha384 => SHA384,
        ShaDigest::Sha512 => SHA512,
    };
    Pkcs1v15Sign {
        hash_len: Some(digest.digest_len()),
        prefix: Box::from(prefix),
    }
}

const RSA_PKCS1_PSS_PADDING: i32 = 6;
const RSA_PSS_SALTLEN_DIGEST: i32 = -1;
const RSA_PSS_SALTLEN_MAX_SIGN: i32 = -2;
const RSA_PSS_SALTLEN_AUTO: i32 = -2;

fn digest_not_allowed() -> JsErrorBox {
    JsErrorBox::coded(
        "ERR_OSSL_DIGEST_NOT_ALLOWED",
        "error:1C8000AE:Provider routines::digest not allowed",
    )
}

fn unsupported_padding() -> JsErrorBox {
    JsErrorBox::coded(
        "ERR_OSSL_ILLEGAL_OR_UNSUPPORTED_PADDING_MODE",
        "error:1C8000A5:Provider routines::illegal or unsupported padding mode",
    )
}

fn saltlen_too_small() -> JsErrorBox {
    JsErrorBox::coded(
        "ERR_OSSL_PSS_SALTLEN_TOO_SMALL",
        "error:1C8000AC:Provider routines::pss saltlen too small",
    )
}

fn invalid_salt_length() -> JsErrorBox {
    JsErrorBox::coded(
        "ERR_OSSL_INVALID_SALT_LENGTH",
        "error:1C800070:Provider routines::invalid salt length",
    )
}

fn data_too_large() -> JsErrorBox {
    JsErrorBox::coded(
        "ERR_OSSL_RSA_DATA_TOO_LARGE_FOR_KEY_SIZE",
        "error:0200006E:rsa routines::data too large for key size",
    )
}

fn check_pss_padding(padding: Option<i32>) -> Result<(), JsErrorBox> {
    if matches!(padding, Some(value) if value != RSA_PKCS1_PSS_PADDING) {
        return Err(unsupported_padding());
    }
    Ok(())
}

fn pss_digest(algorithm: &str) -> Option<ShaDigest> {
    algorithm
        .strip_prefix("rsa-pss-")
        .and_then(ShaDigest::parse)
}

fn pss_dimensions(key: &impl rsa::traits::PublicKeyParts) -> (usize, usize, u8) {
    let k = key.size();
    let em_bits = (key.n().bit_width() as usize).saturating_sub(1);
    let em_len = em_bits.div_ceil(8);
    let zero_bits = u8::try_from(8 * em_len - em_bits).expect("zero bits <= 7");
    (k, em_len, 0xffu8 >> zero_bits)
}

fn resolve_pss_sign_params(
    req_hash: ShaDigest,
    restrictions: Option<PssRestrictions>,
    req_salt: Option<i32>,
    max_salt: usize,
) -> Result<(ShaDigest, usize), JsErrorBox> {
    let h_len = req_hash.digest_len();
    if let Some(restrictions) = restrictions {
        if restrictions.hash != Some(req_hash) {
            return Err(digest_not_allowed());
        }
        let mgf1_hash = restrictions.mgf1_hash.ok_or_else(digest_not_allowed)?;
        let min_salt = restrictions.salt_len as usize;
        let salt_len = match req_salt {
            None => min_salt,
            Some(RSA_PSS_SALTLEN_DIGEST) => h_len,
            Some(n) if n >= 0 => usize::try_from(n).map_err(|_| invalid_salt_length())?,
            Some(_) => return Err(invalid_salt_length()),
        };
        if salt_len < min_salt {
            return Err(saltlen_too_small());
        }
        if salt_len > max_salt {
            return Err(data_too_large());
        }
        Ok((mgf1_hash, salt_len))
    } else {
        let salt_len = match req_salt {
            None | Some(RSA_PSS_SALTLEN_MAX_SIGN) => max_salt,
            Some(RSA_PSS_SALTLEN_DIGEST) => h_len,
            Some(n) if n >= 0 => usize::try_from(n).map_err(|_| invalid_salt_length())?,
            Some(_) => return Err(invalid_salt_length()),
        };
        if salt_len > max_salt {
            return Err(data_too_large());
        }
        Ok((req_hash, salt_len))
    }
}

enum VerifySalt {
    Exact(usize),
    Min(usize),
}

fn resolve_pss_verify_params(
    req_hash: ShaDigest,
    restrictions: Option<PssRestrictions>,
    req_salt: Option<i32>,
) -> Result<(ShaDigest, VerifySalt), JsErrorBox> {
    let h_len = req_hash.digest_len();
    if let Some(restrictions) = restrictions {
        if restrictions.hash != Some(req_hash) {
            return Err(digest_not_allowed());
        }
        let mgf1_hash = restrictions.mgf1_hash.ok_or_else(digest_not_allowed)?;
        let min_salt = restrictions.salt_len as usize;
        let rule = match req_salt {
            None => VerifySalt::Exact(min_salt),
            Some(RSA_PSS_SALTLEN_DIGEST) => {
                if h_len < min_salt {
                    return Err(saltlen_too_small());
                }
                VerifySalt::Exact(h_len)
            }
            Some(RSA_PSS_SALTLEN_AUTO) => VerifySalt::Min(min_salt),
            Some(n) if n >= 0 => {
                let salt_len = usize::try_from(n).map_err(|_| invalid_salt_length())?;
                if salt_len < min_salt {
                    return Err(saltlen_too_small());
                }
                VerifySalt::Exact(salt_len)
            }
            Some(_) => return Err(invalid_salt_length()),
        };
        Ok((mgf1_hash, rule))
    } else {
        let rule = match req_salt {
            None | Some(RSA_PSS_SALTLEN_AUTO) => VerifySalt::Min(0),
            Some(RSA_PSS_SALTLEN_DIGEST) => VerifySalt::Exact(h_len),
            Some(n) if n >= 0 => {
                VerifySalt::Exact(usize::try_from(n).map_err(|_| invalid_salt_length())?)
            }
            Some(_) => return Err(invalid_salt_length()),
        };
        Ok((req_hash, rule))
    }
}

/// RFC 8017 §9.1.1 EMSA-PSS-ENCODE + blinded RSA signature primitive over a precomputed digest.
fn sign_rsa_pss_prehash(
    key_der: &[u8],
    m_hash: &[u8],
    req_hash: ShaDigest,
    padding: Option<i32>,
    req_salt: Option<i32>,
) -> Result<Vec<u8>, JsErrorBox> {
    check_pss_padding(padding)?;
    let (key, restrictions) = keys::rsa_private_key_pss(key_der)?;
    let (k, em_len, msb_mask) = pss_dimensions(&key);
    let h_len = req_hash.digest_len();
    if m_hash.len() != h_len {
        return Err(JsErrorBox::coded(
            "ERR_CRYPTO_SIGN",
            "digest length mismatch",
        ));
    }
    let max_salt = em_len.checked_sub(h_len + 2).ok_or_else(data_too_large)?;
    let (mgf1_hash, salt_len) =
        resolve_pss_sign_params(req_hash, restrictions, req_salt, max_salt)?;

    let mut salt = vec![0u8; salt_len];
    if salt_len > 0 {
        super::fill_random(&mut salt)?;
    }

    let mut m_prime = Vec::with_capacity(8 + h_len + salt_len);
    m_prime.extend_from_slice(&[0u8; 8]);
    m_prime.extend_from_slice(m_hash);
    m_prime.extend_from_slice(&salt);
    let mut h = [0u8; 64];
    hash::hash_into(req_hash.as_str(), &m_prime, &mut h)?;

    let db_len = em_len - h_len - 1;
    let mut encoded = vec![0u8; k];
    let offset = k - em_len;
    let db = &mut encoded[offset..offset + db_len];
    db[db_len - salt_len - 1] = 0x01;
    db[db_len - salt_len..].copy_from_slice(&salt);
    rsa_cipher::mgf1_xor(db, &h[..h_len], mgf1_hash.as_str())?;
    db[0] &= msb_mask;
    encoded[offset + db_len..offset + db_len + h_len].copy_from_slice(&h[..h_len]);
    encoded[k - 1] = 0xbc;
    rsa_cipher::private_transform(&key, &encoded)
}

fn sign_rsa_pss(
    key_der: &[u8],
    data: &[u8],
    req_hash: ShaDigest,
    padding: Option<i32>,
    req_salt: Option<i32>,
) -> Result<Vec<u8>, JsErrorBox> {
    check_pss_padding(padding)?;
    let mut m_hash = [0u8; 64];
    let h_len = hash::hash_into(req_hash.as_str(), data, &mut m_hash)?;
    sign_rsa_pss_prehash(key_der, &m_hash[..h_len], req_hash, padding, req_salt)
}

/// RFC 8017 §9.1.2 EMSA-PSS-VERIFY with key restriction enforcement over a precomputed digest.
fn verify_rsa_pss_prehash(
    key_der: &[u8],
    sig: &[u8],
    m_hash: &[u8],
    req_hash: ShaDigest,
    padding: Option<i32>,
    req_salt: Option<i32>,
) -> Result<bool, JsErrorBox> {
    check_pss_padding(padding)?;
    let (key, restrictions) = keys::rsa_public_key_pss(key_der)?;
    let (mgf1_hash, salt_rule) = resolve_pss_verify_params(req_hash, restrictions, req_salt)?;

    let (k, em_len, msb_mask) = pss_dimensions(&key);
    let h_len = req_hash.digest_len();
    if sig.len() != k || m_hash.len() != h_len || em_len < h_len + 2 {
        return Ok(false);
    }
    if let VerifySalt::Exact(expected) = salt_rule
        && em_len < h_len + expected + 2
    {
        return Ok(false);
    }
    let Ok(mut full_em) = rsa_cipher::public_transform(&key, sig) else {
        return Ok(false);
    };
    let offset = k - em_len;
    if full_em[..offset].iter().any(|&byte| byte != 0) {
        return Ok(false);
    }
    let em = &mut full_em[offset..];
    if em[em_len - 1] != 0xbc {
        return Ok(false);
    }
    let db_len = em_len - h_len - 1;
    let (db, tail) = em.split_at_mut(db_len);
    let h = &tail[..h_len];
    if db[0] & !msb_mask != 0 {
        return Ok(false);
    }

    rsa_cipher::mgf1_xor(db, h, mgf1_hash.as_str())?;
    db[0] &= msb_mask;
    let Some(separator) = db.iter().position(|&byte| byte != 0) else {
        return Ok(false);
    };
    if db[separator] != 0x01 {
        return Ok(false);
    }
    let salt = &db[separator + 1..];
    let salt_ok = match salt_rule {
        VerifySalt::Exact(expected) => salt.len() == expected,
        VerifySalt::Min(min) => salt.len() >= min,
    };
    if !salt_ok {
        return Ok(false);
    }

    let mut m_prime = Vec::with_capacity(8 + h_len + salt.len());
    m_prime.extend_from_slice(&[0u8; 8]);
    m_prime.extend_from_slice(m_hash);
    m_prime.extend_from_slice(salt);
    let mut expected_h = [0u8; 64];
    hash::hash_into(req_hash.as_str(), &m_prime, &mut expected_h)?;
    Ok(bool::from(h.ct_eq(&expected_h[..h_len])))
}

fn verify_rsa_pss(
    key_der: &[u8],
    sig: &[u8],
    data: &[u8],
    req_hash: ShaDigest,
    padding: Option<i32>,
    req_salt: Option<i32>,
) -> Result<bool, JsErrorBox> {
    check_pss_padding(padding)?;
    let mut m_hash = [0u8; 64];
    let h_len = hash::hash_into(req_hash.as_str(), data, &mut m_hash)?;
    verify_rsa_pss_prehash(key_der, sig, &m_hash[..h_len], req_hash, padding, req_salt)
}

fn sign_rsa(
    key: &[u8],
    data: &[u8],
    padding: &'static dyn signature::RsaEncoding,
) -> Result<Vec<u8>, JsErrorBox> {
    let pair = signature::RsaKeyPair::from_pkcs8(key)
        .map_err(|error| JsErrorBox::coded("ERR_CRYPTO_INVALID_KEY", error))?;
    let rng = SystemRandom::new();
    let mut signature_bytes = vec![0u8; pair.public().modulus_len()];
    pair.sign(padding, &rng, data, &mut signature_bytes)
        .map_err(|error| JsErrorBox::coded("ERR_CRYPTO_SIGN", error))?;
    Ok(signature_bytes)
}

fn reject_unsupported_ec(algorithm: &str) -> Result<(), JsErrorBox> {
    if algorithm.starts_with("ecdsa-")
        && !matches!(algorithm, "ecdsa-p256-sha256" | "ecdsa-p384-sha384")
    {
        return Err(JsErrorBox::coded(
            "ERR_CRYPTO_UNSUPPORTED_OPERATION",
            format!("unsupported algorithm {algorithm}"),
        ));
    }
    Ok(())
}

fn sign_rsa_pkcs1(key: &[u8], digest: &[u8], scheme: Pkcs1v15Sign) -> Result<Vec<u8>, JsErrorBox> {
    let (key, is_pss) = keys::rsa_private_key(key)?;
    if is_pss {
        return Err(unsupported_padding());
    }
    key.sign_with_rng(&mut SysRng, scheme, digest)
        .map_err(|error| JsErrorBox::coded("ERR_CRYPTO_SIGN", error))
}

fn verify_rsa_pkcs1(
    key: &[u8],
    digest: &[u8],
    signature: &[u8],
    scheme: Pkcs1v15Sign,
) -> Result<bool, JsErrorBox> {
    let key = keys::rsa_pkcs1_public_key(key)?;
    Ok(key.verify(scheme, digest, signature).is_ok())
}

fn sign(
    algorithm: &str,
    key: &[u8],
    data: &[u8],
    padding: Option<i32>,
    salt_length: Option<i32>,
) -> Result<Vec<u8>, JsErrorBox> {
    if let Some(req_hash) = pss_digest(algorithm) {
        return sign_rsa_pss(key, data, req_hash, padding, salt_length);
    }
    match algorithm {
        "rsa-sha1" => {
            let digest = ring_digest::digest(&ring_digest::SHA1_FOR_LEGACY_USE_ONLY, data);
            return sign_rsa_pkcs1(key, digest.as_ref(), pkcs1v15_scheme(ShaDigest::Sha1));
        }
        "rsa-sha224" => {
            let mut digest = [0u8; 64];
            let len = hash::hash_into("sha224", data, &mut digest)?;
            return sign_rsa_pkcs1(key, &digest[..len], pkcs1v15_scheme(ShaDigest::Sha224));
        }
        _ => {}
    }
    reject_unsupported_ec(algorithm)?;
    let normalized = super::keys::normalize_private_key_der(key)?;
    let key = normalized.as_deref().unwrap_or(key);
    let invalid =
        |error: ring::error::KeyRejected| JsErrorBox::coded("ERR_CRYPTO_INVALID_KEY", error);
    match algorithm {
        "rsa-sha256" => sign_rsa(key, data, &signature::RSA_PKCS1_SHA256),
        "rsa-sha384" => sign_rsa(key, data, &signature::RSA_PKCS1_SHA384),
        "rsa-sha512" => sign_rsa(key, data, &signature::RSA_PKCS1_SHA512),
        "ecdsa-p256-sha256" | "ecdsa-p384-sha384" => {
            let rng = SystemRandom::new();
            let signing = if algorithm == "ecdsa-p384-sha384" {
                &signature::ECDSA_P384_SHA384_FIXED_SIGNING
            } else {
                &signature::ECDSA_P256_SHA256_FIXED_SIGNING
            };
            let pair = signature::EcdsaKeyPair::from_pkcs8(signing, key, &rng).map_err(invalid)?;
            let signature_bytes = pair
                .sign(&rng, data)
                .map_err(|error| JsErrorBox::coded("ERR_CRYPTO_SIGN", error))?;
            Ok(signature_bytes.as_ref().to_vec())
        }
        "ed25519" => {
            let pair =
                signature::Ed25519KeyPair::from_pkcs8_maybe_unchecked(key).map_err(invalid)?;
            Ok(pair.sign(data).as_ref().to_vec())
        }
        other => Err(JsErrorBox::coded(
            "ERR_CRYPTO_SIGN",
            format!("unsupported algorithm {other}"),
        )),
    }
}

fn verify(algorithm: &str, key: &[u8], signature: &[u8], data: &[u8]) -> Result<bool, JsErrorBox> {
    reject_unsupported_ec(algorithm)?;
    match algorithm {
        "rsa-sha1" => {
            let digest = ring_digest::digest(&ring_digest::SHA1_FOR_LEGACY_USE_ONLY, data);
            return verify_rsa_pkcs1(
                key,
                digest.as_ref(),
                signature,
                pkcs1v15_scheme(ShaDigest::Sha1),
            );
        }
        "rsa-sha224" => {
            let mut digest = [0u8; 64];
            let len = hash::hash_into("sha224", data, &mut digest)?;
            return verify_rsa_pkcs1(
                key,
                &digest[..len],
                signature,
                pkcs1v15_scheme(ShaDigest::Sha224),
            );
        }
        _ => {}
    }
    let algorithm: &'static dyn signature::VerificationAlgorithm = match algorithm {
        "rsa-sha256" => &signature::RSA_PKCS1_2048_8192_SHA256,
        "rsa-sha384" => &signature::RSA_PKCS1_2048_8192_SHA384,
        "rsa-sha512" => &signature::RSA_PKCS1_2048_8192_SHA512,
        "ecdsa-p256-sha256" => &signature::ECDSA_P256_SHA256_FIXED,
        "ecdsa-p384-sha384" => &signature::ECDSA_P384_SHA384_FIXED,
        "rsa-pss-sha256" => &signature::RSA_PSS_2048_8192_SHA256,
        "rsa-pss-sha384" => &signature::RSA_PSS_2048_8192_SHA384,
        "rsa-pss-sha512" => &signature::RSA_PSS_2048_8192_SHA512,
        "ed25519" => &signature::ED25519,
        other => {
            return Err(JsErrorBox::coded(
                "ERR_CRYPTO_VERIFY",
                format!("unsupported algorithm {other}"),
            ));
        }
    };
    Ok(signature::UnparsedPublicKey::new(algorithm, key)
        .verify(data, signature)
        .is_ok())
}

fn rsa_pkcs1_digest(algorithm: &str) -> Option<ShaDigest> {
    algorithm.strip_prefix("rsa-").and_then(ShaDigest::parse)
}

fn sign_prehash(
    algorithm: &str,
    key: &[u8],
    digest: &[u8],
    padding: Option<i32>,
    salt_length: Option<i32>,
) -> Result<Vec<u8>, JsErrorBox> {
    if let Some(req_hash) = pss_digest(algorithm) {
        return sign_rsa_pss_prehash(key, digest, req_hash, padding, salt_length);
    }
    if let Some(sha) = rsa_pkcs1_digest(algorithm) {
        return sign_rsa_pkcs1(key, digest, pkcs1v15_scheme(sha));
    }
    reject_unsupported_ec(algorithm)?;
    match algorithm {
        "ecdsa-p256-sha256" => {
            use p256::ecdsa::signature::hazmat::PrehashSigner as _;
            let normalized = super::keys::normalize_private_key_der(key)?;
            let key = normalized.as_deref().unwrap_or(key);
            let signing_key = p256::ecdsa::SigningKey::from_pkcs8_der(key)
                .map_err(|error| JsErrorBox::coded("ERR_CRYPTO_INVALID_KEY", error))?;
            let sig: p256::ecdsa::DerSignature = signing_key
                .sign_prehash(digest)
                .map_err(|error| JsErrorBox::coded("ERR_CRYPTO_SIGN", error))?;
            Ok(sig.as_bytes().to_vec())
        }
        "ecdsa-p384-sha384" => {
            use p384::ecdsa::signature::hazmat::PrehashSigner as _;
            let normalized = super::keys::normalize_private_key_der(key)?;
            let key = normalized.as_deref().unwrap_or(key);
            let signing_key = p384::ecdsa::SigningKey::from_pkcs8_der(key)
                .map_err(|error| JsErrorBox::coded("ERR_CRYPTO_INVALID_KEY", error))?;
            let sig: p384::ecdsa::DerSignature = signing_key
                .sign_prehash(digest)
                .map_err(|error| JsErrorBox::coded("ERR_CRYPTO_SIGN", error))?;
            Ok(sig.as_bytes().to_vec())
        }
        other => Err(JsErrorBox::coded(
            "ERR_CRYPTO_SIGN",
            format!("unsupported algorithm {other}"),
        )),
    }
}

fn verify_prehash(
    algorithm: &str,
    key: &[u8],
    signature: &[u8],
    digest: &[u8],
    padding: Option<i32>,
    salt_length: Option<i32>,
) -> Result<bool, JsErrorBox> {
    if let Some(req_hash) = pss_digest(algorithm) {
        return verify_rsa_pss_prehash(key, signature, digest, req_hash, padding, salt_length);
    }
    if let Some(sha) = rsa_pkcs1_digest(algorithm) {
        return verify_rsa_pkcs1(key, digest, signature, pkcs1v15_scheme(sha));
    }
    reject_unsupported_ec(algorithm)?;
    match algorithm {
        "ecdsa-p256-sha256" => {
            use p256::ecdsa::signature::hazmat::PrehashVerifier as _;
            let verifying_key = p256::ecdsa::VerifyingKey::from_sec1_bytes(key)
                .or_else(|_| p256::ecdsa::VerifyingKey::from_public_key_der(key))
                .map_err(|error| JsErrorBox::coded("ERR_CRYPTO_INVALID_KEY", error))?;
            if let Ok(der_sig) = p256::ecdsa::DerSignature::from_bytes(signature)
                && verifying_key.verify_prehash(digest, &der_sig).is_ok()
            {
                return Ok(true);
            }
            Ok(p256::ecdsa::Signature::from_slice(signature)
                .is_ok_and(|raw_sig| verifying_key.verify_prehash(digest, &raw_sig).is_ok()))
        }
        "ecdsa-p384-sha384" => {
            use p384::ecdsa::signature::hazmat::PrehashVerifier as _;
            let verifying_key = p384::ecdsa::VerifyingKey::from_sec1_bytes(key)
                .or_else(|_| p384::ecdsa::VerifyingKey::from_public_key_der(key))
                .map_err(|error| JsErrorBox::coded("ERR_CRYPTO_INVALID_KEY", error))?;
            if let Ok(der_sig) = p384::ecdsa::DerSignature::from_bytes(signature)
                && verifying_key.verify_prehash(digest, &der_sig).is_ok()
            {
                return Ok(true);
            }
            Ok(p384::ecdsa::Signature::from_slice(signature)
                .is_ok_and(|raw_sig| verifying_key.verify_prehash(digest, &raw_sig).is_ok()))
        }
        other => Err(JsErrorBox::coded(
            "ERR_CRYPTO_VERIFY",
            format!("unsupported algorithm {other}"),
        )),
    }
}

fn sign_ecdsa_asn1(algorithm: &str, key: &[u8], data: &[u8]) -> Result<Vec<u8>, JsErrorBox> {
    let normalized = super::keys::normalize_private_key_der(key)?;
    let key = normalized.as_deref().unwrap_or(key);
    let rng = SystemRandom::new();
    let signing = if algorithm == "ecdsa-p384-sha384" {
        &signature::ECDSA_P384_SHA384_ASN1_SIGNING
    } else {
        &signature::ECDSA_P256_SHA256_ASN1_SIGNING
    };
    let pair = signature::EcdsaKeyPair::from_pkcs8(signing, key, &rng)
        .map_err(|error| JsErrorBox::coded("ERR_CRYPTO_INVALID_KEY", error))?;
    let signature_bytes = pair
        .sign(&rng, data)
        .map_err(|error| JsErrorBox::coded("ERR_CRYPTO_SIGN", error))?;
    Ok(signature_bytes.as_ref().to_vec())
}

fn verify_ecdsa_der_or_raw(algorithm: &str, key: &[u8], sig: &[u8], data: &[u8]) -> bool {
    let (asn1, fixed): (
        &'static dyn signature::VerificationAlgorithm,
        &'static dyn signature::VerificationAlgorithm,
    ) = if algorithm == "ecdsa-p384-sha384" {
        (
            &signature::ECDSA_P384_SHA384_ASN1,
            &signature::ECDSA_P384_SHA384_FIXED,
        )
    } else {
        (
            &signature::ECDSA_P256_SHA256_ASN1,
            &signature::ECDSA_P256_SHA256_FIXED,
        )
    };
    signature::UnparsedPublicKey::new(asn1, key)
        .verify(data, sig)
        .is_ok()
        || signature::UnparsedPublicKey::new(fixed, key)
            .verify(data, sig)
            .is_ok()
}

#[op2]
#[buffer]
pub(super) fn op_crypto_sign_digest(
    state: &mut OpState,
    #[string] algorithm: &str,
    #[buffer] key: &[u8],
    #[smi] hash_id: u32,
    padding: Option<i32>,
    salt_length: Option<i32>,
) -> Result<Vec<u8>, JsErrorBox> {
    match hash::take_sign_input(state, hash_id)? {
        hash::SignInput::Buffered {
            algorithm: digest_alg,
            data,
        } => match algorithm {
            "rsa-sha256" | "rsa-sha384" | "rsa-sha512" => {
                sign(algorithm, key, &data, padding, salt_length)
            }
            "ecdsa-p256-sha256" | "ecdsa-p384-sha384" => sign_ecdsa_asn1(algorithm, key, &data),
            _ => {
                let digest = ring_digest::digest(digest_alg, &data);
                sign_prehash(algorithm, key, digest.as_ref(), padding, salt_length)
            }
        },
        hash::SignInput::Digest(digest) => {
            sign_prehash(algorithm, key, &digest, padding, salt_length)
        }
    }
}

#[op2]
pub(super) fn op_crypto_verify_digest(
    state: &mut OpState,
    #[string] algorithm: &str,
    #[buffer] key: &[u8],
    #[buffer] signature: &[u8],
    #[smi] hash_id: u32,
    padding: Option<i32>,
    salt_length: Option<i32>,
) -> Result<bool, JsErrorBox> {
    match hash::take_sign_input(state, hash_id)? {
        hash::SignInput::Buffered {
            algorithm: digest_alg,
            data,
        } => match algorithm {
            "rsa-sha256" | "rsa-sha384" | "rsa-sha512" => verify(algorithm, key, signature, &data),
            "ecdsa-p256-sha256" | "ecdsa-p384-sha384" => {
                Ok(verify_ecdsa_der_or_raw(algorithm, key, signature, &data))
            }
            _ => {
                let digest = ring_digest::digest(digest_alg, &data);
                verify_prehash(
                    algorithm,
                    key,
                    signature,
                    digest.as_ref(),
                    padding,
                    salt_length,
                )
            }
        },
        hash::SignInput::Digest(digest) => {
            verify_prehash(algorithm, key, signature, &digest, padding, salt_length)
        }
    }
}

#[op2]
#[buffer]
pub(super) fn op_crypto_sign(
    #[string] algorithm: &str,
    #[buffer] key: &[u8],
    #[buffer] data: &[u8],
    padding: Option<i32>,
    salt_length: Option<i32>,
) -> Result<Vec<u8>, JsErrorBox> {
    sign(algorithm, key, data, padding, salt_length)
}

#[op2(async(lazy))]
#[buffer]
pub(super) async fn op_crypto_sign_async(
    #[string] algorithm: String,
    #[buffer(copy)] key: Vec<u8>,
    #[buffer(copy)] data: Vec<u8>,
) -> Result<Vec<u8>, JsErrorBox> {
    blocking(move || sign(&algorithm, &key, &data, None, None)).await
}

#[op2]
pub(super) fn op_crypto_verify(
    #[string] algorithm: &str,
    #[buffer] key: &[u8],
    #[buffer] signature: &[u8],
    #[buffer] data: &[u8],
    padding: Option<i32>,
    salt_length: Option<i32>,
) -> Result<bool, JsErrorBox> {
    if let Some(req_hash) = pss_digest(algorithm) {
        return verify_rsa_pss(key, signature, data, req_hash, padding, salt_length);
    }
    verify(algorithm, key, signature, data)
}

#[op2(async(lazy))]
pub(super) async fn op_crypto_verify_async(
    #[string] algorithm: String,
    #[buffer(copy)] key: Vec<u8>,
    #[buffer(copy)] signature: Vec<u8>,
    #[buffer(copy)] data: Vec<u8>,
) -> Result<bool, JsErrorBox> {
    blocking(move || verify(&algorithm, &key, &signature, &data)).await
}

#[cfg(test)]
mod tests {
    use super::super::keys;
    use super::{RSA_PSS_SALTLEN_AUTO, RSA_PSS_SALTLEN_DIGEST, RSA_PSS_SALTLEN_MAX_SIGN};
    use super::{sign, verify, verify_rsa_pss};
    use crate::ops::ShaDigest;

    #[test]
    fn rsa_sha1_sign_and_verify() {
        let (priv_der, pub_der) = keys::generate_rsa_pair_for_test(1024, None);
        let sig = sign("rsa-sha1", &priv_der, b"hello", None, None).expect("sign rsa-sha1");
        let pkcs1_pub = spki_bit_string(&pub_der);
        assert!(verify("rsa-sha1", pkcs1_pub, &sig, b"hello").expect("verify rsa-sha1"));
        assert!(!verify("rsa-sha1", pkcs1_pub, &sig, b"wrong").expect("reject wrong msg"));
    }

    #[test]
    fn rsa_sha224_sign_and_verify() {
        let (priv_der, pub_der) = keys::generate_rsa_pair_for_test(1024, None);
        let sig = sign("rsa-sha224", &priv_der, b"hello", None, None).expect("sign rsa-sha224");
        let pkcs1_pub = spki_bit_string(&pub_der);
        assert!(verify("rsa-sha224", pkcs1_pub, &sig, b"hello").expect("verify rsa-sha224"));
        assert!(!verify("rsa-sha224", pkcs1_pub, &sig, b"wrong").expect("reject wrong msg"));
    }

    #[test]
    fn unsupported_ec_digest_combos_are_rejected() {
        for algorithm in ["ecdsa-p256-sha1", "ecdsa-p256-sha384", "ecdsa-p384-sha256"] {
            let sign_err = sign(algorithm, &[], b"hello", None, None).expect_err("reject sign");
            assert!(
                sign_err
                    .to_string()
                    .contains("ERR_CRYPTO_UNSUPPORTED_OPERATION"),
                "{algorithm}: {sign_err}"
            );
            let verify_err = verify(algorithm, &[], &[], b"hello").expect_err("reject verify");
            assert!(
                verify_err
                    .to_string()
                    .contains("ERR_CRYPTO_UNSUPPORTED_OPERATION"),
                "{algorithm}: {verify_err}"
            );
        }
    }

    #[test]
    fn rsa_pss_restrictions_are_enforced_and_cross_mgf1_works() {
        let (priv_der, pub_der) = keys::generate_rsa_pair_for_test(
            1024,
            Some((ShaDigest::Sha256, ShaDigest::Sha384, 20)),
        );

        let sig = sign("rsa-pss-sha256", &priv_der, b"hello", Some(6), None).expect("sign default");
        assert!(
            verify_rsa_pss(&pub_der, &sig, b"hello", ShaDigest::Sha256, Some(6), None).unwrap()
        );
        assert!(
            verify_rsa_pss(
                &pub_der,
                &sig,
                b"hello",
                ShaDigest::Sha256,
                None,
                Some(RSA_PSS_SALTLEN_AUTO),
            )
            .unwrap()
        );
        assert!(
            !verify_rsa_pss(&pub_der, &sig, b"hello", ShaDigest::Sha256, None, Some(32)).unwrap()
        );
        assert!(!verify_rsa_pss(&pub_der, &sig, b"other", ShaDigest::Sha256, None, None).unwrap());

        let err = sign("rsa-pss-sha384", &priv_der, b"hello", None, None).unwrap_err();
        assert!(err.to_string().contains("ERR_OSSL_DIGEST_NOT_ALLOWED"));
        let err = sign("rsa-pss-sha256", &priv_der, b"hello", Some(1), None).unwrap_err();
        assert!(
            err.to_string()
                .contains("ERR_OSSL_ILLEGAL_OR_UNSUPPORTED_PADDING_MODE")
        );
        let err = sign("rsa-pss-sha256", &priv_der, b"hello", None, Some(19)).unwrap_err();
        assert!(err.to_string().contains("ERR_OSSL_PSS_SALTLEN_TOO_SMALL"));
        let err = sign(
            "rsa-pss-sha256",
            &priv_der,
            b"hello",
            None,
            Some(RSA_PSS_SALTLEN_MAX_SIGN),
        )
        .unwrap_err();
        assert!(err.to_string().contains("ERR_OSSL_INVALID_SALT_LENGTH"));

        let err =
            verify_rsa_pss(&pub_der, &sig, b"hello", ShaDigest::Sha384, None, None).unwrap_err();
        assert!(err.to_string().contains("ERR_OSSL_DIGEST_NOT_ALLOWED"));
        let err =
            verify_rsa_pss(&pub_der, &sig, b"hello", ShaDigest::Sha256, Some(1), None).unwrap_err();
        assert!(
            err.to_string()
                .contains("ERR_OSSL_ILLEGAL_OR_UNSUPPORTED_PADDING_MODE")
        );
        let err = verify_rsa_pss(&pub_der, &sig, b"hello", ShaDigest::Sha256, None, Some(19))
            .unwrap_err();
        assert!(err.to_string().contains("ERR_OSSL_PSS_SALTLEN_TOO_SMALL"));

        let sig32 = sign(
            "rsa-pss-sha256",
            &priv_der,
            b"hello",
            None,
            Some(RSA_PSS_SALTLEN_DIGEST),
        )
        .expect("sign digest salt");
        assert!(
            !verify_rsa_pss(&pub_der, &sig32, b"hello", ShaDigest::Sha256, None, None).unwrap()
        );
        assert!(
            verify_rsa_pss(
                &pub_der,
                &sig32,
                b"hello",
                ShaDigest::Sha256,
                None,
                Some(32)
            )
            .unwrap()
        );
    }

    #[test]
    fn rsa_pss_sha224_and_sha1_zero_salt_roundtrip() {
        let (priv224, pub224) = keys::generate_rsa_pair_for_test(
            1024,
            Some((ShaDigest::Sha224, ShaDigest::Sha224, 28)),
        );
        let sig224 = sign("rsa-pss-sha224", &priv224, b"abc", None, None).expect("sha224");
        assert!(verify_rsa_pss(&pub224, &sig224, b"abc", ShaDigest::Sha224, None, None).unwrap());

        let (priv_zero, pub_zero) =
            keys::generate_rsa_pair_for_test(1024, Some((ShaDigest::Sha1, ShaDigest::Sha1, 0)));
        let sig0 = sign("rsa-pss-sha1", &priv_zero, b"abc", None, None).expect("sha1 s=0");
        assert!(verify_rsa_pss(&pub_zero, &sig0, b"abc", ShaDigest::Sha1, None, Some(0)).unwrap());
    }

    #[test]
    fn rsa_pkcs1v15_prehash_and_pss_cross_verify_with_ring() {
        let (priv_der, pub_der) = keys::generate_rsa_pair_for_test(2048, None);
        let pkcs1_pub = spki_bit_string(&pub_der);
        let msg = b"rfc8017-digest-info-and-pss-cross-check";

        for (alg, sha) in [
            ("rsa-sha256", ShaDigest::Sha256),
            ("rsa-sha384", ShaDigest::Sha384),
            ("rsa-sha512", ShaDigest::Sha512),
        ] {
            let digest = super::super::hash::hash(sha.as_str(), msg).expect("digest");
            let sig =
                super::sign_prehash(alg, &priv_der, &digest, None, None).expect("prehash sign");
            // Verify via ring's RSA_PKCS1_2048_8192_SHA* to prove exact RFC 8017 DigestInfo DER.
            assert!(verify(alg, pkcs1_pub, &sig, msg).expect("ring verify pkcs1"));
            assert!(
                super::verify_prehash(alg, pkcs1_pub, &sig, &digest, None, None)
                    .expect("prehash verify")
            );
            assert!(
                !super::verify_prehash(alg, pkcs1_pub, &sig, &[0u8; 32], None, None)
                    .expect("reject wrong digest")
            );

            // Verify PSS produced by our unified RFC 8017 signer with ring's RSA_PSS_2048_8192_SHA*.
            let pss_alg = format!("rsa-pss-{}", sha.as_str());
            let pss_sig = sign(
                &pss_alg,
                &priv_der,
                msg,
                Some(6),
                Some(RSA_PSS_SALTLEN_DIGEST),
            )
            .expect("pss sign");
            assert!(verify(&pss_alg, pkcs1_pub, &pss_sig, msg).expect("ring verify pss"));
            assert!(
                verify_rsa_pss(
                    &pub_der,
                    &pss_sig,
                    msg,
                    sha,
                    Some(6),
                    Some(RSA_PSS_SALTLEN_DIGEST)
                )
                .expect("pss verify")
            );
        }
    }

    fn spki_bit_string(spki: &[u8]) -> &[u8] {
        use der::Decode as _;
        spki::SubjectPublicKeyInfoRef::from_der(spki)
            .expect("valid spki")
            .subject_public_key
            .raw_bytes()
    }
}
