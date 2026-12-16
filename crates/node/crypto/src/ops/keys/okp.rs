//! Ed25519 and X25519 key material in the RFC 8410 encodings Node emits.
//!
//! The curve crates carry the arithmetic; the PKCS#8/SPKI wrapper is assembled here because
//! X25519 has no PKCS#8 implementation in `x25519-dalek`, and the Ed25519 crate writes the
//! public key into the PKCS#8 document while Node writes the seed only.

use der::asn1::{BitString, ObjectIdentifier, OctetString, OctetStringRef};
use der::{Decode as _, Encode as _};
use ed25519_dalek::{SigningKey, VerifyingKey};
use getrandom::{SysRng, rand_core::UnwrapErr};
use pkcs8::PrivateKeyInfoOwned;
use spki::{AlgorithmIdentifierOwned, SubjectPublicKeyInfoOwned};
use thinpack_ops::JsErrorBox;
use x25519_dalek::{PublicKey, StaticSecret};

use super::invalid_key;

pub(super) const ED25519: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.101.112");
pub(super) const X25519: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.101.110");

pub(super) fn generate_ed25519() -> SigningKey {
    SigningKey::generate(&mut UnwrapErr(SysRng))
}

pub(super) fn generate_x25519() -> StaticSecret {
    StaticSecret::random()
}

pub(super) fn ed25519_private_der(key: &SigningKey) -> Result<Vec<u8>, JsErrorBox> {
    rfc8410_private(ED25519, &key.to_bytes())
}

pub(super) fn ed25519_public_der(key: &VerifyingKey) -> Result<Vec<u8>, JsErrorBox> {
    rfc8410_public(ED25519, key.as_bytes())
}

pub(super) fn ed25519_parse_private_info(
    info: &pkcs8::PrivateKeyInfoRef<'_>,
) -> Result<SigningKey, JsErrorBox> {
    let seed = rfc8410_private_32(info, "Ed25519")?;
    Ok(SigningKey::from_bytes(&seed))
}

pub(super) fn ed25519_parse_public_info(
    info: &spki::SubjectPublicKeyInfoRef<'_>,
) -> Result<VerifyingKey, JsErrorBox> {
    let bytes = rfc8410_public_32(info, "Ed25519")?;
    VerifyingKey::from_bytes(&bytes).map_err(invalid_key)
}

pub(super) fn x25519_private_der(key: &StaticSecret) -> Result<Vec<u8>, JsErrorBox> {
    rfc8410_private(X25519, &key.to_bytes())
}

pub(super) fn x25519_public_der(key: &PublicKey) -> Result<Vec<u8>, JsErrorBox> {
    rfc8410_public(X25519, key.as_bytes())
}

pub(super) fn x25519_parse_private_info(
    info: &pkcs8::PrivateKeyInfoRef<'_>,
) -> Result<StaticSecret, JsErrorBox> {
    let bytes = rfc8410_private_32(info, "X25519")?;
    Ok(StaticSecret::from(bytes))
}

pub(super) fn x25519_parse_public_info(
    info: &spki::SubjectPublicKeyInfoRef<'_>,
) -> Result<PublicKey, JsErrorBox> {
    let bytes = rfc8410_public_32(info, "X25519")?;
    Ok(PublicKey::from(bytes))
}

fn rfc8410_private(oid: ObjectIdentifier, raw: &[u8]) -> Result<Vec<u8>, JsErrorBox> {
    let inner = OctetString::new(raw)
        .and_then(|inner| inner.to_der())
        .map_err(invalid_key)?;
    PrivateKeyInfoOwned::new(
        AlgorithmIdentifierOwned {
            oid,
            parameters: None,
        },
        OctetString::new(inner).map_err(invalid_key)?,
    )
    .to_der()
    .map_err(invalid_key)
}

fn rfc8410_public(oid: ObjectIdentifier, raw: &[u8]) -> Result<Vec<u8>, JsErrorBox> {
    let info = SubjectPublicKeyInfoOwned {
        algorithm: AlgorithmIdentifierOwned {
            oid,
            parameters: None,
        },
        subject_public_key: BitString::from_bytes(raw).map_err(invalid_key)?,
    };
    info.to_der().map_err(invalid_key)
}

fn rfc8410_private_32(
    info: &pkcs8::PrivateKeyInfoRef<'_>,
    name: &str,
) -> Result<[u8; 32], JsErrorBox> {
    if info.algorithm.parameters.is_some() {
        return Err(invalid_key("unsupported private key"));
    }
    let inner = <&OctetStringRef>::from_der(info.private_key.as_bytes()).map_err(invalid_key)?;
    inner
        .as_bytes()
        .try_into()
        .map_err(|_| invalid_key(format!("{name} private key has the wrong length")))
}

fn rfc8410_public_32(
    info: &spki::SubjectPublicKeyInfoRef<'_>,
    name: &str,
) -> Result<[u8; 32], JsErrorBox> {
    info.subject_public_key
        .raw_bytes()
        .try_into()
        .map_err(|_| invalid_key(format!("{name} public key has the wrong length")))
}
