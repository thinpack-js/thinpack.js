//! RSA key material: PKCS#1 and PKCS#8, SPKI, JWK components and generation.
//!
//! RSA-PSS parameters are parsed and emitted with the `pkcs1::RsaPssParams` RFC 8017 Appendix 2.3
//! types rather than normalized to `rsaEncryption`.

use std::fmt::Display;

use der::Encode as _;
use der::Tagged as _;
use der::asn1::{Any, BitString, ObjectIdentifier, OctetString};
use getrandom::SysRng;
use pkcs1::{DecodeRsaPrivateKey, EncodeRsaPrivateKey, EncodeRsaPublicKey, RsaPublicKeyRef};
use rsa::pkcs8::{
    EncodePrivateKey as _, PrivateKeyInfoOwned, der::Decode as _, spki::EncodePublicKey as _,
};
use rsa::traits::{PrivateKeyParts, PublicKeyParts};
use rsa::{BoxedUint, PrivateKey, PublicKey};
use spki::{AlgorithmIdentifierOwned, SubjectPublicKeyInfoOwned, SubjectPublicKeyInfoRef};
use thinpack_ops::JsErrorBox;

use super::invalid_key;

pub(super) const RSA_ENCRYPTION: ObjectIdentifier = pkcs1::ALGORITHM_OID;
pub(super) const RSA_PSS: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.1.10");

/// The largest modulus the JWK path accepts; Node leaves this to OpenSSL, and a bound keeps
/// a hostile JWK from turning into an unbounded allocation.
const MAX_MODULUS_BITS: u16 = 16_384;

pub(super) struct Private {
    pub(super) key: PrivateKey,
    /// `None` for rsaEncryption; `Some(params)` for id-RSASSA-PSS, where an empty vector means
    /// the `AlgorithmIdentifier` carried no parameters at all.
    pub(super) pss: Option<Vec<u8>>,
}

pub(super) struct Public {
    pub(super) key: PublicKey,
    pub(super) pss: Option<Vec<u8>>,
}

pub(super) fn generate(bits: u32, exponent: u32, pss: bool) -> Result<Private, JsErrorBox> {
    let bits = usize::try_from(bits)
        .map_err(|_| JsErrorBox::coded("ERR_OUT_OF_RANGE", "invalid modulus length"))?;
    let exponent = BoxedUint::from(exponent);
    let key = PrivateKey::new_with_exp(&mut SysRng, bits, exponent)
        .map_err(|error| JsErrorBox::coded("ERR_CRYPTO_KEYGEN_FAILED", error))?;
    finish(key, pss.then(Vec::new))
}

/// Parse an unencrypted PKCS#8 `PrivateKeyInfo` whose algorithm OID is `rsaEncryption` or
/// `id-RSASSA-PSS`, preserving the PSS parameters verbatim for export.
pub(super) fn parse_pkcs8_info(
    info: &pkcs8::PrivateKeyInfoRef<'_>,
    pss: bool,
) -> Result<Private, JsErrorBox> {
    let key = PrivateKey::from_pkcs1_der(info.private_key.as_bytes()).map_err(invalid_key)?;
    let pss = if pss {
        Some(pss_parameters(info.algorithm.parameters)?)
    } else {
        None
    };
    finish(key, pss)
}

pub(super) fn parse_pkcs1_private(der: &[u8]) -> Option<Private> {
    PrivateKey::from_pkcs1_der(der)
        .ok()
        .and_then(|key| finish(key, None).ok())
}

pub(super) fn parse_spki_info(
    info: &SubjectPublicKeyInfoRef<'_>,
    pss: bool,
) -> Result<Public, JsErrorBox> {
    let key = decode_public_der(info.subject_public_key.raw_bytes())?;
    let pss = if pss {
        Some(pss_parameters(info.algorithm.parameters)?)
    } else {
        None
    };
    Ok(Public { key, pss })
}

fn pss_parameters(parameters: Option<der::asn1::AnyRef<'_>>) -> Result<Vec<u8>, JsErrorBox> {
    match parameters {
        None => Ok(Vec::new()),
        Some(parameters) if parameters.tag() == der::Tag::Sequence => {
            let der = parameters.to_der().map_err(invalid_key)?;
            pkcs1::RsaPssParamsOwned::try_from(der.as_slice()).map_err(invalid_key)?;
            Ok(der)
        }
        Some(_) => Err(invalid_key("invalid RSA-PSS parameters")),
    }
}

