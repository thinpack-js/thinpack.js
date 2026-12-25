use getrandom::SysRng;
use pkcs8::DecodePrivateKey as _;
use ring::digest as ring_digest;
use ring::rand::SystemRandom;
use ring::signature;
use rsa::{Pkcs1v15Sign, Pss};
use sha2::{Digest as _, Sha224, Sha256, Sha384, Sha512};
use spki::DecodePublicKey as _;
use subtle::ConstantTimeEq as _;
use thinpack_ops::{JsErrorBox, OpState, op2};

use super::keys::PssRestrictions;
use super::{
    RingSha1, RingSha256, RingSha384, RingSha512, ShaDigest, blocking, hash, keys, rsa_cipher,
};

/// RFC 8017 §9.2 `DigestInfo` DER prefix for SHA-1 (`1.3.14.3.2.26`).
const SHA1_DIGEST_INFO_PREFIX: [u8; 15] = [
    0x30, 0x21, 0x30, 0x09, 0x06, 0x05, 0x2b, 0x0e, 0x03, 0x02, 0x1a, 0x05, 0x00, 0x04, 0x14,
];

fn pkcs1v15_sha1() -> Pkcs1v15Sign {
    Pkcs1v15Sign {
        hash_len: Some(20),
        prefix: Box::from(SHA1_DIGEST_INFO_PREFIX),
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

fn pss_sign_with_crate(
    key: &rsa::PrivateKey,
    req_hash: ShaDigest,
    salt_len: usize,
    m_hash: &[u8],
) -> Result<Vec<u8>, JsErrorBox> {
    let mut rng = SysRng;
    let map_err = |error| JsErrorBox::coded("ERR_CRYPTO_SIGN", error);
    match req_hash {
        ShaDigest::Sha1 => key
            .sign_with_rng(
                &mut rng,
                Pss::<RingSha1>::new_blinded_with_salt(salt_len),
                m_hash,
            )
            .map_err(map_err),
        ShaDigest::Sha224 => key
            .sign_with_rng(
                &mut rng,
                Pss::<Sha224>::new_blinded_with_salt(salt_len),
                m_hash,
            )
            .map_err(map_err),
        ShaDigest::Sha256 => key
            .sign_with_rng(
                &mut rng,
                Pss::<RingSha256>::new_blinded_with_salt(salt_len),
                m_hash,
            )
            .map_err(map_err),
        ShaDigest::Sha384 => key
            .sign_with_rng(
                &mut rng,
                Pss::<RingSha384>::new_blinded_with_salt(salt_len),
                m_hash,
            )
            .map_err(map_err),
        ShaDigest::Sha512 => key
            .sign_with_rng(
                &mut rng,
                Pss::<RingSha512>::new_blinded_with_salt(salt_len),
                m_hash,
            )
            .map_err(map_err),
    }
}

fn pss_verify_with_crate(
    key: &rsa::PublicKey,
    req_hash: ShaDigest,
    salt_len: Option<usize>,
    m_hash: &[u8],
    sig: &[u8],
) -> bool {
    macro_rules! verify_with {
        ($digest:ty) => {{
            let scheme = Pss {
                blinded: true,
                digest: <$digest>::default(),
                salt_len,
            };
            key.verify(scheme, m_hash, sig).is_ok()
        }};
    }
    match req_hash {
        ShaDigest::Sha1 => verify_with!(RingSha1),
        ShaDigest::Sha224 => verify_with!(Sha224),
        ShaDigest::Sha256 => verify_with!(RingSha256),
        ShaDigest::Sha384 => verify_with!(RingSha384),
        ShaDigest::Sha512 => verify_with!(RingSha512),
    }
}

/// RFC 8017 §9.1.1 EMSA-PSS-ENCODE + RSA signature primitive over a precomputed digest.
/// Delegates standard same-digest PSS directly to `rsa::Pss` and retains cross-MGF1 support.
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
    let max_salt = em_len.checked_sub(h_len + 2).ok_or_else(data_too_large)?;
    let (mgf1_hash, salt_len) =
        resolve_pss_sign_params(req_hash, restrictions, req_salt, max_salt)?;

    if mgf1_hash == req_hash {
        return pss_sign_with_crate(&key, req_hash, salt_len, m_hash);
    }

    let mut salt = vec![0u8; salt_len];
    if salt_len > 0 {
        super::fill_random(&mut salt)?;
    }

    let mut m_prime = Vec::with_capacity(8 + h_len + salt_len);
    m_prime.extend_from_slice(&[0u8; 8]);
    m_prime.extend_from_slice(m_hash);
    m_prime.extend_from_slice(&salt);
    let h = hash::hash(req_hash.as_str(), &m_prime)?;

    let db_len = em_len - h_len - 1;
    let mut encoded = vec![0u8; k];
    let offset = k - em_len;
    let db = &mut encoded[offset..offset + db_len];
    db[db_len - salt_len - 1] = 0x01;
    db[db_len - salt_len..].copy_from_slice(&salt);
    rsa_cipher::mgf1_xor(db, &h, mgf1_hash.as_str())?;
    db[0] &= msb_mask;
    encoded[offset + db_len..offset + db_len + h_len].copy_from_slice(&h);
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
    let m_hash = hash::hash(req_hash.as_str(), data)?;
    sign_rsa_pss_prehash(key_der, &m_hash, req_hash, padding, req_salt)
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
    if mgf1_hash == req_hash {
        match salt_rule {
            VerifySalt::Exact(expected) => {
                return Ok(pss_verify_with_crate(
                    &key,
                    req_hash,
                    Some(expected),
                    m_hash,
                    sig,
                ));
            }
            VerifySalt::Min(0) => {
                return Ok(pss_verify_with_crate(&key, req_hash, None, m_hash, sig));
            }
            VerifySalt::Min(_) => {}
        }
    }

    let (k, em_len, msb_mask) = pss_dimensions(&key);
    let h_len = req_hash.digest_len();
    if sig.len() != k || em_len < h_len + 2 {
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
    let expected_h = hash::hash(req_hash.as_str(), &m_prime)?;
    Ok(bool::from(h.ct_eq(&expected_h)))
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
    let m_hash = hash::hash(req_hash.as_str(), data)?;
    verify_rsa_pss_prehash(key_der, sig, &m_hash, req_hash, padding, req_salt)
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
    key.sign(scheme, digest)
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
            return sign_rsa_pkcs1(key, digest.as_ref(), pkcs1v15_sha1());
        }
        "rsa-sha224" => {
            return sign_rsa_pkcs1(key, &Sha224::digest(data), Pkcs1v15Sign::new::<Sha224>());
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
            return verify_rsa_pkcs1(key, digest.as_ref(), signature, pkcs1v15_sha1());
        }
        "rsa-sha224" => {
            return verify_rsa_pkcs1(
                key,
                &Sha224::digest(data),
                signature,
                Pkcs1v15Sign::new::<Sha224>(),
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
    reject_unsupported_ec(algorithm)?;
    match algorithm {
        "rsa-sha1" => sign_rsa_pkcs1(key, digest, pkcs1v15_sha1()),
        "rsa-sha224" => sign_rsa_pkcs1(key, digest, Pkcs1v15Sign::new::<Sha224>()),
        "rsa-sha256" => sign_rsa_pkcs1(key, digest, Pkcs1v15Sign::new::<Sha256>()),
        "rsa-sha384" => sign_rsa_pkcs1(key, digest, Pkcs1v15Sign::new::<Sha384>()),
        "rsa-sha512" => sign_rsa_pkcs1(key, digest, Pkcs1v15Sign::new::<Sha512>()),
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
    reject_unsupported_ec(algorithm)?;
    match algorithm {
        "rsa-sha1" => verify_rsa_pkcs1(key, digest, signature, pkcs1v15_sha1()),
        "rsa-sha224" => verify_rsa_pkcs1(key, digest, signature, Pkcs1v15Sign::new::<Sha224>()),
        "rsa-sha256" => verify_rsa_pkcs1(key, digest, signature, Pkcs1v15Sign::new::<Sha256>()),
        "rsa-sha384" => verify_rsa_pkcs1(key, digest, signature, Pkcs1v15Sign::new::<Sha384>()),
        "rsa-sha512" => verify_rsa_pkcs1(key, digest, signature, Pkcs1v15Sign::new::<Sha512>()),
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

    fn spki_bit_string(spki: &[u8]) -> &[u8] {
        use der::Decode as _;
        spki::SubjectPublicKeyInfoRef::from_der(spki)
            .expect("valid spki")
            .subject_public_key
            .raw_bytes()
    }
}