/// Digest names matching OpenSSL's `asymmetricKeyDetails` reporting.
pub(super) fn pss_details(
    parameters: &[u8],
) -> Option<(Option<&'static str>, Option<&'static str>, u32)> {
    let params = pkcs1::RsaPssParamsOwned::try_from(parameters).ok()?;
    let hash = digest_name(params.hash.oid);
    let mgf_hash = params
        .mask_gen
        .parameters
        .as_ref()
        .and_then(|algorithm| digest_name(algorithm.oid));
    Some((hash, mgf_hash, u32::from(params.salt_len)))
}

const fn digest_name(oid: ObjectIdentifier) -> Option<&'static str> {
    const SHA1: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.14.3.2.26");
    const SHA224: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.16.840.1.101.3.4.2.4");
    const SHA256: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.16.840.1.101.3.4.2.1");
    const SHA384: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.16.840.1.101.3.4.2.2");
    const SHA512: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.16.840.1.101.3.4.2.3");
    match oid {
        SHA1 => Some("sha1"),
        SHA224 => Some("sha224"),
        SHA256 => Some("sha256"),
        SHA384 => Some("sha384"),
        SHA512 => Some("sha512"),
        _ => None,
    }
}

pub(super) fn parse_pkcs1_public(der: &[u8]) -> Option<Public> {
    decode_public_der(der)
        .ok()
        .map(|key| Public { key, pss: None })
}

/// Decode the PKCS#1 `RSAPublicKey` by hand: `PublicKey::from_pkcs1_der` goes through
/// `PublicKey::new`, which caps the modulus at 4096 bits, while the private and JWK paths
/// accept larger keys.
fn decode_public_der(der: &[u8]) -> Result<PublicKey, JsErrorBox> {
    let key = RsaPublicKeyRef::from_der(der).map_err(invalid_key)?;
    PublicKey::new_with_size_limits(
        BoxedUint::from_be_slice_vartime(key.modulus.as_bytes()),
        BoxedUint::from_be_slice_vartime(key.public_exponent.as_bytes()),
        PublicKey::MIN_SIZE..=usize::from(MAX_MODULUS_BITS),
    )
    .map_err(invalid_key)
}

fn finish(mut key: PrivateKey, pss: Option<Vec<u8>>) -> Result<Private, JsErrorBox> {
    key.validate()
        .and_then(|()| key.precompute())
        .map_err(invalid_key)?;
    Ok(Private { key, pss })
}

fn pss_any(parameters: Option<&[u8]>) -> Result<Option<Any>, JsErrorBox> {
    match parameters {
        Some(bytes) if !bytes.is_empty() => Any::from_der(bytes).map(Some).map_err(invalid_key),
        _ => Ok(None),
    }
}

pub(super) fn pkcs8_der(key: &Private) -> Result<Vec<u8>, JsErrorBox> {
    if key.pss.is_some() {
        let inner = pkcs1_private_der(&key.key)?;
        let info = PrivateKeyInfoOwned::new(
            AlgorithmIdentifierOwned {
                oid: RSA_PSS,
                parameters: pss_any(key.pss.as_deref())?,
            },
            OctetString::new(inner).map_err(invalid_key)?,
        );
        return info.to_der().map_err(invalid_key);
    }
    key.key
        .to_pkcs8_der()
        .map(|document| document.as_bytes().to_vec())
        .map_err(invalid_key)
}

pub(super) fn spki_der(key: &Public) -> Result<Vec<u8>, JsErrorBox> {
    if key.pss.is_some() {
        let inner = pkcs1_public_der(&key.key)?;
        let info = SubjectPublicKeyInfoOwned {
            algorithm: AlgorithmIdentifierOwned {
                oid: RSA_PSS,
                parameters: pss_any(key.pss.as_deref())?,
            },
            subject_public_key: BitString::from_bytes(&inner).map_err(invalid_key)?,
        };
        return info.to_der().map_err(invalid_key);
    }
    key.key
        .to_public_key_der()
        .map(|document| document.as_bytes().to_vec())
        .map_err(invalid_key)
}

/// Rewrite an id-RSASSA-PSS `PrivateKeyInfo` to the rsaEncryption form ring's parser requires.
pub(super) fn ring_pkcs8_der(info: &pkcs8::PrivateKeyInfoRef<'_>) -> Result<Vec<u8>, JsErrorBox> {
    let document = PrivateKeyInfoOwned::new(
        AlgorithmIdentifierOwned {
            oid: RSA_ENCRYPTION,
            parameters: Some(Any::from_der(&[0x05, 0x00]).map_err(invalid_key)?),
        },
        OctetString::new(info.private_key.as_bytes().to_vec()).map_err(invalid_key)?,
    );
    document.to_der().map_err(invalid_key)
}

pub(super) fn pkcs1_private_der(key: &PrivateKey) -> Result<Vec<u8>, JsErrorBox> {
    key.to_pkcs1_der()
        .map(|document| document.as_bytes().to_vec())
        .map_err(invalid_key)
}

pub(super) fn pkcs1_public_der(key: &PublicKey) -> Result<Vec<u8>, JsErrorBox> {
    key.to_pkcs1_der()
        .map(|document| document.as_bytes().to_vec())
        .map_err(invalid_key)
}

pub(super) fn modulus_length(key: &impl PublicKeyParts) -> u32 {
    key.n().bit_width()
}

pub(super) fn public_exponent(key: &impl PublicKeyParts) -> Vec<u8> {
    key.e().to_be_bytes_trimmed_vartime().into_vec()
}

pub(super) fn public_numbers(key: &impl PublicKeyParts) -> (Vec<u8>, Vec<u8>) {
    (
        key.n().to_be_bytes_trimmed_vartime().into_vec(),
        public_exponent(key),
    )
}

pub(super) struct PrivateNumbers {
    pub(super) n: Vec<u8>,
    pub(super) e: Vec<u8>,
    pub(super) d: Vec<u8>,
    pub(super) p: Vec<u8>,
    pub(super) q: Vec<u8>,
    pub(super) dp: Vec<u8>,
    pub(super) dq: Vec<u8>,
    pub(super) qi: Vec<u8>,
}

pub(super) fn private_numbers(key: &PrivateKey) -> Result<PrivateNumbers, JsErrorBox> {
    let [p, q] = key.primes() else {
        return Err(invalid_jwk("multi-prime RSA keys are not supported"));
    };
    let dp = key
        .dp()
        .ok_or_else(|| invalid_jwk("RSA key is missing its CRT parameters"))?;
    let dq = key
        .dq()
        .ok_or_else(|| invalid_jwk("RSA key is missing its CRT parameters"))?;
    let qi = key
        .qinv()
        .ok_or_else(|| invalid_jwk("RSA key is missing its CRT parameters"))?
        .retrieve();
    Ok(PrivateNumbers {
        n: key.n().to_be_bytes_trimmed_vartime().into_vec(),
        e: key.e().to_be_bytes_trimmed_vartime().into_vec(),
        d: key.d().to_be_bytes_trimmed_vartime().into_vec(),
        p: p.to_be_bytes_trimmed_vartime().into_vec(),
        q: q.to_be_bytes_trimmed_vartime().into_vec(),
        dp: dp.to_be_bytes_trimmed_vartime().into_vec(),
        dq: dq.to_be_bytes_trimmed_vartime().into_vec(),
        qi: qi.to_be_bytes_trimmed_vartime().into_vec(),
    })
}

pub(super) fn from_jwk_private(
    modulus: &[u8],
    exponent: &[u8],
    private_exponent: &[u8],
    prime1: &[u8],
    prime2: &[u8],
) -> Result<Private, JsErrorBox> {
    let modulus = BoxedUint::from_be_slice_vartime(modulus);
    if modulus.bit_width() > u32::from(MAX_MODULUS_BITS) {
        return Err(invalid_jwk("RSA modulus is too large"));
    }
    let key = PrivateKey::from_components(
        modulus,
        BoxedUint::from_be_slice_vartime(exponent),
        BoxedUint::from_be_slice_vartime(private_exponent),
        vec![
            BoxedUint::from_be_slice_vartime(prime1),
            BoxedUint::from_be_slice_vartime(prime2),
        ],
    )
    .map_err(invalid_jwk)?;
    finish(key, None)
}

pub(super) fn from_jwk_public(modulus: &[u8], exponent: &[u8]) -> Result<Public, JsErrorBox> {
    let key = PublicKey::new_with_size_limits(
        BoxedUint::from_be_slice_vartime(modulus),
        BoxedUint::from_be_slice_vartime(exponent),
        PublicKey::MIN_SIZE..=usize::from(MAX_MODULUS_BITS),
    )
    .map_err(invalid_jwk)?;
    Ok(Public { key, pss: None })
}

fn invalid_jwk(error: impl Display) -> JsErrorBox {
    JsErrorBox::coded("ERR_CRYPTO_INVALID_JWK", error)
}
